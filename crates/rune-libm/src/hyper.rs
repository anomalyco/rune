//! Hyperbolic functions (`sinh`, `cosh`, `tanh`) for `f64` and `f32`.

use crate::bits::copysign;
use crate::bits::fabs;
use crate::dd::Dd;
use crate::exp::exp_dd_small;
use crate::exp::exp_half;
use crate::exp::expm1_dd;

const TINY_27: f64 = f64::from_bits(0x3e40_0000_0000_0000); // 2^-27
const TINY_28: f64 = f64::from_bits(0x3e30_0000_0000_0000); // 2^-28

/// Computes the hyperbolic sine of `x`.
#[inline]
pub fn sinh(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    let ax = fabs(x);
    if ax < TINY_28 {
        return x;
    }
    if ax < 28.0 {
        let t = expm1_dd(ax);
        let r = t.add(t.div(t.add_f64(1.0)));
        return copysign(0.5 * r.to_f64(), x);
    }
    if ax > 710.5 {
        return copysign(f64::INFINITY, x);
    }
    copysign(exp_half(ax), x)
}

/// Computes the hyperbolic cosine of `x`.
#[inline]
pub fn cosh(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    let ax = fabs(x);
    if ax < TINY_27 {
        return 1.0;
    }
    if ax < 28.0 {
        let t = exp_dd_small(ax);
        return 0.5 * t.add(Dd::from_f64(1.0).div(t)).to_f64();
    }
    if ax > 710.5 {
        return f64::INFINITY;
    }
    exp_half(ax)
}

/// Computes the hyperbolic tangent of `x`.
#[inline]
pub fn tanh(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    let ax = fabs(x);
    if ax < TINY_28 {
        return x;
    }
    if ax >= 20.0 {
        return copysign(1.0, x);
    }
    let t = expm1_dd(2.0 * ax);
    copysign(t.div(t.add_f64(2.0)).to_f64(), x)
}

/// Computes the hyperbolic sine of `x` (`f32`).
#[inline]
pub fn sinhf(x: f32) -> f32 {
    sinh(f64::from(x)) as f32
}

/// Computes the hyperbolic cosine of `x` (`f32`).
#[inline]
pub fn coshf(x: f32) -> f32 {
    cosh(f64::from(x)) as f32
}

/// Computes the hyperbolic tangent of `x` (`f32`).
#[inline]
pub fn tanhf(x: f32) -> f32 {
    tanh(f64::from(x)) as f32
}
