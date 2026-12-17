//! Correctly rounded (single-rounding) IEEE-754 fused multiply-add for `f64` and `f32`.

use core::cmp::Ordering;

use crate::bits::EXP_MASK64;
use crate::bits::FRAC_MASK64;
use crate::bits::SIGN64;
use crate::bits::normalize_f64;
use crate::dd::two_sum;

/// Packs `(-1)^neg * (m + sticky_eps) * 2^e` (`m > 0`) into an `f64` with round-to-nearest-even.
fn pack_u128_f64(neg: bool, m: u128, sticky: bool, e: i32) -> f64 {
    let sign = if neg { SIGN64 } else { 0 };
    let top = 127 - m.leading_zeros() as i32;
    let mut unbiased = e + top;
    if unbiased > 1023 {
        return f64::from_bits(sign | EXP_MASK64);
    }
    if unbiased >= -1022 {
        let mut q = match top.cmp(&52) {
            Ordering::Greater => {
                let sh = (top - 52) as u32;
                let mut hi = (m >> sh) as u64;
                let rem = m & ((1_u128 << sh) - 1);
                let half = 1_u128 << (sh - 1);
                if rem > half || (rem == half && (sticky || (hi & 1) == 1)) {
                    hi += 1;
                }
                hi
            }
            Ordering::Less => (m as u64) << (52 - top) as u32,
            Ordering::Equal => m as u64,
        };
        if q == (1_u64 << 53) {
            q >>= 1;
            unbiased += 1;
            if unbiased > 1023 {
                return f64::from_bits(sign | EXP_MASK64);
            }
        }
        return f64::from_bits(sign | (((unbiased + 1023) as u64) << 52) | (q & FRAC_MASK64));
    }
    let sh = -1074 - e;
    if sh > 128 {
        return f64::from_bits(sign);
    }
    if sh == 128 {
        let half = 1_u128 << 127;
        let bit = u64::from(m > half || (m == half && sticky));
        return f64::from_bits(sign | bit);
    }
    let q = if sh > 0 {
        let s = sh as u32;
        let mut hi = (m >> s) as u64;
        let rem = m & ((1_u128 << s) - 1);
        let half = 1_u128 << (s - 1);
        if rem > half || (rem == half && (sticky || (hi & 1) == 1)) {
            hi += 1;
        }
        hi
    } else {
        (m as u64) << (-sh) as u32
    };
    f64::from_bits(sign | q)
}

/// Computes `(x * y) + z` with a single IEEE-754 round-to-nearest-even rounding.
///
/// Uses an exact 106-bit integer product in `u128` aligned to 126 bits plus a sticky bit so
/// intermediate overflow, underflow, and cancellation never alter the final rounding. `NaN` sign
/// bits and payloads are not canonicalized and follow IEEE-754's unspecified payload semantics.
pub fn fma(x: f64, y: f64, z: f64) -> f64 {
    let xb = x.to_bits();
    let yb = y.to_bits();
    let zb = z.to_bits();
    if (xb & EXP_MASK64) == EXP_MASK64
        || (yb & EXP_MASK64) == EXP_MASK64
        || (zb & EXP_MASK64) == EXP_MASK64
    {
        // Two finite operands have a finite exact product, so adding ±inf yields `z` even when
        // IEEE-754 `x * y` alone would overflow to the opposite infinity.
        if x.is_finite() && y.is_finite() && z.is_infinite() {
            return z;
        }
        return x * y + z;
    }
    let xab = xb & !SIGN64;
    let yab = yb & !SIGN64;
    let zab = zb & !SIGN64;
    if xab == 0 || yab == 0 {
        return x * y + z;
    }
    if zab == 0 {
        return x * y;
    }
    let ps = ((xb ^ yb) & SIGN64) != 0;
    let zs = (zb & SIGN64) != 0;
    let (mx, ex) = normalize_f64(xab);
    let (my, ey) = normalize_f64(yab);
    let (mz, ez) = normalize_f64(zab);

    let mut pm = u128::from(mx) * u128::from(my);
    let mut pe = ex + ey - 104;
    if pm < (1_u128 << 105) {
        pm <<= 1;
        pe -= 1;
    }
    let p_hi = pm << 20;
    pe -= 20;
    let z_hi = u128::from(mz) << 73;
    let ze = ez - 125;

    let (big_m, big_e, big_s, sm_m, sm_e, sm_s) = if pe >= ze {
        (p_hi, pe, ps, z_hi, ze, zs)
    } else {
        (z_hi, ze, zs, p_hi, pe, ps)
    };
    let diff = (big_e - sm_e) as u32;
    let (sm_sh, sticky) = if diff >= 126 {
        (0_u128, true)
    } else if diff == 0 {
        (sm_m, false)
    } else {
        (sm_m >> diff, (sm_m & ((1_u128 << diff) - 1)) != 0)
    };

    let (res_s, res_m, res_sticky) = if big_s == sm_s {
        (big_s, big_m + sm_sh, sticky)
    } else {
        match big_m.cmp(&sm_sh) {
            Ordering::Greater => (big_s, big_m - sm_sh - u128::from(sticky), sticky),
            Ordering::Less => (sm_s, sm_sh - big_m, false),
            Ordering::Equal => return 0.0,
        }
    };
    pack_u128_f64(res_s, res_m, res_sticky, big_e)
}

/// Computes `(a * b) + c` (`f32`) with a single IEEE-754 rounding via exact `f64` multiplication
/// and Boldo-Melquiond round-to-odd adjustment. `NaN` sign bits and payloads follow IEEE-754's
/// unspecified payload semantics.
#[inline]
pub fn fmaf(a: f32, b: f32, c: f32) -> f32 {
    let xy = f64::from(a) * f64::from(b);
    let z = f64::from(c);
    let sum = two_sum(xy, z);
    let mut s = sum.hi;
    let err = sum.lo;
    if !s.is_finite() {
        return (xy + z) as f32;
    }
    let sb = s.to_bits();
    if err != 0.0 && (sb & 1) == 0 {
        if (err > 0.0) == (s > 0.0) {
            s = f64::from_bits(sb + 1);
        } else {
            s = f64::from_bits(sb - 1);
        }
    }
    s as f32
}
