//! Pure-`core` scalar math and RFC 6716 bit-exact integer approximations for CELT.

use core::f64::consts::{FRAC_PI_2, LN_2, SQRT_2};

const SUBNORMAL_THRESHOLD_F64: f64 = f64::from_bits(1u64 << 52);
const SUBNORMAL_SCALE_UP_F64: f64 = f64::from_bits((1_023 + 54) << 52);
const SUBNORMAL_SCALE_DOWN_F64: f64 = f64::from_bits((1_023 - 27) << 52);

/// Returns the 1-based position of the highest set bit of `x`, or `0` when `x == 0`.
#[inline]
pub const fn ilog(x: u32) -> u32 {
    u32::BITS - x.leading_zeros()
}

/// Computes `floor(sqrt(val))` exactly using integer arithmetic (RFC 6716 / libopus `isqrt32`).
#[inline]
pub fn isqrt32(mut val: u32) -> u32 {
    if val == 0 {
        return 0;
    }
    let mut g = 0u32;
    let mut bshift = (ilog(val) - 1) >> 1;
    let mut b = 1u32 << bshift;
    loop {
        let t = ((g << 1) + b) << bshift;
        if t <= val {
            g += b;
            val -= t;
        }
        b >>= 1;
        if bshift == 0 {
            break;
        }
        bshift -= 1;
    }
    g
}

/// Computes `sqrt(x)` in `f64` without `std` using IEEE-754 exponent halving and Newton-Raphson.
///
/// Returns `0.0` for non-positive or non-finite inputs.
#[inline]
pub(super) fn sqrt_f64(mut x: f64) -> f64 {
    if !x.is_finite() || x <= 0.0 {
        return 0.0;
    }
    let mut scale = 1.0;
    if x < SUBNORMAL_THRESHOLD_F64 {
        x *= SUBNORMAL_SCALE_UP_F64;
        scale = SUBNORMAL_SCALE_DOWN_F64;
    }
    let exp = ((x.to_bits() >> 52) & 0x7ff) as i32 - 1_023;
    let half_exp = (exp >> 1) + 1_023;
    let mut y = f64::from_bits((half_exp as u64) << 52);
    if (exp & 1) != 0 {
        y *= SQRT_2;
    }
    for _ in 0..6 {
        y = 0.5 * (y + x / y);
    }
    y * scale
}

/// Computes `sqrt(x)` in `f32` without `std` (returns `0.0` for non-positive or non-finite inputs).
#[inline]
pub fn sqrt_f32(x: f32) -> f32 {
    sqrt_f64(f64::from(x)) as f32
}

/// Computes `2^x` in `f32` without `std` using integer/fractional splitting and degree-9 Taylor
/// expansion in `f64` (accurate to 1 ULP across `[-126, 127]`).
#[inline]
pub fn exp2_f32(x: f32) -> f32 {
    if !x.is_finite() {
        return if x > 0.0 { f32::MAX } else { 0.0 };
    }
    if x < -126.0 {
        return 0.0;
    }
    if x >= 127.0 {
        return f32::from_bits(0x7f00_0000);
    }
    let xi = x as i32;
    let k = if (xi as f32) > x { xi - 1 } else { xi };
    let t = f64::from(x - k as f32) * LN_2;
    let poly = 1.0
        + t * (1.0
            + t * (0.5
                + t * (1.0 / 6.0
                    + t * (1.0 / 24.0
                        + t * (1.0 / 120.0
                            + t * (1.0 / 720.0
                                + t * (1.0 / 5_040.0 + t * (1.0 / 40_320.0 + t / 362_880.0))))))));
    let scale = f64::from_bits(((k + 1_023) as u64) << 52);
    (poly * scale) as f32
}

/// Computes `(sin(x), cos(x))` in `f64` without `std` via quadrant reduction and degree-15/16
/// Taylor polynomials (accurate to `< 1e-14` on bounded decoder angles).
#[inline]
pub fn sin_cos_f64(x: f64) -> (f64, f64) {
    let scaled = x / FRAC_PI_2;
    let quadrant = if scaled >= 0.0 {
        (scaled + 0.5) as i64
    } else {
        (scaled - 0.5) as i64
    };
    let r = x - (quadrant as f64) * FRAC_PI_2;
    let r2 = r * r;
    let s = r
        * (1.0
            + r2 * (-1.0 / 6.0
                + r2 * (1.0 / 120.0
                    + r2 * (-1.0 / 5_040.0
                        + r2 * (1.0 / 362_880.0
                            + r2 * (-1.0 / 39_916_800.0
                                + r2 * (1.0 / 6_227_020_800.0 - r2 / 1_307_674_368_000.0)))))));
    let c = 1.0
        + r2 * (-0.5
            + r2 * (1.0 / 24.0
                + r2 * (-1.0 / 720.0
                    + r2 * (1.0 / 40_320.0
                        + r2 * (-1.0 / 3_628_800.0
                            + r2 * (1.0 / 479_001_600.0
                                + r2 * (-1.0 / 87_178_291_200.0 + r2 / 20_922_789_888_000.0)))))));
    match quadrant.rem_euclid(4) {
        0 => (s, c),
        1 => (c, -s),
        2 => (-s, -c),
        _ => (-c, s),
    }
}

/// Advances the RFC 6716 CELT linear congruential PRNG (`celt_lcg_rand`).
#[inline]
pub(super) const fn celt_lcg_rand(seed: u32) -> u32 {
    seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223)
}

/// Bit-exact Q15 fractional multiplication (`FRAC_MUL16` in RFC 6716 / libopus).
#[inline]
pub(super) const fn frac_mul16(a: i32, b: i32) -> i32 {
    (16_384 + (a as i16 as i32) * (b as i16 as i32)) >> 15
}

/// Bit-exact cosine approximation (`bitexact_cos`) for split angle `x` in `0..=16_384` (Q14).
#[inline]
pub const fn bitexact_cos(x: i32) -> i32 {
    if x >= 16_384 {
        return 0;
    }
    let xi = x as i16 as i32;
    let x2 = (4_096 + xi * xi) >> 13;
    let r = (32_767 - x2) + frac_mul16(x2, -7_651 + frac_mul16(x2, 8_277 + frac_mul16(-626, x2)));
    1 + r
}

/// Bit-exact `log2(isin / icos)` approximation (`bitexact_log2tan`) in Q11 for bit splitting.
#[inline]
pub fn bitexact_log2tan(isin: i32, icos: i32) -> i32 {
    let clamped_cos = icos.clamp(1, 32_767);
    let clamped_sin = isin.clamp(1, 32_767);
    let lc = ilog(clamped_cos as u32) as i32;
    let ls = ilog(clamped_sin as u32) as i32;
    let c = clamped_cos << (15 - lc);
    let s = clamped_sin << (15 - ls);
    (ls - lc) * (1 << 11) + frac_mul16(s, frac_mul16(s, -2_597) + 7_932)
        - frac_mul16(c, frac_mul16(c, -2_597) + 7_932)
}
