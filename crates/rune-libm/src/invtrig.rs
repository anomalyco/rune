//! Inverse trigonometric functions (`atan`, `atan2`, `asin`, `acos`) for `f64` and `f32`.

use crate::bits::SIGN64;
use crate::bits::copysign;
use crate::bits::fabs;
use crate::bits::ldexp;
use crate::bits::normalize_f64;
use crate::dd::Dd;
use crate::dd::two_sum;
use crate::log::INV_3;
use crate::log::INV_5;
use crate::log::INV_7;
use crate::reduce::PI_DD;
use crate::reduce::PIO2_DD;
use crate::reduce::PIO4_HI;
use crate::roots::dd_sqrt;

const TINY_28: f64 = f64::from_bits(0x3e30_0000_0000_0000); // 2^-28
const TINY_57: f64 = f64::from_bits(0x3c60_0000_0000_0000); // 2^-57
const HUGE_55: f64 = f64::from_bits(0x4360_0000_0000_0000); // 2^55
const FRAC_1_SQRT2: f64 = f64::from_bits(0x3fe6_a09e_667f_3bcd);

// `atan(c)` in double-double precision for exact binary centers `0.25, 0.5, 0.75, 1, 1.5, 2, 3, 6`.
const ATAN_TABLE: [Dd; 8] = [
    Dd::from_bits(0x3fcf_5b75_f92c_80dd, 0x3c68_ab6e_3cf7_afbd),
    Dd::from_bits(0x3fdd_ac67_0561_bb4f, 0x3c7a_2b7f_222f_65e2),
    Dd::from_bits(0x3fe4_978f_a326_9ee1, 0x3c72_419a_87f2_a458),
    Dd::from_bits(0x3fe9_21fb_5444_2d18, 0x3c81_a626_3314_5c07),
    Dd::from_bits(0x3fef_730b_d281_f69b, 0x3c70_0788_7af0_cbbd),
    Dd::from_bits(0x3ff1_b6e1_92eb_be44, 0x3c9b_1b46_6a88_828e),
    Dd::from_bits(0x3ff3_fc17_6b7a_8560, 0xbc44_41a3_bd3f_1083),
    Dd::from_bits(0x3ff6_7d88_63bc_99bd, 0xbc99_b7bd_2e1e_8c9c),
];

// `+1/9, -1/11, ..., -1/27` for `atan(t)` on `|t| <= 0.125`.
const ATAN_TAIL: [f64; 10] = [
    f64::from_bits(0x3fbc_71c7_1c71_c71c), f64::from_bits(0xbfb7_45d1_745d_1746), f64::from_bits(0x3fb3_b13b_13b1_3b14),
    f64::from_bits(0xbfb1_1111_1111_1111), f64::from_bits(0x3fae_1e1e_1e1e_1e1e), f64::from_bits(0xbfaa_f286_bca1_af28),
    f64::from_bits(0x3fa8_6186_1861_8618), f64::from_bits(0xbfa6_42c8_590b_2164), f64::from_bits(0x3fa4_7ae1_47ae_147b),
    f64::from_bits(0xbfa2_f684_bda1_2f68),
];

#[inline]
fn atan_small(t: Dd) -> Dd {
    if fabs(t.hi) < TINY_28 {
        return t;
    }
    let t2 = t.sqr();
    let t4 = t2.sqr();
    let t6 = t4.mul(t2);
    let z = t2.hi;
    let mut p = 0.0;
    for &c in ATAN_TAIL.iter().rev() {
        p = p * z + c;
    }
    let tail = (t6.hi * z) * p;
    let acc = t2
        .mul(INV_3)
        .neg()
        .add_f64(1.0)
        .add(t4.mul(INV_5))
        .sub(t6.mul(INV_7))
        .add_f64(tail);
    t.mul(acc)
}

#[inline]
fn atan_pos_dd(z: Dd) -> Dd {
    let x = z.hi;
    let (c, base) = if x <= 0.125 {
        return atan_small(z);
    } else if x <= 0.375 {
        (0.25, ATAN_TABLE[0])
    } else if x <= 0.625 {
        (0.5, ATAN_TABLE[1])
    } else if x <= 0.875 {
        (0.75, ATAN_TABLE[2])
    } else if x <= 1.25 {
        (1.0, ATAN_TABLE[3])
    } else if x <= 1.75 {
        (1.5, ATAN_TABLE[4])
    } else if x <= 2.5 {
        (2.0, ATAN_TABLE[5])
    } else if x <= 4.0 {
        (3.0, ATAN_TABLE[6])
    } else if x <= 8.0 {
        (6.0, ATAN_TABLE[7])
    } else if x > HUGE_55 {
        return PIO2_DD;
    } else {
        let inv = Dd::from_f64(1.0).div(z);
        return PIO2_DD.sub(atan_small(inv));
    };
    let t = z.add_f64(-c).div(z.mul_f64(c).add_f64(1.0));
    base.add(atan_small(t))
}

