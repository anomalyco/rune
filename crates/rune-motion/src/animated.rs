//! A single animated value you own directly, like Compose's `Animatable` or Motion's
//! `MotionValue`. Same math as the store, no ids. Handy for tests, tools and one-off values.

use crate::curve::{Anim, Blend, Curve, Velocity};
use crate::layer::{Eps, Kind, Layer, proportional_tween};
use crate::props::PropClass;
use crate::value::{Animatable, MAX_LANES, lanes};

/// One retargetable value of type `T`.
#[derive(Clone, Copy, Debug)]
pub struct Animated<T: Animatable> {
    target: [f32; MAX_LANES],
    origin: [f32; MAX_LANES],
    layers: [Layer; MAX_LANES],
    curve: Curve,
    blend: Blend,
    velocity: Velocity,
    eps: Eps,
    rest_within: Option<f32>,
    _t: core::marker::PhantomData<T>,
}

impl<T: Animatable> Animated<T> {
    /// At rest at `value`. Settle thresholds default to `PropClass::Other`.
    pub fn new(value: T) -> Self {
        let init = lanes(&value);
        Animated {
            target: init,
            origin: init,
            layers: [Layer::REST; MAX_LANES],
            curve: Curve::Instant,
            blend: Blend::Auto,
            velocity: Velocity::Inherit,
            eps: PropClass::Other.eps(2.0),
            rest_within: None,
            _t: core::marker::PhantomData,
        }
    }

    /// Uses `class`'s settle thresholds (at 2× pixel scale).
    pub fn with_class(mut self, class: PropClass) -> Self {
        self.eps = class.eps(2.0);
        self
    }

    /// Jumps to `value` (direct manipulation).
    pub fn set(&mut self, value: T) {
        let init = lanes(&value);
        self.target = init;
        self.origin = init;
        self.layers = [Layer::REST; MAX_LANES];
        self.curve = Curve::Instant;
        self.blend = Blend::Auto;
        self.velocity = Velocity::Inherit;
        self.rest_within = None;
    }

    /// Animates to `target` from the exact state at `now`. An unchanged target is a no-op.
    /// Always keeps one layer per lane (honoring [`Blend::Proportional`] duration scaling on
    /// [`Curve::Tween`]); `anim.delay` and additive blending need the store.
    pub fn animate_to(&mut self, target: T, anim: impl Into<Anim>, now: f64) {
        self.animate_to_anim(target, anim.into(), now);
    }

    /// [`Self::animate_to`] with a resolved [`Anim`], instantiated once per `T`.
    fn animate_to_anim(&mut self, target: T, anim: Anim, now: f64) {
        debug_assert!(anim.delay == 0.0, "Animated doesn't schedule delays; use AnimationStore");
        let tg = lanes(&target);
        let velocity = match anim.velocity {
            Velocity::Inherit => None,
            Velocity::Zero => Some(0.0),
            Velocity::Uniform(u) => Some(u),
        };
        let impulse = matches!(anim.velocity, Velocity::Uniform(_));
        if !impulse && !matches!(anim.curve, Curve::Decay(_)) && tg[..T::LANES] == self.target[..T::LANES] {
            return;
        }
        let blend = anim.resolved_blend();
        self.curve = anim.curve;
        self.blend = anim.blend;
        self.velocity = match anim.velocity {
            Velocity::Zero => Velocity::Zero,
            _ => Velocity::Inherit,
        };
        self.rest_within = anim.sanitized_rest_within();
        let eps = self.rest_within.map_or(self.eps, Eps::from_pos);
        for (i, &t) in tg.iter().enumerate().take(T::LANES) {
            let (o, v) = self.layers[i].sample(now);
            self.restart_lane(i, self.target[i] + o, velocity.unwrap_or(v), t, anim.curve, blend, now, eps);
        }
    }

