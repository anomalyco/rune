//! Trigonometric functions (`sin`, `cos`, `tan`, `sincos`) for `f64` and `f32`.

use crate::bits::fabs;
use crate::dd::Dd;
use crate::reduce::rem_pio2;

const TINY_27: f64 = f64::from_bits(0x3e40_0000_0000_0000); // 2^-27
const TINY_55: f64 = f64::from_bits(0x3c80_0000_0000_0000); // 2^-55

const INV_6: Dd = Dd::from_bits(0x3fc5_5555_5555_5555, 0x3c65_5555_5555_5555);
const INV_24: Dd = Dd::from_bits(0x3fa5_5555_5555_5555, 0x3c45_5555_5555_5555);
const INV_120: Dd = Dd::from_bits(0x3f81_1111_1111_1111, 0x3c01_1111_1111_1111);
const INV_720: Dd = Dd::from_bits(0x3f56_c16c_16c1_6c17, 0xbbef_49f4_9f49_f49f);

// `-1/7! .. +1/19!` for the `sin` Taylor tail on `|r| <= pi / 4`.
const SIN_TAIL: [f64; 7] = [
    f64::from_bits(0xbf2a_01a0_1a01_a01a), f64::from_bits(0x3ec7_1de3_a556_c734), f64::from_bits(0xbe5a_e645_67f5_44e4),
    f64::from_bits(0x3de6_1246_13a8_6d09), f64::from_bits(0xbd6a_e7f3_e733_b81f), f64::from_bits(0x3ce9_52c7_7030_ad4a),
    f64::from_bits(0xbc62_f49b_4681_4157),
];

// `+1/8! .. -1/18!` for the `cos` Taylor tail on `|r| <= pi / 4`.
const COS_TAIL: [f64; 6] = [
    f64::from_bits(0x3efa_01a0_1a01_a01a), f64::from_bits(0xbe92_7e4f_b778_9f5c), f64::from_bits(0x3e21_eed8_eff8_d898),
    f64::from_bits(0xbda9_3974_a8c0_7c9d), f64::from_bits(0x3d2a_e7f3_e733_b81f), f64::from_bits(0xbca6_8278_63b9_7d97),
];

#[inline]
fn kernel_sin(r: Dd) -> Dd {
    if fabs(r.hi) < TINY_27 {
        return r;
    }
    let r2 = r.sqr();
    let r3 = r2.mul(r);
    let r5 = r3.mul(r2);
    let z = r2.hi;
    let mut p = 0.0;
    for &c in SIN_TAIL.iter().rev() {
        p = p * z + c;
    }
    let tail = (r5.hi * z) * p;
    r.sub(r3.mul(INV_6)).add(r5.mul(INV_120)).add_f64(tail)
}

#[inline]
fn kernel_cos(r: Dd) -> Dd {
    if fabs(r.hi) < TINY_55 {
        return Dd::from_f64(1.0);
    }
    let r2 = r.sqr();
    let r4 = r2.sqr();
    let r6 = r4.mul(r2);
    let z = r2.hi;
    let mut p = 0.0;
    for &c in COS_TAIL.iter().rev() {
        p = p * z + c;
    }
    let tail = (r6.hi * z) * p;
    Dd::new(-0.5 * r2.hi, -0.5 * r2.lo)
        .add_f64(1.0)
        .add(r4.mul(INV_24))
        .sub(r6.mul(INV_720))
        .add_f64(tail)
}

/// Computes the sine of `x` (in radians).
#[inline]
pub fn sin(x: f64) -> f64 {
    if !x.is_finite() {
        return f64::NAN;
    }
    if fabs(x) < TINY_27 {
        return x;
    }
    let (q, r) = rem_pio2(x);
    let v = if (q & 1) == 0 {
        kernel_sin(r).to_f64()
    } else {
        kernel_cos(r).to_f64()
    };
    if (q & 2) != 0 { -v } else { v }
}

/// Computes the cosine of `x` (in radians).
#[inline]
pub fn cos(x: f64) -> f64 {
    if !x.is_finite() {
        return f64::NAN;
    }
    if fabs(x) < TINY_27 {
        return 1.0;
    }
    let (q, r) = rem_pio2(x);
    let v = if (q & 1) == 0 {
        kernel_cos(r).to_f64()
    } else {
        kernel_sin(r).to_f64()
    };
    if q == 1 || q == 2 { -v } else { v }
}

/// Simultaneously computes `(sin(x), cos(x))` with a single range reduction.
#[inline]
pub fn sincos(x: f64) -> (f64, f64) {
    if !x.is_finite() {
        return (f64::NAN, f64::NAN);
    }
    if fabs(x) < TINY_27 {
        return (x, 1.0);
    }
    let (q, r) = rem_pio2(x);
    let ks = kernel_sin(r).to_f64();
    let kc = kernel_cos(r).to_f64();
    match q {
        0 => (ks, kc),
        1 => (kc, -ks),
        2 => (-ks, -kc),
        _ => (-kc, ks),
    }
}

/// Computes the tangent of `x` (in radians).
#[inline]
pub fn tan(x: f64) -> f64 {
    if !x.is_finite() {
        return f64::NAN;
    }
    if fabs(x) < TINY_27 {
        return x;
    }
    let (q, r) = rem_pio2(x);
    let ks = kernel_sin(r);
    let kc = kernel_cos(r);
    if (q & 1) == 0 {
        ks.div(kc).to_f64()
    } else {
        kc.neg().div(ks).to_f64()
    }
}

/// Computes the sine of `x` in radians (`f32`).
#[inline]
pub fn sinf(x: f32) -> f32 {
    sin(f64::from(x)) as f32
}

/// Computes the cosine of `x` in radians (`f32`).
#[inline]
pub fn cosf(x: f32) -> f32 {
    cos(f64::from(x)) as f32
}

/// Computes the tangent of `x` in radians (`f32`).
#[inline]
pub fn tanf(x: f32) -> f32 {
    tan(f64::from(x)) as f32
}

/// Simultaneously computes `(sin(x), cos(x))` (`f32`).
#[inline]
pub fn sincosf(x: f32) -> (f32, f32) {
    let (s, c) = sincos(f64::from(x));
    (s as f32, c as f32)
}
