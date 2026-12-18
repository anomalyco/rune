//! What a value animates on, and how a new animation meets the one already running.

use crate::easing::Easing;
use crate::spring::{Spring, SpringPair};

/// The shape of one animation segment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Curve {
    /// Physics. Retargets merge (SwiftUI): the new spring starts from the exact position and velocity.
    Spring(Spring),
    /// A fixed-duration eased tween (CSS transition). Retargets add (Core Animation).
    Tween { duration: f32, easing: Easing },
    /// Fling inertia: velocity decays exponentially toward the projected rest point.
    Decay(Decay),
    /// Jump to the target this frame.
    Instant,
    /// Internal: a cubic Hermite keyframe segment. Built by [`crate::Keyframes`].
    #[doc(hidden)]
    Hermite { duration: f32, end_velocity: f32 },
}

impl Curve {
    pub const fn tween(duration: f32, easing: Easing) -> Curve {
        Curve::Tween { duration, easing }
    }
    /// A CSS-style eased tween whose mid-flight reversals scale duration proportionally to the
    /// remaining travel fraction (reversing shortening factor, capped at `duration`).
    ///
    /// Uses [`Blend::Proportional`] and [`Velocity::Zero`] so reversing while in flight replaces
    /// the running segment and starts returning immediately with no backward dip. Chain
    /// [`.velocity(Velocity::Inherit)`](AnimExt::velocity) to carry incoming velocity across the
    /// turnaround.
    pub const fn tween_proportional(duration: f32, easing: Easing) -> Anim {
        Anim {
            curve: Curve::Tween { duration, easing },
            delay: 0.0,
            blend: Blend::Proportional,
            velocity: Velocity::Zero,
            token: 0,
            preserve_reduced_easing: false,
            rest_within: None,
        }
    }
    pub const fn linear(duration: f32) -> Curve {
        Curve::Tween { duration, easing: Easing::Linear }
    }
    pub const fn ease_in_out(duration: f32) -> Curve {
        Curve::Tween { duration, easing: Easing::EASE_IN_OUT }
    }

    /// When the animation "logically" completes (SwiftUI `.logicallyComplete`): a spring's
    /// perceptual duration, a tween's duration. Choreography cues on this, not on physical rest.
    /// Non-finite or non-positive durations return `0.0`.
    pub fn logical_duration(&self) -> f32 {
        let duration = match *self {
            Curve::Spring(s) => s.duration,
            Curve::Tween { duration, .. } | Curve::Hermite { duration, .. } => duration,
            Curve::Decay(d) => 1.0 / d.k(),
            Curve::Instant => 0.0,
        };
        if duration.is_finite() && duration > 0.0 { duration } else { 0.0 }
    }

    /// Whether this curve lands immediately with no motion (`Instant`, `Spring::NONE`, or a
    /// non-positive or non-finite duration).
    pub fn is_instant(self) -> bool {
        match self {
            Curve::Instant => true,
            Curve::Spring(s) => s == Spring::NONE || !s.duration.is_finite() || s.duration <= 0.0,
            Curve::Tween { duration, .. } | Curve::Hermite { duration, .. } => {
                !duration.is_finite() || duration <= 0.0
            }
            Curve::Decay(_) => false,
        }
    }

    fn default_blend(&self) -> Blend {
        match self {
            Curve::Tween { .. } => Blend::Additive,
            _ => Blend::Merge,
        }
    }
}

impl From<Spring> for Curve {
    /// [`Spring::NONE`] is [`Curve::Instant`].
    fn from(s: Spring) -> Curve {
        if s == Spring::NONE { Curve::Instant } else { Curve::Spring(s) }
    }
}

/// Exponential velocity decay, `v(t) = v0 · e^{−k t}`; the value comes to rest at `x0 + v0 / k`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Decay {
    /// Rate constant k in 1/s.
    pub rate: f32,
}

impl Decay {
    /// iOS `UIScrollView.DecelerationRate.normal`: 0.998 per ms (k ≈ 2.002/s).
    pub const IOS_NORMAL: Decay = Decay { rate: 2.002_002 };
    /// iOS `UIScrollView.DecelerationRate.fast`: 0.99 per ms (k ≈ 10.05/s).
    pub const IOS_FAST: Decay = Decay { rate: 10.050_336 };

    /// From a per-millisecond deceleration rate `r` (UIKit): k = −1000 · ln r.
    pub fn per_ms(r: f32) -> Decay {
        assert!(r > 0.0 && r < 1.0, "deceleration rate must be in (0, 1)");
        Decay { rate: -1000.0 * r.ln() }
    }

    #[inline]
    pub(crate) fn k(self) -> f32 {
        self.sanitized_rate() as f32
    }

    /// Sanitized decay rate `k` in `1/s` (`f64`), falling back to [`Self::IOS_NORMAL`] on
    /// non-finite rates and clamping at `1e-3`.
    #[inline]
    pub fn sanitized_rate(self) -> f64 {
        if self.rate.is_finite() {
            f64::from(self.rate.max(1e-3))
        } else {
            f64::from(Self::IOS_NORMAL.rate)
        }
    }

