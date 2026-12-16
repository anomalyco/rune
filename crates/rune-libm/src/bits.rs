//! IEEE-754 bit manipulation, rounding, and binary-exponent scaling.

use crate::dd::quick_two_sum;

pub(crate) const SIGN64: u64 = 1_u64 << 63;
const SIGN32: u32 = 1_u32 << 31;
pub(crate) const EXP_MASK64: u64 = 0x7ff0_0000_0000_0000;
pub(crate) const FRAC_MASK64: u64 = 0x000f_ffff_ffff_ffff;
const ONE_BITS64: u64 = 0x3ff0_0000_0000_0000;
const ONE_BITS32: u32 = 0x3f80_0000;
const TWO52: f64 = f64::from_bits(0x4330_0000_0000_0000);
const TWO23: f32 = f32::from_bits(0x4b00_0000);

/// Returns the absolute value of `x` without using `std`.
#[inline(always)]
pub const fn fabs(x: f64) -> f64 {
    f64::from_bits(x.to_bits() & !SIGN64)
}

/// Returns the absolute value of `x` (`f32`) without using `std`.
#[inline(always)]
pub const fn fabsf(x: f32) -> f32 {
    f32::from_bits(x.to_bits() & !SIGN32)
}

/// Returns a value with the magnitude of `x` and the sign of `y`.
#[inline(always)]
pub const fn copysign(x: f64, y: f64) -> f64 {
    f64::from_bits((x.to_bits() & !SIGN64) | (y.to_bits() & SIGN64))
}

/// Returns a value with the magnitude of `x` and the sign of `y` (`f32`).
#[inline(always)]
pub const fn copysignf(x: f32, y: f32) -> f32 {
    f32::from_bits((x.to_bits() & !SIGN32) | (y.to_bits() & SIGN32))
}

/// Truncates `x` toward zero, preserving `-0.0`, infinities, and `NaN`.
#[inline]
pub const fn trunc(x: f64) -> f64 {
    let b = x.to_bits();
    let e = ((b >> 52) & 0x7ff) as i32 - 1023;
    if e >= 52 {
        return x;
    }
    if e < 0 {
        return f64::from_bits(b & SIGN64);
    }
    let mask = (1_u64 << (52 - e)) - 1;
    f64::from_bits(b & !mask)
}

/// Truncates `x` toward zero (`f32`).
#[inline]
pub const fn truncf(x: f32) -> f32 {
    let b = x.to_bits();
    let e = ((b >> 23) & 0xff) as i32 - 127;
    if e >= 23 {
        return x;
    }
    if e < 0 {
        return f32::from_bits(b & SIGN32);
    }
    let mask = (1_u32 << (23 - e)) - 1;
    f32::from_bits(b & !mask)
}

/// Returns the largest integer less than or equal to `x`.
#[inline]
pub const fn floor(x: f64) -> f64 {
    let mut b = x.to_bits();
    let e = ((b >> 52) & 0x7ff) as i32 - 1023;
    if e >= 52 {
        return x;
    }
    if e < 0 {
        if (b & !SIGN64) == 0 {
            return x;
        }
        return if (b & SIGN64) != 0 { -1.0 } else { 0.0 };
    }
    let mask = (1_u64 << (52 - e)) - 1;
    if (b & mask) == 0 {
        return x;
    }
    if (b & SIGN64) != 0 {
        b = b.wrapping_add(mask + 1);
    }
    f64::from_bits(b & !mask)
}

/// Returns the largest integer less than or equal to `x` (`f32`).
#[inline]
pub const fn floorf(x: f32) -> f32 {
    let mut b = x.to_bits();
    let e = ((b >> 23) & 0xff) as i32 - 127;
    if e >= 23 {
        return x;
    }
    if e < 0 {
        if (b & !SIGN32) == 0 {
            return x;
        }
        return if (b & SIGN32) != 0 { -1.0 } else { 0.0 };
    }
    let mask = (1_u32 << (23 - e)) - 1;
    if (b & mask) == 0 {
        return x;
    }
    if (b & SIGN32) != 0 {
        b = b.wrapping_add(mask + 1);
    }
    f32::from_bits(b & !mask)
}

