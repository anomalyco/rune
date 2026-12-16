//! Exponential functions (`exp`, `exp2`, `expm1`) for `f64` and `f32`.

use crate::bits::dd_ldexp;
use crate::bits::fabs;
use crate::bits::ldexp;
use crate::bits::rint;
use crate::dd::Dd;
use crate::dd::two_sum;

pub(crate) const LN2_DD: Dd = Dd::from_bits(0x3fe6_2e42_fefa_39ef, 0x3c7a_bc9e_3b39_803f);
const LN2_HALF: f64 = f64::from_bits(0x3fd6_2e42_fefa_39ef);
const LN2_1: f64 = f64::from_bits(0x3fe6_2e42_fef0_0000);
const LN2_2: f64 = f64::from_bits(0x3dd4_73de_6af0_0000);
const LN2_3: f64 = f64::from_bits(0x3ba3_c767_3007_e5ed);
const LOG2E_HI: f64 = f64::from_bits(0x3ff7_1547_652b_82fe);

const TINY_55: f64 = f64::from_bits(0x3c80_0000_0000_0000); // 2^-55
const TINY_56: f64 = f64::from_bits(0x3c70_0000_0000_0000); // 2^-56

const INV_6: Dd = Dd::from_bits(0x3fc5_5555_5555_5555, 0x3c65_5555_5555_5555);
const INV_24: Dd = Dd::from_bits(0x3fa5_5555_5555_5555, 0x3c45_5555_5555_5555);

// `1/5! .. 1/17!` for `e^r - 1` on `|r| <= ln(2) / 2`.
const EXP_TAIL: [f64; 13] = [
    f64::from_bits(0x3f81_1111_1111_1111), f64::from_bits(0x3f56_c16c_16c1_6c17), f64::from_bits(0x3f2a_01a0_1a01_a01a),
    f64::from_bits(0x3efa_01a0_1a01_a01a), f64::from_bits(0x3ec7_1de3_a556_c734), f64::from_bits(0x3e92_7e4f_b778_9f5c),
    f64::from_bits(0x3e5a_e645_67f5_44e4), f64::from_bits(0x3e21_eed8_eff8_d898), f64::from_bits(0x3de6_1246_13a8_6d09),
    f64::from_bits(0x3da9_3974_a8c0_7c9d), f64::from_bits(0x3d6a_e7f3_e733_b81f), f64::from_bits(0x3d2a_e7f3_e733_b81f),
    f64::from_bits(0x3ce9_52c7_7030_ad4a),
];

/// Evaluates `e^r - 1` in double-double precision for `|r| <= ln(2) / 2 + eps`.
#[inline]
fn exp_m1_core(r: Dd) -> Dd {
    if fabs(r.hi) < TINY_55 {
        return r;
    }
    let r2 = r.sqr();
    let r3 = r2.mul(r);
    let r4 = r2.sqr();
    let z = r.hi;
    let mut p = 0.0;
    for &c in EXP_TAIL.iter().rev() {
        p = p * z + c;
    }
    let tail = (r4.hi * z) * p;
    r.add(Dd::new(0.5 * r2.hi, 0.5 * r2.lo))
        .add(r3.mul(INV_6))
        .add(r4.mul(INV_24))
        .add_f64(tail)
}

#[inline]
fn exp_reduce(x: f64) -> (i32, Dd) {
    let k = rint(x * LOG2E_HI);
    let mut r = two_sum(x, -(k * LN2_1));
    r = r.add_f64(-(k * LN2_2));
    r = r.add_f64(-(k * LN2_3));
    (k as i32, r)
}

/// Computes `0.5 * e^x` without overflowing prematurely in `(709.78, 710.47]`.
#[inline]
pub(crate) fn exp_half(x: f64) -> f64 {
    if x > 710.5 {
        return f64::INFINITY;
    }
    if x < -746.0 {
        return 0.0;
    }
    let (k, r) = exp_reduce(x);
    let y = exp_m1_core(r).add_f64(1.0);
    dd_ldexp(y.hi, y.lo, k - 1)
}

/// Computes `e^x` in double-double precision for moderate `|x| < 40`.
#[inline]
pub(crate) fn exp_dd_small(x: f64) -> Dd {
    let (k, r) = exp_reduce(x);
    let y = exp_m1_core(r).add_f64(1.0);
    Dd::new(ldexp(y.hi, k), ldexp(y.lo, k))
}

/// Computes `e^x - 1` in double-double precision for finite `x` with `|x| < 60`.
#[inline]
pub(crate) fn expm1_dd(x: f64) -> Dd {
    let ax = fabs(x);
    if ax < TINY_55 {
        return Dd::from_f64(x);
    }
    if ax < LN2_HALF {
        return exp_m1_core(Dd::from_f64(x));
    }
    if x < -60.0 {
        return Dd::from_f64(-1.0);
    }
    let (k, r) = exp_reduce(x);
    let y = exp_m1_core(r).add_f64(1.0);
    let scaled = Dd::new(ldexp(y.hi, k), ldexp(y.lo, k));
    scaled.add_f64(-1.0)
}

/// Evaluates `2^t` from a double-double exponent `t` with single subnormal rounding.
#[inline]
pub(crate) fn exp2_dd_to_f64(t: Dd) -> f64 {
    if t.hi > 1025.0 {
        return f64::INFINITY;
    }
    if t.hi < -1076.0 {
        return 0.0;
    }
    let k = rint(t.hi);
    let f = t.add_f64(-k);
    let r = f.mul(LN2_DD);
    let y = exp_m1_core(r).add_f64(1.0);
    dd_ldexp(y.hi, y.lo, k as i32)
}

/// Computes `e^x` (the natural exponential function).
#[inline]
pub fn exp(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x == 0.0 {
        return 1.0;
    }
    if x > 710.0 {
        return f64::INFINITY;
    }
    if x < -746.0 {
        return 0.0;
    }
    if fabs(x) < TINY_56 {
        return 1.0;
    }
    let (k, r) = exp_reduce(x);
    let y = exp_m1_core(r).add_f64(1.0);
    dd_ldexp(y.hi, y.lo, k)
}

/// Computes `e^x - 1` accurately even when `x` is close to zero.
#[inline]
pub fn expm1(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 {
        return x;
    }
    if x > 710.0 {
        return f64::INFINITY;
    }
    if x < -38.0 {
        return -1.0;
    }
    if fabs(x) < TINY_55 {
        return x;
    }
    if x > 60.0 {
        return exp(x);
    }
    expm1_dd(x).to_f64()
}

/// Computes `2^x`, returning exact powers of two for integer exponents.
#[inline]
pub fn exp2(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x >= 1024.0 {
        return f64::INFINITY;
    }
    if x <= -1075.0 {
        return 0.0;
    }
    if fabs(x) < TINY_55 {
        return 1.0;
    }
    let k = rint(x);
    let f = x - k;
    if f == 0.0 {
        return ldexp(1.0, k as i32);
    }
    let r = LN2_DD.mul_f64(f);
    let y = exp_m1_core(r).add_f64(1.0);
    dd_ldexp(y.hi, y.lo, k as i32)
}

/// Computes `e^x` (`f32`).
#[inline]
pub fn expf(x: f32) -> f32 {
    exp(f64::from(x)) as f32
}

/// Computes `2^x` (`f32`).
#[inline]
pub fn exp2f(x: f32) -> f32 {
    exp2(f64::from(x)) as f32
}

/// Computes `e^x - 1` (`f32`).
#[inline]
pub fn expm1f(x: f32) -> f32 {
    expm1(f64::from(x)) as f32
}
