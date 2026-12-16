//! Exact IEEE 754 binary16 (`f16`) <-> binary32 (`f32`) bit-level conversions.
//!
//! Handles normals, subnormals, signed zeros (`+0.0` / `-0.0`), signed infinities (`+Inf` /
//! `-Inf`), round-to-nearest-even narrowing, and canonical quiet `NaN` output with zero external
//! dependencies and zero `unsafe` code.

/// IEEE 754 binary16 bit pattern for `+0.0`.
pub const F16_ZERO: u16 = 0x0000;
/// IEEE 754 binary16 bit pattern for `+1.0`.
pub const F16_ONE: u16 = 0x3C00;
/// Canonical quiet `NaN` bit pattern in IEEE 754 binary16.
pub const F16_NAN: u16 = 0x7E00;
/// Canonical quiet `NaN` bit pattern in IEEE 754 binary32 (matches `f32::NAN.to_bits()`).
const F32_CANONICAL_NAN: u32 = 0x7FC0_0000;

/// Widens an IEEE 754 binary16 bit pattern to an exact binary32 `f32`.
///
/// Preserves the sign of `±0.0`, `±Inf`, and all finite normal and subnormal values. Any `NaN`
/// (quiet or signaling, positive or negative, with any payload) maps to the canonical positive
/// quiet `NaN` (`0x7FC0_0000`).
#[inline]
pub const fn f16_to_f32(bits: u16) -> f32 {
    let sign = ((bits & 0x8000) as u32) << 16;
    let exp = ((bits >> 10) & 0x001F) as u32;
    let mant = (bits & 0x03FF) as u32;

    let f32_bits = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            // Subnormal binary16 value: (-1)^s * mant * 2^-24, with mant in 1..=1023.
            // `leading_zeros()` for 1..=1023 lies in 22..=31, so `shift` lies in 1..=10.
            let shift = mant.leading_zeros() - 21;
            let norm_exp = 113 - shift;
            let norm_mant = (mant << shift) & 0x03FF;
            sign | (norm_exp << 23) | (norm_mant << 13)
        }
    } else if exp == 31 {
        if mant == 0 {
            sign | 0x7F80_0000
        } else {
            F32_CANONICAL_NAN
        }
    } else {
        // Normal binary16 value: re-bias exponent from 15 to 127 (+112).
        sign | ((exp + 112) << 23) | (mant << 13)
    };

    f32::from_bits(f32_bits)
}

/// Narrows an IEEE 754 binary32 `f32` to a binary16 bit pattern using round-to-nearest-even.
///
/// Preserves `±0.0` and `±Inf`, overflows values `>= 65520.0` to `±Inf`, rounds values in the
/// subnormal range `[2^-25, 2^-14)` (including exact halfway ties to even), underflows smaller
/// magnitudes to `±0.0`, and maps any `NaN` to [`F16_NAN`] (`0x7E00`).
#[inline]
pub const fn f32_to_f16(value: f32) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;

    if exp == 255 {
        return if mant == 0 { sign | 0x7C00 } else { F16_NAN };
    }

    let unbiased = exp - 127;
    if unbiased > 15 {
        return sign | 0x7C00;
    }

    if unbiased >= -14 {
        // Normal binary16 (or rounds up from 0x7BFF into 0x7C00 = Inf at magnitude >= 65520.0).
        let h_exp = ((unbiased + 15) as u32) << 10;
        let h_mant = mant >> 13;
        let rem = mant & 0x1FFF;
        let round_up = rem > 0x1000 || (rem == 0x1000 && (h_mant & 1) != 0);
        return sign | ((h_exp + h_mant + (round_up as u32)) as u16);
    }

    if unbiased >= -25 {
        // Subnormal binary16 (or rounds up into min normal 0x0400, or down to ±0.0).
        // `exp` is in 102..=112, so the binary32 input is strictly normal with implicit leading 1.
        let full_mant = mant | 0x0080_0000;
        let shift = (-1 - unbiased) as u32; // in 14..=24
        let h_mant = full_mant >> shift;
        let half = 1u32 << (shift - 1);
        let rem = full_mant & ((1u32 << shift) - 1);
        let round_up = rem > half || (rem == half && (h_mant & 1) != 0);
        return sign | ((h_mant + (round_up as u32)) as u16);
    }

    sign
}