/// Returns the smallest integer greater than or equal to `x`.
#[inline]
pub const fn ceil(x: f64) -> f64 {
    if x.is_nan() { x } else { -floor(-x) }
}

/// Returns the smallest integer greater than or equal to `x` (`f32`).
#[inline]
pub const fn ceilf(x: f32) -> f32 {
    if x.is_nan() { x } else { -floorf(-x) }
}

/// Rounds `x` to the nearest integer, with half-way cases rounded away from zero.
#[inline]
pub const fn round(x: f64) -> f64 {
    let b = x.to_bits();
    let e = ((b >> 52) & 0x7ff) as i32 - 1023;
    if e >= 52 {
        return x;
    }
    if e < -1 {
        return f64::from_bits(b & SIGN64);
    }
    if e == -1 {
        return f64::from_bits((b & SIGN64) | ONE_BITS64);
    }
    let half = 1_u64 << (51 - e);
    let mask = (1_u64 << (52 - e)) - 1;
    f64::from_bits(b.wrapping_add(half) & !mask)
}

/// Rounds `x` to the nearest integer, half-way away from zero (`f32`).
#[inline]
pub const fn roundf(x: f32) -> f32 {
    let b = x.to_bits();
    let e = ((b >> 23) & 0xff) as i32 - 127;
    if e >= 23 {
        return x;
    }
    if e < -1 {
        return f32::from_bits(b & SIGN32);
    }
    if e == -1 {
        return f32::from_bits((b & SIGN32) | ONE_BITS32);
    }
    let half = 1_u32 << (22 - e);
    let mask = (1_u32 << (23 - e)) - 1;
    f32::from_bits(b.wrapping_add(half) & !mask)
}

/// Rounds `x` to the nearest integer, with half-way cases rounded to even.
#[inline]
pub fn rint(x: f64) -> f64 {
    let b = x.to_bits();
    let sign = b & SIGN64;
    let ax = f64::from_bits(b & !SIGN64);
    if ax.is_nan() || ax >= TWO52 {
        return x;
    }
    let y = (ax + TWO52) - TWO52;
    f64::from_bits((y.to_bits() & !SIGN64) | sign)
}

/// Rounds `x` to the nearest integer, half-way to even (`f32`).
#[inline]
pub fn rintf(x: f32) -> f32 {
    let b = x.to_bits();
    let sign = b & SIGN32;
    let ax = f32::from_bits(b & !SIGN32);
    if ax.is_nan() || ax >= TWO23 {
        return x;
    }
    let y = (ax + TWO23) - TWO23;
    f32::from_bits((y.to_bits() & !SIGN32) | sign)
}

/// Alias for [`rint`] (rounds to nearest integer, ties to even).
#[inline]
pub fn roundeven(x: f64) -> f64 {
    rint(x)
}

/// Alias for [`rintf`] (rounds to nearest integer, ties to even, `f32`).
#[inline]
pub fn roundevenf(x: f32) -> f32 {
    rintf(x)
}

/// Normalizes a positive, finite, nonzero `f64` bit pattern into `(mantissa, exponent)` with
/// `mantissa` in `[2^52, 2^53)` such that `value = mantissa * 2^(exponent - 52)`.
#[inline(always)]
pub(crate) const fn normalize_f64(abits: u64) -> (u64, i32) {
    let exp = (abits >> 52) as i32;
    let frac = abits & FRAC_MASK64;
    if exp == 0 {
        let shift = frac.leading_zeros() - 11;
        (frac << shift, -1022 - shift as i32)
    } else {
        ((1_u64 << 52) | frac, exp - 1023)
    }
}

