//! Exact IEEE-754 binary16 conversions (`f32`/`f64` <-> `f16`) and single-rounding decimal
//! `FromStr` parsing.

use core::{cmp::Ordering, num::ParseFloatError, str::FromStr};

use super::f16;

impl f16 {
    /// Converts an `f32` to `f16` using IEEE-754 round-to-nearest-even semantics,
    /// quieting signaling NaNs while preserving remaining payload bits.
    #[inline]
    #[must_use]
    pub const fn from_f32_const(value: f32) -> Self {
        let bits = value.to_bits();
        let sign = ((bits >> 16) & 0x8000) as u16;
        let exp = ((bits >> 23) & 0xFF) as i32;
        let mant = bits & 0x007F_FFFF;

        if exp == 255 {
            if mant == 0 {
                return Self(sign | 0x7C00);
            }
            return Self(sign | 0x7C00 | 0x0200 | ((mant >> 13) as u16));
        }

        if exp == 0 {
            // f32 zero or subnormal (< 2^-126) always underflows to signed zero in binary16.
            return Self(sign);
        }

        let unbiased = exp - 127;
        if unbiased > 15 {
            return Self(sign | 0x7C00);
        }

        if unbiased >= -14 {
            // Normal binary16 result (or carry into 0x7C00 infinity on max-mantissa round-up).
            let exp16 = (unbiased + 15) as u32;
            let round_bias = 0x0FFF + ((mant >> 13) & 1);
            let rounded = (exp16 << 10) + ((mant + round_bias) >> 13);
            return Self(sign | (rounded as u16));
        }

        if unbiased < -25 {
            return Self(sign);
        }

        // Subnormal binary16 (or carry into smallest normal 0x0400).
        let sig = mant | 0x0080_0000;
        let shift = (-1 - unbiased) as u32; // 14..=24
        let q = sig >> shift;
        let rem = sig & ((1u32 << shift) - 1);
        let half = 1u32 << (shift - 1);
        let round_up = if rem > half || (rem == half && (q & 1) != 0) {
            1u32
        } else {
            0u32
        };
        Self(sign | ((q + round_up) as u16))
    }

    /// Converts an `f32` to `f16` using IEEE-754 round-to-nearest-even semantics.
    #[inline]
    #[must_use]
    pub const fn from_f32(value: f32) -> Self {
        Self::from_f32_const(value)
    }

    /// Converts an `f64` directly to `f16` using IEEE-754 round-to-nearest-even semantics
    /// without intermediate `f32` double-rounding, quieting signaling NaNs while preserving
    /// remaining payload bits.
    #[inline]
    #[must_use]
    pub const fn from_f64_const(value: f64) -> Self {
        let bits = value.to_bits();
        let sign = ((bits >> 48) & 0x8000) as u16;
        let exp = ((bits >> 52) & 0x7FF) as i32;
        let mant = bits & 0x000F_FFFF_FFFF_FFFFu64;

        if exp == 0x7FF {
            if mant == 0 {
                return Self(sign | 0x7C00);
            }
            return Self(sign | 0x7C00 | 0x0200 | ((mant >> 42) as u16));
        }

        if exp == 0 {
            return Self(sign);
        }

        let unbiased = exp - 1023;
        if unbiased > 15 {
            return Self(sign | 0x7C00);
        }

        if unbiased >= -14 {
            let exp16 = (unbiased + 15) as u64;
            let q = mant >> 42;
            let rem = mant & ((1u64 << 42) - 1);
            let half = 1u64 << 41;
            let round_up = if rem > half || (rem == half && (q & 1) != 0) {
                1u64
            } else {
                0u64
            };
            let rounded = (exp16 << 10) + q + round_up;
            return Self(sign | (rounded as u16));
        }

        if unbiased < -25 {
            return Self(sign);
        }

        // Subnormal binary16: sig * 2^(unbiased - 52) / 2^-24 = sig / 2^(28 - unbiased).
        let sig = mant | (1u64 << 52);
        let shift = (28 - unbiased) as u32; // 43..=53
        let q = sig >> shift;
        let rem = sig & ((1u64 << shift) - 1);
        let half = 1u64 << (shift - 1);
        let round_up = if rem > half || (rem == half && (q & 1) != 0) {
            1u64
        } else {
            0u64
        };
        Self(sign | ((q + round_up) as u16))
    }