    /// Seconds until `|v0| · e^{-k t}` decays down to `vel_eps`, clamped to `[0.0, max_secs]`.
    #[inline]
    pub fn settling_duration(self, v0: f64, vel_eps: f64, max_secs: f64) -> f64 {
        if !v0.is_finite() || !vel_eps.is_finite() || vel_eps <= 0.0 || v0.abs() <= vel_eps {
            return 0.0;
        }
        let k = self.sanitized_rate();
        let dur = (v0.abs() / vel_eps).ln() / k;
        if dur.is_finite() { dur.clamp(0.0, max_secs.max(0.0)) } else { 0.0 }
    }

    /// Evaluates `(position, velocity)` at elapsed seconds `dt >= 0` starting from
    /// `(origin, v0)` under `v(t) = v0 · e^{-k t}`.
    #[inline]
    pub fn sample_from(self, origin: f64, v0: f64, dt: f64) -> (f64, f64) {
        let k = self.sanitized_rate();
        let factor = (-k * dt.max(0.0)).exp();
        (origin + (v0 / k) * (1.0 - factor), v0 * factor)
    }
}

/// How a new animation combines with what's already moving on the same value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Blend {
    /// Springs, decay and keyframes merge; tweens add.
    #[default]
    Auto,
    /// Sample `(x, v)` now and start one new segment from there (SwiftUI spring merging,
    /// Compose `animateTo`). One segment per lane, O(1) sampling.
    Merge,
    /// Keep running segments and add a new one that animates the target delta to 0
    /// (Core Animation additive animations). Each curve keeps its own shape.
    Additive,
    /// Replace running segments like [`Blend::Merge`], and when reversing a [`Curve::Tween`]
    /// mid-flight, scale its duration proportionally to the remaining travel fraction (CSS
    /// transition reversing shortening factor, capped at `duration`). Non-tween curves behave
    /// like [`Blend::Merge`].
    Proportional,
}

/// Starting velocity for a new segment.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub enum Velocity {
    /// Keep the current velocity (the default: interruptible motion).
    #[default]
    Inherit,
    /// Start from rest.
    Zero,
    /// The same velocity on every lane, in property units per second.
    Uniform(f32),
}

/// A curve plus how and when to apply it: what `animate` takes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anim {
    pub curve: Curve,
    /// Seconds before the new target takes effect. A newer animate on the same value cancels it.
    pub delay: f32,
    pub blend: Blend,
    pub velocity: Velocity,
    /// Non-zero: a `MotionEvent::Completed { token }` fires when this animation settles (or is
    /// replaced, with `finished: false`). SwiftUI's `withAnimation(_:completion:)`.
    pub token: u64,
    /// Opt-in under Reduce Motion: keep a monotonic [`Curve::Tween`] easing (capped at
    /// [`crate::REDUCED_FADE`]'s 0.18 s duration) instead of rewriting it to
    /// [`Easing::EASE_IN_OUT`].
    ///
    /// Takes effect on [`PropClass::Opacity`](crate::PropClass::Opacity) tracks and on
    /// opacity-only [`Scene`](crate::Scene) entrances
    /// ([`Effect::is_opacity_only`](crate::Effect::is_opacity_only)). Non-opacity-only entrances,
    /// presence exits, matched-geometry crossfades, non-monotonic or stepped easings, non-tween
    /// curves, and spatial/transform properties still follow
    /// [`PropClass::reduce`](crate::PropClass::reduce).
    pub preserve_reduced_easing: bool,
    /// Optional per-animation settle position threshold, in the property's own units.
    ///
    /// When `Some(pos)` with a finite positive `pos`, springs and decays settle once the
    /// remaining future position envelope stays within `pos` (position-only envelope, never
    /// snapping early on an overshoot or zero-crossing), snapping both position and velocity to
    /// `(target, 0)`. [`PropClass::eps`](crate::PropClass::eps) and
    /// [`Spring::settling_duration_from`](crate::Spring::settling_duration_from) remain unchanged.
    /// When `None` (the default), or when set directly to a non-finite, zero, or negative value,
    /// the property class default is used.
    pub rest_within: Option<f32>,
}

/// Keeps only positive finite settle position thresholds; `NaN`, `±inf`, zero, and negative
/// values normalize to `None` (falling back to [`crate::PropClass::eps`]).
#[inline]
pub(crate) fn sanitize_rest_within(pos: f32) -> Option<f32> {
    (pos.is_finite() && pos > 0.0).then_some(pos)
}

impl Anim {
    pub const fn new(curve: Curve) -> Anim {
        Anim {
            curve,
            delay: 0.0,
            blend: Blend::Auto,
            velocity: Velocity::Inherit,
            token: 0,
            preserve_reduced_easing: false,
            rest_within: None,
        }
    }
    pub const INSTANT: Anim = Anim::new(Curve::Instant);

