//! Logarithmic functions (`ln`, `log`, `log2`, `log10`, `log1p`) for `f64` and `f32`.

use crate::bits::FRAC_MASK64;
use crate::bits::fabs;
use crate::bits::normalize_f64;
use crate::dd::Dd;
use crate::dd::two_sum;
use crate::exp::LN2_DD;

const LOG2E_DD: Dd = Dd::from_bits(0x3ff7_1547_652b_82fe, 0x3c77_77d0_ffda_0d24);
const LOG10E_DD: Dd = Dd::from_bits(0x3fdb_cb7b_1526_e50e, 0x3c69_5355_baaa_fad3);
const SQRT2: f64 = f64::from_bits(0x3ff6_a09e_667f_3bcd);
const LOG1P_LO: f64 = f64::from_bits(0xbfd2_bec3_3301_8867);
const LOG1P_HI: f64 = f64::from_bits(0x3fda_8279_99fc_ef32);
const TINY_55: f64 = f64::from_bits(0x3c80_0000_0000_0000); // 2^-55
const TWO_54: f64 = f64::from_bits(0x4350_0000_0000_0000); // 2^54

pub(crate) const INV_3: Dd = Dd::from_bits(0x3fd5_5555_5555_5555, 0x3c75_5555_5555_5555);
pub(crate) const INV_5: Dd = Dd::from_bits(0x3fc9_9999_9999_999a, 0xbc69_9999_9999_999a);
pub(crate) const INV_7: Dd = Dd::from_bits(0x3fc2_4924_9249_2492, 0x3c62_4924_9249_2492);

// `1/9, 1/11, ..., 1/29` for `ln((1 + s) / (1 - s))` on `|s| <= 3 - 2*sqrt(2)`.
const LOG_TAIL: [f64; 11] = [
    f64::from_bits(0x3fbc_71c7_1c71_c71c), f64::from_bits(0x3fb7_45d1_745d_1746), f64::from_bits(0x3fb3_b13b_13b1_3b14),
    f64::from_bits(0x3fb1_1111_1111_1111), f64::from_bits(0x3fae_1e1e_1e1e_1e1e), f64::from_bits(0x3faa_f286_bca1_af28),
    f64::from_bits(0x3fa8_6186_1861_8618), f64::from_bits(0x3fa6_42c8_590b_2164), f64::from_bits(0x3fa4_7ae1_47ae_147b),
    f64::from_bits(0x3fa2_f684_bda1_2f68), f64::from_bits(0x3fa1_a7b9_611a_7b96),
];

/// Evaluates `ln(1 + f)` in double-double precision (~80 bits relative) for `f` in `[-0.3, 0.42]`.
#[inline]
fn ln_1p_core(f: Dd) -> Dd {
    if fabs(f.hi) < TINY_55 {
        return f;
    }
    let s = f.div(f.add_f64(2.0));
    let s2 = s.sqr();
    let s4 = s2.sqr();
    let s6 = s4.mul(s2);
    let z = s2.hi;
    let mut p = 0.0;
    for &c in LOG_TAIL.iter().rev() {
        p = p * z + c;
    }
    let tail = (s6.hi * z) * p;
    let acc = s2
        .mul(INV_3)
        .add_f64(1.0)
        .add(s4.mul(INV_5))
        .add(s6.mul(INV_7))
        .add_f64(tail);
    let res = s.mul(acc);
    Dd::new(2.0 * res.hi, 2.0 * res.lo)
}

#[inline]
fn ln_split(x: f64) -> (i32, Dd) {
    let (m_int, mut k) = normalize_f64(x.to_bits());
    let mut m = f64::from_bits((1023_u64 << 52) | (m_int & FRAC_MASK64));
    if m >= SQRT2 {
        m *= 0.5;
        k += 1;
    }
    (k, ln_1p_core(Dd::from_f64(m - 1.0)))
}

#[inline]
fn ln_dd(x: f64) -> Dd {
    let (k, lnm) = ln_split(x);
    if k == 0 {
        return lnm;
    }
    LN2_DD.mul_f64(f64::from(k)).add(lnm)
}

/// Computes `log2(x)` in double-double precision for positive finite `x`.
#[inline]
pub(crate) fn log2_dd(x: f64) -> Dd {
    let (k, lnm) = ln_split(x);
    if lnm.hi == 0.0 {
        return Dd::from_f64(f64::from(k));
    }
    lnm.mul(LOG2E_DD).add_f64(f64::from(k))
}

/// Computes the natural logarithm of `x`.
#[inline]
pub fn ln(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x < 0.0 {
        return f64::NAN;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return x;
    }
    if x == 1.0 {
        return 0.0;
    }
    ln_dd(x).to_f64()
}

/// Alias for [`ln`] matching `libm::log`.
#[inline]
pub fn log(x: f64) -> f64 {
    ln(x)
}

/// Computes the base-2 logarithm of `x`.
#[inline]
pub fn log2(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x < 0.0 {
        return f64::NAN;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return x;
    }
    if x == 1.0 {
        return 0.0;
    }
    log2_dd(x).to_f64()
}

/// Computes the base-10 logarithm of `x`.
#[inline]
pub fn log10(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x < 0.0 {
        return f64::NAN;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return x;
    }
    if x == 1.0 {
        return 0.0;
    }
    ln_dd(x).mul(LOG10E_DD).to_f64()
}

/// Computes `ln(1 + x)` accurately even when `x` is close to zero.
#[inline]
pub fn log1p(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 {
        return x;
    }
    if x < -1.0 {
        return f64::NAN;
    }
    if x == -1.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return x;
    }
    if fabs(x) < TINY_55 {
        return x;
    }
    if x >= LOG1P_LO && x <= LOG1P_HI {
        return ln_1p_core(Dd::from_f64(x)).to_f64();
    }
    if x > TWO_54 {
        return ln_dd(x).to_f64();
    }
    let u = two_sum(1.0, x);
    ln_dd(u.hi).add_f64(u.lo / u.hi).to_f64()
}

/// Computes the natural logarithm of `x` (`f32`).
#[inline]
pub fn lnf(x: f32) -> f32 {
    ln(f64::from(x)) as f32
}

/// Alias for [`lnf`] matching `libm::logf`.
#[inline]
pub fn logf(x: f32) -> f32 {
    ln(f64::from(x)) as f32
}

/// Computes the base-2 logarithm of `x` (`f32`).
#[inline]
pub fn log2f(x: f32) -> f32 {
    log2(f64::from(x)) as f32
}

/// Computes the base-10 logarithm of `x` (`f32`).
#[inline]
pub fn log10f(x: f32) -> f32 {
    log10(f64::from(x)) as f32
}

/// Computes `ln(1 + x)` (`f32`).
#[inline]
pub fn log1pf(x: f32) -> f32 {
    log1p(f64::from(x)) as f32
}
