//! Square root, cube root, and overflow-safe Euclidean hypotenuse.

use crate::bits::EXP_MASK64;
use crate::bits::FRAC_MASK64;
use crate::bits::SIGN64;
use crate::bits::dd_ldexp;
use crate::bits::ldexp;
use crate::bits::normalize_f64;
use crate::dd::Dd;
use crate::dd::quick_two_sum;
use crate::dd::two_prod;

const TWO_NEG52: f64 = f64::from_bits(0x3cb0_0000_0000_0000);
const TWO_53: f64 = f64::from_bits(0x4340_0000_0000_0000);

/// Computes the correctly rounded IEEE-754 square root of `x`.
///
/// Seeds via Newton iteration on the normalized significand and verifies the exact 54-bit integer
/// root `floor(sqrt(m * 2^54))` in `u128`. Because `(2q + 1)^2` can never equal the even integer
/// `m * 2^54`, every half-way candidate has a strictly positive remainder and rounds up.
pub fn sqrt(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    let b = x.to_bits();
    if (b & !SIGN64) == 0 {
        return x;
    }
    if (b & SIGN64) != 0 {
        return f64::NAN;
    }
    if (b & EXP_MASK64) == EXP_MASK64 {
        return x;
    }
    let (mut m, mut e) = normalize_f64(b);
    if (e & 1) != 0 {
        m <<= 1;
        e -= 1;
    }
    let k = e >> 1;
    let g = (m as f64) * TWO_NEG52;
    let mut y = 0.5 * (1.0 + g);
    for _ in 0..6 {
        y = 0.5 * (y + g / y);
    }
    let n = u128::from(m) << 54;
    let mut s = (y * TWO_53) as u128;
    while s * s > n {
        s -= 1;
    }
    while (s + 1) * (s + 1) <= n {
        s += 1;
    }
    let q = ((s >> 1) + (s & 1)) as u64;
    f64::from_bits((((k + 1023) as u64) << 52) | (q & FRAC_MASK64))
}

/// Computes the correctly rounded IEEE-754 square root of `x` (`f32`).
///
/// Widening to `f64` and narrowing back is free of double rounding because `53 >= 2 * 24 + 2`.
#[inline]
pub fn sqrtf(x: f32) -> f32 {
    sqrt(f64::from(x)) as f32
}

/// Computes the double-double square root of a non-negative `Dd`.
#[inline]
pub(crate) fn dd_sqrt(a: Dd) -> Dd {
    let r = sqrt(a.hi);
    if r == 0.0 {
        return Dd::from_f64(0.0);
    }
    let r2 = two_prod(r, r);
    let diff = (a.hi - r2.hi) + (a.lo - r2.lo);
    quick_two_sum(r, diff / (2.0 * r))
}

/// Computes the real cube root of `x` (preserving the sign of `x`, including `-0.0`).
pub fn cbrt(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    let b = x.to_bits();
    let sign = b & SIGN64;
    let abits = b & !SIGN64;
    if abits == 0 || (abits & EXP_MASK64) == EXP_MASK64 {
        return x;
    }
    let (m, e) = normalize_f64(abits);
    let rem = e.rem_euclid(3);
    let k = e.div_euclid(3);
    let scale = f64::from_bits(((1023 - 52 + rem) as u64) << 52);
    let g = (m as f64) * scale;
    let mut y = if g < 2.0 {
        0.45 + 0.55 * g
    } else if g < 4.5 {
        0.85 + 0.2 * g
    } else {
        1.2 + 0.1 * g
    };
    for _ in 0..4 {
        let y3 = y * y * y;
        y = y * (y3 + 2.0 * g) / (2.0 * y3 + g);
    }
    let y2 = two_prod(y, y);
    let y3 = y2.mul_f64(y);
    let num = y3.add_f64(-g);
    let y_dd = quick_two_sum(y, -(num.hi / (3.0 * y2.hi)));
    let res = ldexp(y_dd.to_f64(), k);
    f64::from_bits(res.to_bits() | sign)
}

/// Computes the real cube root of `x` (`f32`).
#[inline]
pub fn cbrtf(x: f32) -> f32 {
    cbrt(f64::from(x)) as f32
}

/// Computes `sqrt(x^2 + y^2)` without intermediate overflow or underflow.
///
/// Follows IEEE-754: if either operand is infinite, returns `+inf` even when the other is `NaN`.
pub fn hypot(x: f64, y: f64) -> f64 {
    let mut xb = x.to_bits() & !SIGN64;
    let mut yb = y.to_bits() & !SIGN64;
    if xb == EXP_MASK64 || yb == EXP_MASK64 {
        return f64::INFINITY;
    }
    if xb > EXP_MASK64 || yb > EXP_MASK64 {
        return f64::NAN;
    }
    if xb < yb {
        core::mem::swap(&mut xb, &mut yb);
    }
    if yb == 0 {
        return f64::from_bits(xb);
    }
    let (_, e) = normalize_f64(xb);
    let a = ldexp(f64::from_bits(xb), -e);
    let b = ldexp(f64::from_bits(yb), -e);
    let s = two_prod(a, a).add(two_prod(b, b));
    let r = dd_sqrt(s);
    dd_ldexp(r.hi, r.lo, e)
}

/// Computes `sqrt(x^2 + y^2)` without intermediate overflow or underflow (`f32`).
#[inline]
pub fn hypotf(x: f32, y: f32) -> f32 {
    hypot(f64::from(x), f64::from(y)) as f32
}