    /// Converts an `f64` directly to `f16` using IEEE-754 round-to-nearest-even semantics.
    #[inline]
    #[must_use]
    pub const fn from_f64(value: f64) -> Self {
        Self::from_f64_const(value)
    }

    /// Converts this `f16` to `f32`, quieting signaling NaNs while preserving remaining payload
    /// bits.
    #[inline]
    #[must_use]
    pub const fn to_f32(self) -> f32 {
        let sign = ((self.0 & 0x8000) as u32) << 16;
        let exp = ((self.0 >> 10) & 0x1F) as u32;
        let mant = (self.0 & 0x03FF) as u32;

        if exp == 0 {
            if mant == 0 {
                return f32::from_bits(sign);
            }
            // Subnormal: normalize mantissa (1..1024) into f32 normal.
            let shift = mant.leading_zeros() - 21; // 1..=10
            let f32_exp = 113 - shift;
            let f32_mant = ((mant << shift) & 0x03FF) << 13;
            return f32::from_bits(sign | (f32_exp << 23) | f32_mant);
        }

        if exp == 31 {
            if mant == 0 {
                return f32::from_bits(sign | 0x7F80_0000);
            }
            return f32::from_bits(sign | 0x7FC0_0000 | (mant << 13));
        }

        let f32_exp = exp + 112;
        f32::from_bits(sign | (f32_exp << 23) | (mant << 13))
    }

    /// Converts this `f16` to `f64`, quieting signaling NaNs while preserving remaining payload
    /// bits.
    #[inline]
    #[must_use]
    pub const fn to_f64(self) -> f64 {
        let exp = ((self.0 >> 10) & 0x1F) as u64;
        let mant = (self.0 & 0x03FF) as u64;
        if exp == 31 && mant != 0 {
            let sign = ((self.0 & 0x8000) as u64) << 48;
            return f64::from_bits(sign | 0x7FF8_0000_0000_0000 | (mant << 42));
        }
        self.to_f32() as f64
    }
}

impl From<f16> for f32 {
    #[inline]
    fn from(value: f16) -> Self {
        value.to_f32()
    }
}

impl From<f16> for f64 {
    #[inline]
    fn from(value: f16) -> Self {
        value.to_f64()
    }
}

/// If `abs_val` is an exact IEEE-754 binary16 rounding midpoint `odd_sig * 2^p`
/// (`1 <= odd_sig <= 4095`, `-25 <= p <= 4`), returns `(lower_mag_bits, odd_sig, p)`.
///
/// Every binary16 midpoint (including the underflow boundary `2^-25` and the overflow boundary
/// `65520.0`) is exact in `f64`. Because `f64::from_str` is monotonic, `from_f64(val)` can only
/// disagree with exact decimal-to-`f16` rounding when `val.abs()` lands directly on a midpoint.
const fn exact_f16_midpoint(abs_val: f64) -> Option<(u16, u64, i32)> {
    let bits = abs_val.to_bits();
    let exp = ((bits >> 52) & 0x7FF) as i32;
    if exp == 0 || exp == 0x7FF {
        return None;
    }
    let mant = bits & 0x000F_FFFF_FFFF_FFFFu64;
    let unbiased = exp - 1023;
    if unbiased >= -14 && unbiased <= 15 {
        if (mant & ((1u64 << 42) - 1)) == (1u64 << 41) {
            let exp16 = (unbiased + 15) as u16;
            let mant10 = (mant >> 42) as u16;
            let lower = (exp16 << 10) | mant10;
            let odd_sig = (1u64 << 11) | (mant >> 41);
            return Some((lower, odd_sig, unbiased - 11));
        }
        return None;
    }
    if unbiased >= -25 && unbiased < -14 {
        let sig = mant | (1u64 << 52);
        let shift = (28 - unbiased) as u32; // 43..=53
        if (sig & ((1u64 << shift) - 1)) == (1u64 << (shift - 1)) {
            let lower = (sig >> shift) as u16;
            let odd_sig = sig >> (shift - 1);
            return Some((lower, odd_sig, -25));
        }
    }
    None
}