    /// Whether this animation lands immediately with no delay or motion (`Anim::INSTANT`,
    /// `Spring::NONE`, or a non-positive/non-finite curve duration without a positive delay).
    pub fn is_instant(&self) -> bool {
        (self.delay <= 0.0 || self.delay.is_nan()) && self.curve.is_instant()
    }

    pub(crate) fn resolved_blend(&self) -> Blend {
        match self.blend {
            Blend::Auto => self.curve.default_blend(),
            b => b,
        }
    }

    pub(crate) fn reduce_for(&self, class: crate::props::PropClass) -> Curve {
        if self.preserve_reduced_easing {
            class.reduce_preserving_easing(self.curve)
        } else {
            class.reduce(self.curve)
        }
    }

    #[inline]
    pub(crate) fn sanitized_rest_within(&self) -> Option<f32> {
        self.rest_within.and_then(sanitize_rest_within)
    }

    #[inline]
    pub(crate) fn eps_for(&self, class: crate::props::PropClass, pixel_scale: f32) -> crate::layer::Eps {
        match self.sanitized_rest_within() {
            Some(pos) => crate::layer::Eps::from_pos(pos),
            None => class.eps(pixel_scale),
        }
    }
}

impl From<Curve> for Anim {
    fn from(c: Curve) -> Anim {
        Anim::new(c)
    }
}
impl From<Spring> for Anim {
    fn from(s: Spring) -> Anim {
        Anim::new(s.into())
    }
}
/// A pair used where no direction is known animates on `enter`.
impl From<SpringPair> for Anim {
    fn from(p: SpringPair) -> Anim {
        Anim::new(p.enter.into())
    }
}

/// Builder methods on anything that converts to an [`Anim`]: `SETTLE.delay(0.05)`.
pub trait AnimExt: Into<Anim> + Sized {
    fn delay(self, seconds: f32) -> Anim {
        Anim { delay: seconds, ..self.into() }
    }
    fn blend(self, blend: Blend) -> Anim {
        Anim { blend, ..self.into() }
    }
    fn additive(self) -> Anim {
        self.blend(Blend::Additive)
    }
    fn merge(self) -> Anim {
        self.blend(Blend::Merge)
    }
    /// Use [`Blend::Proportional`] so mid-flight [`Curve::Tween`] reversals replace running
    /// segments and scale duration proportionally to the remaining travel fraction.
    ///
    /// Keeps the animation's existing [`Velocity`] policy; use [`Curve::tween_proportional`] for
    /// CSS transition semantics (`Blend::Proportional` with [`Velocity::Zero`]).
    fn proportional(self) -> Anim {
        self.blend(Blend::Proportional)
    }
    fn velocity(self, velocity: Velocity) -> Anim {
        Anim { velocity, ..self.into() }
    }
    fn completion(self, token: u64) -> Anim {
        Anim { token, ..self.into() }
    }
    /// Opt in to keeping a monotonic [`Curve::Tween`] easing under Reduce Motion (still capped at
    /// [`crate::REDUCED_FADE`]'s 0.18 s duration) instead of rewriting it to
    /// [`Easing::EASE_IN_OUT`].
    ///
    /// Takes effect only on [`PropClass::Opacity`](crate::PropClass::Opacity) tracks and on
    /// opacity-only [`Scene`](crate::Scene) entrances; non-opacity-only entrances, presence exits,
    /// matched-geometry crossfades, non-monotonic or stepped easings (e.g.
    /// [`Easing::OVERSHOOT`], [`Easing::Steps`]), non-tween curves, and spatial/transform
    /// properties still reduce via [`PropClass::reduce`](crate::PropClass::reduce).
    fn preserve_reduced_easing(self) -> Anim {
        Anim { preserve_reduced_easing: true, ..self.into() }
    }
    /// Set the settle position threshold, in the property's own units.
    ///
    /// Springs and decays settle once the remaining future position envelope stays within `pos`
    /// (position-only envelope, never snapping early on an overshoot or zero-crossing), snapping
    /// both position and velocity to `(target, 0)`. For example, `spring.rest_within(0.5 / scale)`
    /// lets a point-valued offset settle once within half a device pixel of its target instead of
    /// waiting for `PropClass::Spatial`'s default `1 / (128 * scale)` pt tail. Default
    /// [`PropClass::eps`](crate::PropClass::eps) and
    /// [`Spring::settling_duration_from`](crate::Spring::settling_duration_from) remain unchanged.
    /// Non-finite (`NaN`, `±inf`), zero, or negative values clear the override and fall back to
    /// the property class's default [`PropClass::eps`](crate::PropClass::eps).
    fn rest_within(self, pos: f32) -> Anim {
        Anim { rest_within: sanitize_rest_within(pos), ..self.into() }
    }
}
impl<T: Into<Anim>> AnimExt for T {}
