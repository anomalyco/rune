//! One analytic segment of motion for one scalar lane.
//!
//! Every curve is written as `value(t) = target + offset(t − t0)` where the offset decays to 0.
//! A lane's presented value is its target plus the sum of its layers' offsets. Sample-and-restart
//! retargeting ("merge", SwiftUI springs) keeps one layer; Core-Animation-style additive retargeting
//! pushes another. Both start from exact `(x, v)`, so position and velocity stay continuous.

use crate::curve::Curve;
use crate::easing::Easing;
use crate::math::{exp, sin_cos};
use crate::spring::Spring;

/// Settle thresholds: below these the residual offset and speed are invisible, so the lane can
/// snap to `(target, 0)` and go dormant.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Eps {
    pub pos: f32,
    pub vel: f32,
}

impl Eps {
    /// Builds a position-only settle threshold from a positive finite position epsilon.
    ///
    /// Velocity is set to `f32::INFINITY` so `Layer::settle_after` and `Layer::decay` settle
    /// as soon as the remaining future position envelope stays within `pos`, without waiting for
    /// a coupled `10 * pos` speed tail. [`PropClass::eps`](crate::PropClass::eps) and
    /// [`Spring::settling_duration_from`](crate::Spring::settling_duration_from) keep their
    /// explicit position + velocity thresholds unchanged.
    #[inline]
    pub(crate) fn from_pos(pos: f32) -> Eps {
        Eps { pos, vel: f32::INFINITY }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Kind {
    /// Contributes nothing.
    Rest,
    /// ζ < 1: e^{−στ}(A cos ωd τ + B sin ωd τ). c = [A, B, C, D, σ, ωd], v = e^{−στ}(C cos + D sin).
    Under,
    /// ζ = 1: (A + Bτ) e^{−ωτ}. c = [A, B, C, D, ω, _], v = (C + Dτ) e^{−ωτ}.
    Critical,
    /// ζ > 1: c1 e^{r1 τ} + c2 e^{r2 τ}. c = [c1, c2, r1, r2, _, _].
    Over,
    /// Exponential decay (fling): A e^{−kτ}. c = [A, k, ..].
    Decay,
    /// Eased tween from offset Δ to 0, plus a carried velocity that fades out. c = [Δ, d, 1/d, carry, ..].
    Tween,
    /// Cubic polynomial a + bτ + cτ² + dτ³ until τ = dur (Hermite keyframes). c = [a, b, c, d, dur, _].
    Poly,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Layer {
    pub t0: f64,
    /// Absolute time after which the offset and its velocity are below `Eps` (or exactly 0).
    pub end: f64,
    pub c: [f32; 6],
    pub kind: Kind,
    pub easing: Easing,
}

/// Longest any single layer may run before it is considered settled.
const MAX_SETTLE: f64 = 120.0;

/// Computes `(effective_duration, next_origin)` for a [`crate::Blend::Proportional`] tween
/// retarget, matching CSS Transitions' reversing shortening factor.
///
/// When `in_flight` and heading back toward `origin` (`target == origin` or `target - x` opposes
/// `old_target - origin`), scales `duration` by `(|target - x| / |old_target - origin|).clamp(0, 1)`.
/// Flips `origin` to `old_target` when shortened or returning exactly to `origin` so repeated
/// mid-flight flips keep the full endpoint span; otherwise resets `origin` to `x`.
pub(crate) fn proportional_tween(
    duration: f32,
    in_flight: bool,
    origin: f32,
    old_target: f32,
    x: f32,
    target: f32,
) -> (f32, f32) {
    if !duration.is_finite() || duration <= 0.0 {
        return (0.0, target);
    }
    if in_flight {
        let old_span = f64::from(old_target) - f64::from(origin);
        if old_span != 0.0 && old_span.is_finite() {
            let new_delta = f64::from(target) - f64::from(x);
            let exact_reverse = target == origin;
            let opposes = (old_span > 0.0 && new_delta < 0.0) || (old_span < 0.0 && new_delta > 0.0);
            if exact_reverse || opposes {
                let ratio = new_delta.abs() / old_span.abs();
                if ratio.is_finite() {
                    if ratio < 1.0 {
                        let frac = ratio.max(0.0) as f32;
                        let scaled = if frac == 0.0 { 0.0 } else { duration * frac };
                        return (scaled, old_target);
                    }
                    if exact_reverse {
                        return (duration, old_target);
                    }
                }
            }
        }
    }
    (duration, x)
}

impl Layer {
    pub const REST: Layer =
        Layer { t0: 0.0, end: f64::NEG_INFINITY, c: [0.0; 6], kind: Kind::Rest, easing: Easing::Linear };

    /// A layer for `curve` that starts at `t0` with `offset` (= position − target) and `velocity`.
    pub fn start(curve: &Curve, t0: f64, offset: f32, velocity: f32, eps: Eps) -> Layer {
        match *curve {
            Curve::Spring(s) => Layer::spring(s, t0, offset, velocity, eps),
            Curve::Tween { duration, easing } => Layer::tween(duration, easing, t0, offset, velocity),
            Curve::Decay(d) => Layer::decay(d.k(), t0, velocity, eps),
            Curve::Hermite { duration, end_velocity } => {
                Layer::hermite(duration, t0, offset, velocity, end_velocity)
            }
            Curve::Instant => Layer::REST,
        }
    }

    pub fn spring(s: Spring, t0: f64, offset: f32, v0: f32, eps: Eps) -> Layer {
        let mut layer = Layer::spring_unbounded(s, t0, offset, v0);
        if layer.kind != Kind::Rest {
            layer.end = t0 + layer.settle_after(eps);
        }
        layer
    }

    /// A spring layer that never ends; for one-off sampling where no settle bound is needed.
    pub fn spring_unbounded(s: Spring, t0: f64, offset: f32, v0: f32) -> Layer {
        if !t0.is_finite() || !offset.is_finite() || !v0.is_finite() || (offset == 0.0 && v0 == 0.0) {
            return Layer::REST;
        }
        let omega = s.omega();
        let zeta = s.zeta();
        if !omega.is_finite() || omega <= 0.0 || !zeta.is_finite() || zeta <= 0.0 {
            return Layer::REST;
        }
        let a = offset;
        let (kind, c) = if (zeta - 1.0).abs() < 1e-4 {
            let b = v0 + omega * a;
            (Kind::Critical, [a, b, b - omega * a, -omega * b, omega, 0.0])
        } else if zeta < 1.0 {
            let sigma = zeta * omega;
            let wd = omega * (1.0 - zeta * zeta).sqrt();
            let b = (v0 + sigma * a) / wd;
            (Kind::Under, [a, b, b * wd - sigma * a, -a * wd - sigma * b, sigma, wd])
        } else {
            // Rationalized roots in f64 avoid catastrophic cancellation in `zeta - sqrt(zeta^2 - 1)`
            // when `zeta` is large (e.g., `bounce = -0.9999`), keeping `r2 < r1 < 0`.
            let w = f64::from(omega);
            let z = f64::from(zeta);
            let sum = z + (z * z - 1.0).sqrt();
            let r1 = -w / sum;
            let r2 = -w * sum;
            let inv_diff = 1.0 / (r1 - r2);
            let c1 = (f64::from(v0) - r2 * f64::from(a)) * inv_diff;
            let c2 = (r1 * f64::from(a) - f64::from(v0)) * inv_diff;
            (Kind::Over, [c1 as f32, c2 as f32, r1 as f32, r2 as f32, 0.0, 0.0])
        };
        if !c.iter().all(|v| v.is_finite()) {
            return Layer::REST;
        }
        Layer { t0, end: f64::INFINITY, c, kind, easing: Easing::Linear }
    }

    /// `velocity` is the motion carried in from before the tween; it fades out by the end.
    pub fn tween(duration: f32, easing: Easing, t0: f64, offset: f32, velocity: f32) -> Layer {
        if !t0.is_finite()
            || !duration.is_finite()
            || duration <= 0.0
            || !offset.is_finite()
            || !velocity.is_finite()
            || (offset == 0.0 && velocity == 0.0)
        {
            return Layer::REST;
        }
        let dur = f64::from(duration).min(MAX_SETTLE);
        let dur_f32 = dur as f32;
        let inv = 1.0 / dur_f32;
        if inv <= 0.0 || !inv.is_finite() {
            return Layer::REST;
        }
        Layer {
            t0,
            end: t0 + dur,
            c: [offset, dur_f32, inv, velocity, 0.0, 0.0],
            kind: Kind::Tween,
            easing,
        }
    }

    /// Exponential decay with rate `k` (1/s). The lane's target is the projected rest point
    /// `x + v/k`, and the offset starts at `−v/k`.
    pub fn decay(k: f32, t0: f64, v0: f32, eps: Eps) -> Layer {
        if !t0.is_finite() || !k.is_finite() || k <= 0.0 || !v0.is_finite() || v0 == 0.0 {
            return Layer::REST;
        }
        let a = -v0 / k;
        if !a.is_finite() {
            return Layer::REST;
        }
        let mut layer = Layer { t0, end: 0.0, c: [a, k, 0.0, 0.0, 0.0, 0.0], kind: Kind::Decay, easing: Easing::Linear };
        let mut tau = (f64::from(a.abs()) / f64::from(eps.pos)).ln();
        if eps.vel.is_finite() {
            tau = tau.max((f64::from(v0.abs()) / f64::from(eps.vel)).ln());
        }
        let t = tau / f64::from(k);
        layer.end = t0 + if t.is_nan() { MAX_SETTLE } else { t.clamp(0.0, MAX_SETTLE) };
        layer
    }

    /// Cubic Hermite from `(offset, v0)` to `(0, v1)` over `duration`: C¹ keyframe splines.
    pub fn hermite(duration: f32, t0: f64, offset: f32, v0: f32, v1: f32) -> Layer {
        if !t0.is_finite()
            || !duration.is_finite()
            || duration <= 0.0
            || !offset.is_finite()
            || !v0.is_finite()
            || !v1.is_finite()
            || (offset == 0.0 && v0 == 0.0 && v1 == 0.0)
        {
            return Layer::REST;
        }
        let d = f64::from(duration).min(MAX_SETTLE);
        let a = f64::from(offset);
        let b = f64::from(v0);
        let v1d = f64::from(v1);
        let d2 = d * d;
        let cc = ((-3.0 * a - (2.0 * b + v1d) * d) / d2) as f32;
        let dd = ((2.0 * a + (v1d + b) * d) / (d2 * d)) as f32;
        let df = d as f32;
        if !(cc.is_finite() && dd.is_finite() && (2.0 * cc).is_finite() && (3.0 * dd).is_finite() && df > 0.0) {
            return Layer::REST;
        }
        Layer { t0, end: t0 + d, c: [offset, v0, cc, dd, df, 0.0], kind: Kind::Poly, easing: Easing::Linear }
    }

    /// `(offset, velocity)` at absolute time `now`. Physics layers return exactly `(0, 0)` once
    /// `now ≥ end`; timed layers (tweens, keyframe cubics) hold their end state, so the velocity
    /// a keyframe ends with is handed to the next one.
    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    pub fn sample(&self, now: f64) -> (f32, f32) {
        if self.kind == Kind::Rest
            || (now >= self.end && !matches!(self.kind, Kind::Tween | Kind::Poly))
        {
            return (0.0, 0.0);
        }
        let tau = (now - self.t0).max(0.0) as f32;
        let c = &self.c;
        match self.kind {
            Kind::Under => {
                let e = exp(-c[4] * tau);
                if e == 0.0 {
                    return (0.0, 0.0);
                }
                let (s, co) = sin_cos(c[5] * tau);
                (e * (c[0] * co + c[1] * s), e * (c[2] * co + c[3] * s))
            }
            Kind::Critical => {
                let e = exp(-c[4] * tau);
                if e == 0.0 {
                    return (0.0, 0.0);
                }
                if tau == 0.0 {
                    return (c[0], c[2]);
                }
                ((c[0] + c[1] * tau) * e, (c[2] + c[3] * tau) * e)
            }
            Kind::Over => {
                let e1 = exp(c[2] * tau);
                let e2 = exp(c[3] * tau);
                let (p1, v1) = if e1 == 0.0 { (0.0, 0.0) } else { (c[0] * e1, c[0] * c[2] * e1) };
                let (p2, v2) = if e2 == 0.0 { (0.0, 0.0) } else { (c[1] * e2, c[1] * c[3] * e2) };
                (p1 + p2, v1 + v2)
            }
            Kind::Decay => {
                let e = exp(-c[1] * tau);
                if e == 0.0 {
                    return (0.0, 0.0);
                }
                (c[0] * e, -c[1] * c[0] * e)
            }
            Kind::Tween => {
                let tau = tau.min(c[1]);
                let u = (tau * c[2]).min(1.0);
                let (y, dy) = self.easing.eval_with_slope(u);
                let w = 1.0 - u;
                let g = tau * w * w;
                let dg = w * (1.0 - 3.0 * u);
                (c[0] * (1.0 - y) + c[3] * g, -c[0] * dy * c[2] + c[3] * dg)
            }
            Kind::Poly => {
                let tau = tau.min(c[4]);
                let (a, b, cc, d) = (c[0], c[1], c[2], c[3]);
                (a + tau * (b + tau * (cc + tau * d)), b + tau * (2.0 * cc + tau * 3.0 * d))
            }
            Kind::Rest => (0.0, 0.0),
        }
    }

    /// Seconds after `t0` until the remaining future `|offset| ≤ eps.pos` (and, when `eps.vel`
    /// is finite, remaining future `|velocity| ≤ eps.vel`) for good.
    fn settle_after(&self, eps: Eps) -> f64 {
        let c = self.c.map(f64::from);
        let (ep, ev) = (f64::from(eps.pos), f64::from(eps.vel));
        let check_vel = ev.is_finite();
        let t = match self.kind {
            Kind::Under => {
                // Envelopes: |offset| ≤ hypot(A, B) e^{−στ}, |v| ≤ hypot(C, D) e^{−στ}.
                let sigma = c[4];
                let mut tau = (c[0].hypot(c[1]) / ep).ln();
                if check_vel {
                    tau = tau.max((c[2].hypot(c[3]) / ev).ln());
                }
                tau / sigma
            }
            Kind::Critical => {
                // Each of offset and velocity is (a + bτ) e^{−ωτ}: its remaining maximum is at τ or
                // at its single extremum (psychopomp `settling_time`).
                let omega = c[4];
                let tail = |a: f64, b: f64, t: f64| {
                    let at = |t: f64| ((a + b * t) * (-omega * t).exp()).abs();
                    let ext = if b == 0.0 { -1.0 } else { 1.0 / omega - a / b };
                    at(t).max(if ext > t { at(ext) } else { 0.0 })
                };
                let ok = |t: f64| tail(c[0], c[1], t) <= ep && (!check_vel || tail(c[2], c[3], t) <= ev);
                bisect(ok, 1.0 / omega)
            }
            Kind::Over => {
                // Each of offset and velocity is a e^{r1 τ} + b e^{r2 τ} with r2 < r1 < 0: at most
                // one stationary point, so the remaining maximum is at τ or at that extremum.
                let (r1, r2) = (c[2], c[3]);
                let tail = |a: f64, b: f64, t: f64| {
                    let at = |t: f64| (a * (r1 * t).exp() + b * (r2 * t).exp()).abs();
                    let mut peak = at(t);
                    if a != 0.0 && b != 0.0 && r1 < 0.0 && r2 < r1 {
                        let ratio = -(b * r2) / (a * r1);
                        if ratio > 0.0 && ratio.is_finite() {
                            let ext = ratio.ln() / (r1 - r2);
                            if ext > t {
                                peak = peak.max(at(ext));
                            }
                        }
                    }
                    peak
                };
                let ok = |t: f64| {
                    tail(c[0], c[1], t) <= ep && (!check_vel || tail(c[0] * r1, c[1] * r2, t) <= ev)
                };
                bisect(ok, -1.0 / r1)
            }
            _ => 0.0,
        };
        if t.is_nan() { MAX_SETTLE } else { t.clamp(0.0, MAX_SETTLE) }
    }
}

/// Smallest `t ≥ 0` with `ok(t)` for a predicate that stays true once true.
fn bisect(ok: impl Fn(f64) -> bool, scale: f64) -> f64 {
    if ok(0.0) {
        return 0.0;
    }
    let mut hi = scale.max(1e-3);
    while !ok(hi) {
        hi *= 2.0;
        if hi > MAX_SETTLE {
            return MAX_SETTLE;
        }
    }
    let mut lo = 0.0;
    for _ in 0..40 {
        let mid = 0.5 * (lo + hi);
        if ok(mid) {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    hi
}

#[cfg(test)]
mod bench {
    use super::*;
    use std::hint::black_box;
    use std::time::Instant;

    // rune-motion has no Rune dependencies; this benchmark runs natively.
    #[allow(clippy::disallowed_methods)]
    fn now() -> Instant { Instant::now() }

    #[test]
    #[ignore]
    fn bench_layer_kinds() {
        let n = 100_000;
        for (name, s) in [("under", Spring::new(3.0, 0.3)), ("critical", Spring::new(3.0, 0.0))] {
            let layers: Vec<Layer> = (0..n)
                .map(|i| Layer::spring(s, 0.0, -100.0 - (i % 13) as f32, 0.0, Eps { pos: 1e-3, vel: 1e-2 }))
                .collect();
            let mut out = vec![0.0f32; n];
            let t0 = now();
            for f in 0..120 {
                let now = f as f64 / 120.0;
                for (o, l) in out.iter_mut().zip(&layers) {
                    let (a, b) = l.sample(now);
                    *o = a + b;
                }
                black_box(&out);
            }
            println!("{name}: {:.2} ns/lane", t0.elapsed().as_nanos() as f64 / (120 * n) as f64);
        }
        let xs: Vec<f32> = (0..n).map(|i| -(i as f32) * 1e-4).collect();
        let t0 = now();
        let mut acc = 0.0;
        for _ in 0..120 {
            for &x in &xs {
                acc += exp(black_box(x));
            }
        }
        black_box(acc);
        println!("exp: {:.2} ns", t0.elapsed().as_nanos() as f64 / (120 * n) as f64);
        let t0 = now();
        for _ in 0..120 {
            for &x in &xs {
                let (s, c) = sin_cos(black_box(x * 100.0));
                acc += s + c;
            }
        }
        black_box(acc);
        println!("sin_cos: {:.2} ns", t0.elapsed().as_nanos() as f64 / (120 * n) as f64);
    }
}
