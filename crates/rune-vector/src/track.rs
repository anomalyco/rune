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
    #[inline]
    pub fn try_from_keys(keys: impl IntoIterator<Item = TrackKey<T>>) -> Option<Self> {
        let mut iter = keys.into_iter();
        Self::from_keys_inner(&mut iter)
    }

    #[inline(never)]
    fn from_keys_inner(keys: &mut dyn Iterator<Item = TrackKey<T>>) -> Option<Self> {
        let mut list = Vec::new();
        for mut k in keys {
            if let Some(time) = finite_key_time(k.time) {
                k.time = time;
                list.push(k);
            }
        }
        if list.is_empty() {
            return None;
        }
        rune_core::sort::sort_by_u64_key_stable(&mut list, |k| {
            u64::from(rune_core::sort::f32_sort_key(k.time))
        });
        let mut iter = list.into_iter();
        let head = iter.next()?;
        Some(Self { inner: TrackInner::Keyframes { head, tail: iter.collect() } })
    }

    /// Appends a keyframe at `time` seconds reached from the preceding keyframe with `easing`.
    ///
    /// If `self` is [`Self::constant`], the constant value is anchored at `t = 0.0`.
    #[inline]
    pub fn to(self, time: f32, value: T, easing: impl Into<TrackEasing>) -> Self {
        self.to_inner(time, value, easing.into())
    }

    #[inline(never)]
    fn to_inner(self, time: f32, value: T, easing: TrackEasing) -> Self {
        match self.inner {
            TrackInner::Constant(prev) => Self {
                inner: TrackInner::Keyframes {
                    head: TrackKey { time: 0.0, value: prev, easing },
                    tail: vec![TrackKey::new(norm_time(time), value)],
                },
            },
            TrackInner::Keyframes { mut head, mut tail } => {
                let plan =
                    plan_key_insert(1 + tail.len(), time, &|i| key_of(&head, &tail, i).time);
                let key = TrackKey::new(plan.time, value);
                if plan.pos == 0 {
                    tail.insert(0, std::mem::replace(&mut head, key));
                } else {
                    if plan.pos == 1 {
                        head.easing = easing;
                    } else {
                        tail[plan.pos - 2].easing = easing;
                    }
                    tail.insert(plan.pos - 1, key);
                }
                Self { inner: TrackInner::Keyframes { head, tail } }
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
        let Some(last) = tail.last() else {
            return TrackActivity::Static;
        };
        if self.is_constant() {
            return TrackActivity::Static;
        }
        let span = track_span(head.time, last.time, tail.len());
        activity_at_erased(
            ActivityQuery { span, time_secs, forward },
            &|i| key_meta_of(head, tail, i),
            &|a, b| key_of(head, tail, a).value == key_of(head, tail, b).value,
        )
    }
}

impl<T: VectorLerp> Track<T> {
    /// Samples the track at `time_secs` (`>= 0.0`).
    ///
    /// Non-finite or negative timestamps sample at `0.0`. Timestamps before the first keyframe
    /// hold the first keyframe's value; timestamps at or past the last keyframe hold the last
    /// keyframe's value.
    pub fn sample(&self, time_secs: f64) -> T {
        let (head, tail) = match &self.inner {
            TrackInner::Constant(v) => return v.clone(),
            TrackInner::Keyframes { head, tail } => (head, tail),
        };
        let Some(last) = tail.last() else {
            return head.value.clone();
        };
        let span = track_span(head.time, last.time, tail.len());
        match sample_keyframe_action(span, time_secs, &|i| key_meta_of(head, tail, i)) {
            SampleAction::CloneIndex(i) => key_of(head, tail, i).value.clone(),
            SampleAction::Lerp { seg, t } => {
                key_of(head, tail, seg).value.lerp(&key_of(head, tail, seg + 1).value, t)
            }
        }
    }
}

#[derive(Clone, Copy)]
struct TrackSpan {
    len: usize,
    first_t: f64,
    last_t: f64,
}

#[derive(Clone, Copy)]
struct ActivityQuery {
    span: TrackSpan,
    time_secs: f64,
    forward: bool,
}

#[derive(Clone, Copy)]
enum SampleAction {
    CloneIndex(usize),
    Lerp { seg: usize, t: f32 },
}

#[derive(Clone, Copy)]
struct InsertPlan {
    time: f32,
    pos: usize,
}

#[inline]
fn norm_time_f64(time_secs: f64) -> f64 {
    if time_secs.is_finite() && time_secs > 0.0 { time_secs } else { 0.0 }
}

#[inline]
fn finite_key_time(time: f32) -> Option<f32> {
    if !time.is_finite() {
        return None;
    }
    Some(if time < 0.0 { 0.0 } else { time })
}

#[inline]
fn track_span(head_time: f32, last_time: f32, tail_len: usize) -> TrackSpan {
    TrackSpan { len: 1 + tail_len, first_t: head_time as f64, last_t: last_time as f64 }
}

#[inline]
fn key_of<'a, T>(head: &'a TrackKey<T>, tail: &'a [TrackKey<T>], index: usize) -> &'a TrackKey<T> {
    if index == 0 { head } else { &tail[index - 1] }
}

#[inline]
fn key_meta_of<T>(head: &TrackKey<T>, tail: &[TrackKey<T>], index: usize) -> (f32, TrackEasing) {
    let k = key_of(head, tail, index);
    (k.time, k.easing)
}

#[inline(never)]
fn plan_key_insert(len: usize, time: f32, key_time_at: &dyn Fn(usize) -> f32) -> InsertPlan {
    let time = norm_time(time);
    if len == 0 {
        return InsertPlan { time, pos: 0 };
    }
    if time >= key_time_at(len - 1) {
        return InsertPlan { time, pos: len };
    }
    let mut lo = 0usize;
    let mut hi = len;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if key_time_at(mid) <= time {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    InsertPlan { time, pos: lo }
}

/// Returns the last keyframe index whose timestamp is `<= t + f32_time_eps(key_time)`.
#[inline(never)]
fn last_active_key(len: usize, t: f64, key_meta: &dyn Fn(usize) -> (f32, TrackEasing)) -> usize {
    if len <= 1 {
        return 0;
    }
    let mut lo = 1usize;
    let mut hi = len;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let kt = key_meta(mid).0 as f64;
        if kt <= t + f32_time_eps(kt) {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    lo - 1
}

#[inline(never)]
fn scan_backward_change_erased(
    mut idx: usize,
    held_idx: usize,
    key_meta: &dyn Fn(usize) -> (f32, TrackEasing),
    eq_at: &dyn Fn(usize, usize) -> bool,
) -> TrackActivity {
    while idx > 0 {
        if !eq_at(idx - 1, held_idx) || !eq_at(idx, held_idx) {
            return TrackActivity::HoldUntil(key_meta(idx).0 as f64);
        }
        idx -= 1;
    }
    TrackActivity::Static
}

#[inline(never)]
fn activity_at_erased(
    query: ActivityQuery,
    key_meta: &dyn Fn(usize) -> (f32, TrackEasing),
    eq_at: &dyn Fn(usize, usize) -> bool,
) -> TrackActivity {
    let n = query.span.len;
    if n < 2 {
        return TrackActivity::Static;
    }
    let t = norm_time_f64(query.time_secs);
    let first_t = query.span.first_t;
    let last_t = query.span.last_t;

    if query.forward {
        if t + f32_time_eps(first_t) < first_t {
            return TrackActivity::HoldUntil(first_t);
        }
        if t + f32_time_eps(last_t) >= last_t {
            return TrackActivity::Static;
        }
        // Locate the last key whose timestamp <= t (handles same-timestamp step pairs).
        let seg = last_active_key(n, t, key_meta);
        if seg + 1 >= n {
            return TrackActivity::Static;
        }
        let (k0_time, k0_easing) = key_meta(seg);
        let t0 = k0_time as f64;
        let t1 = key_meta(seg + 1).0 as f64;
        if !eq_at(seg, seg + 1) {
            return match k0_easing {
                TrackEasing::Hold => TrackActivity::HoldUntil(t1),
                TrackEasing::Curve(easing) => {
                    let span = t1 - t0;
                    if span > TIME_EPS {
                        let u = ((t - t0) / span).clamp(0.0, 1.0);
                        if let Some(u_end) = easing.flat_segment_end(u) {
                            return TrackActivity::HoldUntil(t0 + u_end * span);
                        }
                    }
                    TrackActivity::Changing
                }
                TrackEasing::Linear | TrackEasing::Spring(_) => TrackActivity::Changing,
            };
        }
        // Flat equal-value span: scan forward for the next real value change.
        let mut j = seg + 1;
        while j + 1 < n {
            if !eq_at(j, j + 1) {
                let (a_time, a_easing) = key_meta(j);
                let wake = if matches!(a_easing, TrackEasing::Hold) {
                    key_meta(j + 1).0 as f64
                } else {
                    a_time as f64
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
        let hi = last_active_key(n, t, key_meta);
        let (k_hi_time, k_hi_easing) = key_meta(hi);
        let t_hi = k_hi_time as f64;
        let eps = f32_time_eps(t_hi);
        if t_hi <= t + eps && t <= t_hi + eps {
            if t_hi <= 0.0 || t <= 0.0 {
                return TrackActivity::Static;
            }
            let mut lo = hi;
            while lo > 0 && key_meta(lo - 1).0 == k_hi_time {
                lo -= 1;
            }
            if !eq_at(lo, hi) || (lo > 0 && !eq_at(lo - 1, hi)) {
                return TrackActivity::Changing;
            }
            return scan_backward_change_erased(lo, hi, key_meta, eq_at);
        }
        if hi + 1 >= n {
            return TrackActivity::Static;
        }
        if !eq_at(hi, hi + 1) && !matches!(k_hi_easing, TrackEasing::Hold) {
            return TrackActivity::Changing;
        }
        scan_backward_change_erased(hi, hi, key_meta, eq_at)
    }
}

#[inline(never)]
fn sample_keyframe_action(
    span: TrackSpan,
    time_secs: f64,
    key_meta: &dyn Fn(usize) -> (f32, TrackEasing),
) -> SampleAction {
    if span.len <= 1 {
        return SampleAction::CloneIndex(0);
    }
    let t = norm_time_f64(time_secs);
    if t + f32_time_eps(span.first_t) <= span.first_t {
        return SampleAction::CloneIndex(0);
    }
    if t + f32_time_eps(span.last_t) >= span.last_t {
        return SampleAction::CloneIndex(span.len - 1);
    }
    // Advance past any zero-length (same-timestamp) pairs so `t == k.time` selects the last
    // keyframe at that instant, matching SVG/CSS step-jump semantics.
    let seg = last_active_key(span.len, t, key_meta);
    if seg + 1 >= span.len {
        return SampleAction::CloneIndex(span.len - 1);
    }
    let (k0_time, k0_easing) = key_meta(seg);
    let t0 = k0_time as f64;
    let t1 = key_meta(seg + 1).0 as f64;
    let seg_span = t1 - t0;
    if seg_span <= TIME_EPS {
        return SampleAction::CloneIndex(seg + 1);
    }
    let u = ((t - t0) / seg_span).clamp(0.0, 1.0);
    SampleAction::Lerp { seg, t: k0_easing.eval(u, seg_span) }
}