/// Compares the exact magnitude of a valid decimal float string `s` against the exact binary16
/// midpoint `odd_sig * 2^p` (`1 <= odd_sig <= 4095`, `-25 <= p <= 4`).
fn cmp_decimal_abs_to_midpoint(s: &str, odd_sig: u64, p: i32) -> Ordering {
    // Express `odd_sig * 2^p` exactly as `m_int * 10^(-m_scale)`. Since `p >= -25`,
    // `odd_sig * 5^25 < 4095 * 2.98e17 < 1.3e21 < u128::MAX`.
    let (mut m_int, m_scale): (u128, i64) = if p >= 0 {
        (u128::from(odd_sig) << (p as u32), 0)
    } else {
        let k = (-p) as u32;
        (u128::from(odd_sig) * 5u128.pow(k), i64::from(k))
    };

    let mut rev = [0u8; 32];
    let mut total_digits = 0usize;
    while m_int > 0 {
        rev[total_digits] = (m_int % 10) as u8;
        m_int /= 10;
        total_digits += 1;
    }
    let m_exp = (total_digits as i64 - 1) - m_scale;

    let mut m_digits = [0u8; 32];
    for i in 0..total_digits {
        m_digits[i] = rev[total_digits - 1 - i];
    }
    let mut m_len = total_digits;
    while m_len > 0 && m_digits[m_len - 1] == 0 {
        m_len -= 1;
    }

    // Parse sign, mantissa, and exponent of `s` (already validated by `f64::from_str`).
    let unsigned = s.strip_prefix(['+', '-']).unwrap_or(s);
    let (mant_str, exp_val) = match unsigned.find(['e', 'E']) {
        Some(idx) => {
            let exp_bytes = &unsigned.as_bytes()[idx + 1..];
            let (neg_exp, digits) = match exp_bytes.first().copied() {
                Some(b'-') => (true, &exp_bytes[1..]),
                Some(b'+') => (false, &exp_bytes[1..]),
                _ => (false, exp_bytes),
            };
            let mut acc = 0i64;
            for &b in digits {
                acc = acc.saturating_mul(10).saturating_add(i64::from(b - b'0'));
            }
            let signed_exp = if neg_exp { -acc } else { acc };
            (&unsigned[..idx], signed_exp)
        }
        None => (unsigned, 0i64),
    };

    let bytes = mant_str.as_bytes();
    let mut seen_dot = false;
    let mut first_nz: Option<usize> = None;
    let mut d_exp = 0i64;

    for (i, &b) in bytes.iter().enumerate() {
        if b == b'.' {
            seen_dot = true;
            if first_nz.is_none() {
                d_exp = -1;
            }
            continue;
        }
        if first_nz.is_none() {
            if b == b'0' {
                if seen_dot {
                    d_exp = d_exp.saturating_sub(1);
                }
            } else {
                first_nz = Some(i);
            }
        } else if !seen_dot {
            d_exp = d_exp.saturating_add(1);
        }
    }

    let Some(start) = first_nz else {
        // Magnitude is exactly zero, which is strictly less than every positive midpoint.
        return Ordering::Less;
    };

    let total_d_exp = d_exp.saturating_add(exp_val);
    match total_d_exp.cmp(&m_exp) {
        Ordering::Equal => {}
        ord => return ord,
    }

    let mut mi = 0usize;
    for &b in &bytes[start..] {
        if b == b'.' {
            continue;
        }
        let d = b - b'0';
        let m = if mi < m_len { m_digits[mi] } else { 0 };
        match d.cmp(&m) {
            Ordering::Equal => {}
            ord => return ord,
        }
        mi += 1;
    }

    if mi < m_len {
        // Remaining digits in `m_digits[mi..m_len]` end in a non-zero digit because trailing zeros
        // were stripped above, so `|D| < M`.
        Ordering::Less
    } else {
        Ordering::Equal
    }
}

impl FromStr for f16 {
    type Err = ParseFloatError;

    #[inline]
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let val = s.parse::<f64>()?;
        if let Some((lower, odd_sig, p)) = exact_f16_midpoint(val.abs()) {
            let sign = if val.is_sign_negative() { 0x8000u16 } else { 0 };
            let mag = match cmp_decimal_abs_to_midpoint(s, odd_sig, p) {
                Ordering::Less => lower,
                Ordering::Greater => lower + 1,
                Ordering::Equal => {
                    if (lower & 1) != 0 {
                        lower + 1
                    } else {
                        lower
                    }
                }
            };
            return Ok(Self(sign | mag));
        }
        Ok(Self::from_f64(val))
    }
}
