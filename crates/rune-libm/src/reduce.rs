//! Argument reduction modulo `pi / 2` for trigonometric functions.
//!
//! Uses a four-part Cody-Waite reduction for `|x| <= 2^20 * pi/2` and an exact Payne-Hanek
//! reduction over 1,344 precomputed bits of `2 / pi` for larger finite arguments.

use crate::bits::FRAC_MASK64;
use crate::bits::SIGN64;
use crate::bits::fabs;
use crate::bits::ldexp;
use crate::bits::rint;
use crate::dd::Dd;
use crate::dd::two_sum;

pub(crate) const PI_DD: Dd = Dd::from_bits(0x4009_21fb_5444_2d18, 0x3ca1_a626_3314_5c07);
pub(crate) const PIO2_DD: Dd = Dd::from_bits(0x3ff9_21fb_5444_2d18, 0x3c91_a626_3314_5c07);
pub(crate) const PIO4_HI: f64 = f64::from_bits(0x3fe9_21fb_5444_2d18);
const FRAC_2_PI: f64 = f64::from_bits(0x3fe4_5f30_6dc9_c883);

// Cody-Waite pieces of `pi / 2`; `PIO2_1` and `PIO2_2` have 20 trailing zero bits so products
// with integers `|k| < 2^33` are exact.
const PIO2_1: f64 = f64::from_bits(0x3ff9_21fb_5440_0000);
const PIO2_2: f64 = f64::from_bits(0x3dd0_b461_1a60_0000);
const PIO2_3: f64 = f64::from_bits(0x3ba3_198a_2e03_7073);
const PIO2_4: f64 = f64::from_bits(0x3841_2902_4e08_8a68);

const CODY_WAITE_LIMIT: f64 = 1_647_099.0;
const TWO_NEG32: f64 = f64::from_bits(0x3df0_0000_0000_0000);
const TWO_NEG64: f64 = f64::from_bits(0x3bf0_0000_0000_0000);

// Top 1,344 bits of `2 / pi` in big-endian `u64` words: `sum INV_PI2[i] * 2^(-64 * (i + 1))`.
const INV_PI2: [u64; 21] = [
    0xa2f9_836e_4e44_1529, 0xfc27_57d1_f534_ddc0, 0xdb62_9599_3c43_9041,
    0xfe51_63ab_debb_c561, 0xb724_6e3a_424d_d2e0, 0x0649_2eea_09d1_921c,
    0xfe1d_eb1c_b129_a73e, 0xe882_35f5_2ebb_4484, 0xe99c_7026_b45f_7e41,
    0x3991_d639_8353_39f4, 0x9c84_5f8b_bdf9_283b, 0x1ff8_97ff_de05_980f,
    0xef2f_118b_5a0a_6d1f, 0x6d36_7ecf_27cb_09b7, 0x4f46_3f66_9e5f_ea2d,
    0x7527_bac7_ebe5_f17b, 0x3d07_39f7_8a52_92ea, 0x6bfb_5fb1_1f8d_5d08,
    0x5603_3046_fc7b_6bab, 0xf0cf_bc20_9af4_361d, 0xa9e3_9161_5ee6_1b08,
];

/// Reduces finite `x` to `x = k * (pi / 2) + r` with `|r| <= pi / 4` and returns `(k & 3, r)`.
#[inline]
pub(crate) fn rem_pio2(x: f64) -> (i32, Dd) {
    if fabs(x) <= CODY_WAITE_LIMIT {
        let k = rint(x * FRAC_2_PI);
        let mut r = two_sum(x, -(k * PIO2_1));
        r = r.add_f64(-(k * PIO2_2));
        r = r.add_f64(-(k * PIO2_3));
        r = r.add_f64(-(k * PIO2_4));
        return ((k as i64 as i32) & 3, r);
    }
    payne_hanek(x)
}

#[inline]
fn get_u64_at(acc: &[u64; 6], lo_bit: u32) -> u64 {
    let word_from_lsb = (lo_bit / 64) as usize;
    let rem = lo_bit % 64;
    if word_from_lsb >= 6 {
        return 0;
    }
    let idx = 5 - word_from_lsb;
    let low = acc[idx];
    if rem == 0 {
        return low;
    }
    let high = if idx > 0 { acc[idx - 1] } else { 0 };
    (high << (64 - rem)) | (low >> rem)
}

#[cold]
#[inline(never)]
fn payne_hanek(x: f64) -> (i32, Dd) {
    let b = x.to_bits();
    let neg = (b & SIGN64) != 0;
    let abits = b & !SIGN64;
    let m = u128::from((1_u64 << 52) | (abits & FRAC_MASK64));
    let e = ((abits >> 52) as i32) - 1023;
    let p = e - 52;
    let k0 = if p >= 66 { ((p - 2) / 64) as usize } else { 0 };

    let mut acc = [0_u64; 6];
    let mut carry = 0_u128;
    let mut j = 4_usize;
    loop {
        let prod = m * u128::from(INV_PI2[k0 + j]) + carry;
        acc[j + 1] = prod as u64;
        carry = prod >> 64;
        if j == 0 {
            break;
        }
        j -= 1;
    }
    acc[0] = carry as u64;

    let rshift = (64 * (k0 as i32 + 5) - p) as u32;
    let mut q = (get_u64_at(&acc, rshift) & 3) as i32;
    let mut w0 = get_u64_at(&acc, rshift - 64);
    let mut w1 = get_u64_at(&acc, rshift - 128);
    let mut w2 = get_u64_at(&acc, rshift - 192);

    let fneg = (w0 & SIGN64) != 0;
    if fneg {
        q = (q + 1) & 3;
        let (nw2, c1) = (!w2).overflowing_add(1);
        let (nw1, c0) = (!w1).overflowing_add(u64::from(c1));
        w0 = (!w0).wrapping_add(u64::from(c0));
        w1 = nw1;
        w2 = nw2;
    }

    let (t0, t1, lz) = if w0 != 0 {
        let l0 = w0.leading_zeros();
        if l0 == 0 {
            (w0, w1, 0_u32)
        } else {
            ((w0 << l0) | (w1 >> (64 - l0)), (w1 << l0) | (w2 >> (64 - l0)), l0)
        }
    } else if w1 != 0 {
        let l1 = w1.leading_zeros();
        if l1 == 0 {
            (w1, w2, 64_u32)
        } else {
            ((w1 << l1) | (w2 >> (64 - l1)), w2 << l1, 64 + l1)
        }
    } else if w2 != 0 {
        let l2 = w2.leading_zeros();
        (w2 << l2, 0_u64, 128 + l2)
    } else {
        let rq = if neg { (4 - q) & 3 } else { q };
        return (rq, Dd::from_f64(0.0));
    };

    let f0 = (t0 >> 32) as f64;
    let f1 = (t0 & 0xffff_ffff) as f64;
    let f2 = (t1 >> 32) as f64;
    let f3 = (t1 & 0xffff_ffff) as f64;
    let f_dd = two_sum(ldexp(f0, 32), f1)
        .add_f64(f2 * TWO_NEG32)
        .add_f64(f3 * TWO_NEG64);
    let scale = -(64 + lz as i32);
    let mut f_scaled = Dd::new(ldexp(f_dd.hi, scale), ldexp(f_dd.lo, scale));
    if fneg {
        f_scaled = f_scaled.neg();
    }
    let mut r = f_scaled.mul(PIO2_DD);
    if neg {
        q = (4 - q) & 3;
        r = r.neg();
    }
    (q, r)
}