/// Computes the principal arctangent of `x`, in radians within `[-pi/2, pi/2]`.
#[inline]
pub fn atan(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 {
        return x;
    }
    let ax = fabs(x);
    if ax < TINY_28 {
        return x;
    }
    if ax.is_infinite() || ax > HUGE_55 {
        return copysign(PIO2_DD.hi, x);
    }
    copysign(atan_pos_dd(Dd::from_f64(ax)).to_f64(), x)
}

/// Computes the four-quadrant arctangent of `y / x`, in radians within `[-pi, pi]`.
pub fn atan2(y: f64, x: f64) -> f64 {
    if y.is_nan() || x.is_nan() {
        return f64::NAN;
    }
    let xneg = (x.to_bits() & SIGN64) != 0;
    let ay = fabs(y);
    let ax = fabs(x);
    if ay == 0.0 {
        return if xneg { copysign(PI_DD.hi, y) } else { y };
    }
    if ax == 0.0 {
        return copysign(PIO2_DD.hi, y);
    }
    if ay.is_infinite() && ax.is_infinite() {
        let mag = if xneg { 3.0 * PIO4_HI } else { PIO4_HI };
        return copysign(mag, y);
    }
    if ay.is_infinite() {
        return copysign(PIO2_DD.hi, y);
    }
    if ax.is_infinite() {
        let mag = if xneg { PI_DD.hi } else { 0.0 };
        return copysign(mag, y);
    }
    let (_, ey) = normalize_f64(ay.to_bits());
    let (_, ex) = normalize_f64(ax.to_bits());
    let res = if ay <= ax {
        if ex - ey > 60 {
            let mag = if xneg { PI_DD.hi } else { ay / ax };
            return copysign(mag, y);
        }
        let ratio = Dd::from_f64(ldexp(ay, -ex)).div(Dd::from_f64(ldexp(ax, -ex)));
        let a = atan_pos_dd(ratio);
        if xneg { PI_DD.sub(a) } else { a }
    } else {
        if ey - ex > 60 {
            return copysign(PIO2_DD.hi, y);
        }
        let ratio = Dd::from_f64(ldexp(ax, -ey)).div(Dd::from_f64(ldexp(ay, -ey)));
        let a = atan_pos_dd(ratio);
        if xneg { PIO2_DD.add(a) } else { PIO2_DD.sub(a) }
    };
    copysign(res.to_f64(), y)
}

/// Computes the principal arcsine of `x`, in radians within `[-pi/2, pi/2]`.
#[inline]
pub fn asin(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    let ax = fabs(x);
    if ax > 1.0 {
        return f64::NAN;
    }
    if ax < TINY_28 {
        return x;
    }
    if ax == 1.0 {
        return copysign(PIO2_DD.hi, x);
    }
    let one_m_x2 = two_sum(1.0, -ax).mul(two_sum(1.0, ax));
    let s = dd_sqrt(one_m_x2);
    let a = if ax <= FRAC_1_SQRT2 {
        atan_pos_dd(Dd::from_f64(ax).div(s))
    } else {
        PIO2_DD.sub(atan_pos_dd(s.div(Dd::from_f64(ax))))
    };
    copysign(a.to_f64(), x)
}

/// Computes the principal arccosine of `x`, in radians within `[0, pi]`.
#[inline]
pub fn acos(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    let ax = fabs(x);
    if ax > 1.0 {
        return f64::NAN;
    }
    if x == 1.0 {
        return 0.0;
    }
    if x == -1.0 {
        return PI_DD.hi;
    }
    if ax < TINY_57 {
        return PIO2_DD.hi;
    }
    let one_m_x2 = two_sum(1.0, -ax).mul(two_sum(1.0, ax));
    let s = dd_sqrt(one_m_x2);
    if x >= 0.5 {
        return atan_pos_dd(s.div(Dd::from_f64(x))).to_f64();
    }
    if x <= -0.5 {
        return PI_DD.sub(atan_pos_dd(s.div(Dd::from_f64(-x)))).to_f64();
    }
    let a = atan_pos_dd(Dd::from_f64(ax).div(s));
    if x < 0.0 {
        PIO2_DD.add(a).to_f64()
    } else {
        PIO2_DD.sub(a).to_f64()
    }
}

/// Computes the principal arctangent of `x` (`f32`).
#[inline]
pub fn atanf(x: f32) -> f32 {
    atan(f64::from(x)) as f32
}

/// Computes the four-quadrant arctangent of `y / x` (`f32`).
#[inline]
pub fn atan2f(y: f32, x: f32) -> f32 {
    atan2(f64::from(y), f64::from(x)) as f32
}

/// Computes the principal arcsine of `x` (`f32`).
#[inline]
pub fn asinf(x: f32) -> f32 {
    asin(f64::from(x)) as f32
}

/// Computes the principal arccosine of `x` (`f32`).
#[inline]
pub fn acosf(x: f32) -> f32 {
    acos(f64::from(x)) as f32
}