/// Computes `x * 2^n` with exact IEEE-754 rounding for normals, subnormals, and overflow.
#[inline]
pub const fn ldexp(x: f64, n: i32) -> f64 {
    let b = x.to_bits();
    let sign = b & SIGN64;
    let abits = b & !SIGN64;
    if abits == 0 || (abits & EXP_MASK64) == EXP_MASK64 {
        return x;
    }
    if n > 2098 {
        return f64::from_bits(sign | EXP_MASK64);
    }
    if n < -2098 {
        return f64::from_bits(sign);
    }
    let (m, e) = normalize_f64(abits);
    let ne = e + n;
    if ne > 1023 {
        return f64::from_bits(sign | EXP_MASK64);
    }
    if ne >= -1022 {
        return f64::from_bits(sign | (((ne + 1023) as u64) << 52) | (m & FRAC_MASK64));
    }
    let shift = (-1022 - ne) as u32;
    if shift > 54 {
        return f64::from_bits(sign);
    }
    let mut q = m >> shift;
    let rem = m & ((1_u64 << shift) - 1);
    let half = 1_u64 << (shift - 1);
    if rem > half || (rem == half && (q & 1) == 1) {
        q += 1;
    }
    f64::from_bits(sign | q)
}

/// Computes `x * 2^n` (`f32`) with exact IEEE-754 rounding.
#[inline]
pub fn ldexpf(x: f32, n: i32) -> f32 {
    ldexp(f64::from(x), n.clamp(-300, 300)) as f32
}

/// Alias for [`ldexp`].
#[inline]
pub const fn scalbn(x: f64, n: i32) -> f64 {
    ldexp(x, n)
}

/// Alias for [`ldexpf`].
#[inline]
pub fn scalbnf(x: f32, n: i32) -> f32 {
    ldexpf(x, n)
}

/// Splits `x` into a normalized fraction `m` with `|m|` in `[0.5, 1.0)` and an exponent `e`
/// such that `x == m * 2^e`. Returns `(x, 0)` for `±0.0`, `±inf`, and `NaN`.
#[inline]
pub const fn frexp(x: f64) -> (f64, i32) {
    let b = x.to_bits();
    let sign = b & SIGN64;
    let abits = b & !SIGN64;
    if abits == 0 || (abits & EXP_MASK64) == EXP_MASK64 {
        return (x, 0);
    }
    let (m, e) = normalize_f64(abits);
    let frac = f64::from_bits(sign | (1022_u64 << 52) | (m & FRAC_MASK64));
    (frac, e + 1)
}

/// Splits `x` into `(m, e)` such that `x == m * 2^e` (`f32`).
#[inline]
pub const fn frexpf(x: f32) -> (f32, i32) {
    let (m, e) = frexp(x as f64);
    (m as f32, e)
}

/// Scales the non-overlapping double-double `hi + lo` by `2^n` with single rounding across the
/// normal/subnormal boundary (handling `shift == 1` directly and `shift >= 2` via round-to-odd).
#[inline]
pub(crate) fn dd_ldexp(hi: f64, lo: f64, n: i32) -> f64 {
    let sum = quick_two_sum(hi, lo);
    let mut s = sum.hi;
    let e = sum.lo;
    let b = s.to_bits();
    let abits = b & !SIGN64;
    if abits == 0 || (abits & EXP_MASK64) == EXP_MASK64 {
        return s;
    }
    let (m, exp) = normalize_f64(abits);
    if exp + n >= -1022 {
        return ldexp(s, n);
    }
    let shift = -1022 - (exp + n);
    if shift == 1 {
        let sign = b & SIGN64;
        let mut q = m >> 1;
        if (m & 1) == 1 {
            if e == 0.0 {
                q += q & 1;
            } else if (e > 0.0) == (s > 0.0) {
                q += 1;
            }
        }
        return f64::from_bits(sign | q);
    }
    if e != 0.0 && (b & 1) == 0 {
        if (e > 0.0) == (s > 0.0) {
            s = f64::from_bits(b + 1);
        } else {
            s = f64::from_bits(b - 1);
        }
    }
    ldexp(s, n)
}