    /// Restarts lane `i` at `x` with velocity `v`. One layer per lane here, so every curve
    /// replaces the previous layer from exact (x, v); decay picks its own target.
    #[allow(clippy::too_many_arguments)]
    fn restart_lane(&mut self, i: usize, x: f32, v: f32, target: f32, curve: Curve, blend: Blend, now: f64, eps: Eps) {
        match curve {
            Curve::Decay(d) => {
                self.origin[i] = x;
                self.target[i] = x + v / d.k();
                self.layers[i] = Layer::decay(d.k(), now, v, eps);
            }
            Curve::Tween { duration, easing } if blend == Blend::Proportional => {
                let in_flight = self.layers[i].kind != Kind::Rest && self.layers[i].end > now;
                let (scaled, next_origin) =
                    proportional_tween(duration, in_flight, self.origin[i], self.target[i], x, target);
                self.target[i] = target;
                self.origin[i] = next_origin;
                self.layers[i] = Layer::tween(scaled, easing, now, x - target, v);
            }
            Curve::Instant => {
                self.origin[i] = target;
                self.target[i] = target;
                self.layers[i] = Layer::REST;
            }
            _ => {
                self.origin[i] = x;
                self.target[i] = target;
                self.layers[i] = Layer::start(&curve, now, x - target, v, eps);
            }
        }
    }

    /// Moves the animation onto a clock reading `delta` more, at the same place.
    /// Non-finite offsets are ignored.
    pub(crate) fn shift(&mut self, delta: f64) {
        if !delta.is_finite() {
            return;
        }
        for l in &mut self.layers {
            l.t0 += delta;
            l.end += delta;
        }
    }

    /// Retargets on the animation policy last used (preserving `Blend::Proportional`,
    /// `Velocity::Zero`, and `rest_within`, while resetting any one-shot uniform velocity
    /// impulse to inherit).
    pub fn retarget(&mut self, target: T, now: f64) {
        let anim = Anim {
            blend: self.blend,
            velocity: self.velocity,
            rest_within: self.rest_within,
            ..Anim::new(self.curve)
        };
        self.animate_to(target, anim, now);
    }

    /// Gesture handoff: continue from the current position with `velocity` on `curve`.
    pub fn release(&mut self, velocity: T, target: T, curve: impl Into<Curve>, now: f64) {
        let v = lanes(&velocity);
        let tg = lanes(&target);
        let curve = curve.into();
        self.curve = curve;
        self.blend = Blend::Auto;
        self.velocity = Velocity::Inherit;
        self.rest_within = None;
        let eps = self.eps;
        for i in 0..T::LANES {
            let x = self.target[i] + self.layers[i].sample(now).0;
            self.restart_lane(i, x, v[i], tg[i], curve, Blend::Merge, now, eps);
        }
    }

    /// Value at `now`.
    pub fn sample(&self, now: f64) -> T {
        let mut out = [0.0; MAX_LANES];
        for (i, slot) in out.iter_mut().enumerate().take(T::LANES) {
            *slot = self.target[i] + self.layers[i].sample(now).0;
        }
        T::read_lanes(&out[..T::LANES])
    }

    /// Velocity at `now`, units per second.
    pub fn velocity(&self, now: f64) -> T {
        let mut out = [0.0; MAX_LANES];
        for (i, slot) in out.iter_mut().enumerate().take(T::LANES) {
            *slot = self.layers[i].sample(now).1;
        }
        T::read_lanes(&out[..T::LANES])
    }

    pub fn target(&self) -> T {
        T::read_lanes(&self.target[..T::LANES])
    }

    /// When every lane is within its settle thresholds for good.
    pub fn settle_time(&self) -> f64 {
        self.layers[..T::LANES]
            .iter()
            .filter(|l| l.kind != Kind::Rest)
            .map(|l| l.end)
            .fold(f64::NEG_INFINITY, f64::max)
    }

    pub fn is_settled(&self, now: f64) -> bool {
        now >= self.settle_time()
    }
}
