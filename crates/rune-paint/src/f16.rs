//! Exact IEEE-754 binary16 (`f16`) ↔ binary32 (`f32`) bit conversion.
//!
//! Pure-integer `const fn` implementation with round-to-nearest-even semantics, zero external
//! dependencies, and identical behavior on every target (avoiding `half`'s `F16C` CPUID dispatch
//! trap on Android `x86_64` emulators and eliminating `half` + `zerocopy-derive` from `rune-paint`).

#![forbid(unsafe_code)]

/// Converts an `f32` to IEEE-754 binary16 bits using round-to-nearest, ties-to-even.
///
/// Preserves signed zeros (`±0.0`), converts subnormals with proper rounding (including carry from
/// `0x03ff` to minimum normal `0x0400`), saturates overflow to `±Inf`, and preserves NaN sign and
/// payload bits while forcing the quiet bit (`0x0200`) so signaling NaNs never collapse to `±Inf`.
#[inline]
pub const fn f32_to_f16_bits(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xff) as i32;
    let mant = bits & 0x007f_ffff;
    if exp == 0xff {
        return if mant == 0 {
            sign | 0x7c00
        } else {
            // Set quiet bit (0x0200) so signaling NaNs with payload only in dropped low bits stay NaN.
            sign | 0x7e00 | ((mant >> 13) as u16)
        };
    }
    let h_exp = exp - 112; // rebias from binary32 (127) to binary16 (15)
    if h_exp >= 31 {
        return sign | 0x7c00;
    }
    if h_exp <= 0 {
        if h_exp < -10 {
            return sign;
        }
        let sig = mant | 0x0080_0000;
        let shift = (14 - h_exp) as u32; // 14..=24
        let q = sig >> shift;
        let rem = sig & ((1u32 << shift) - 1);
        let half = 1u32 << (shift - 1);
        let round_up = if rem > half || (rem == half && (q & 1) != 0) {
            1
        } else {
            0
        };
        let rounded = q + round_up;
        // Carry out of 0x03ff lands directly on 0x0400 (minimum normal).
        return sign | (rounded as u16);
    }
    let q = mant >> 13;
    let rem = mant & 0x1fff;
    let round_up = if rem > 0x1000 || (rem == 0x1000 && (q & 1) != 0) {
        1
    } else {
        0
    };
    let mut rounded_mant = q + round_up;
    let mut out_exp = h_exp as u32;
    if rounded_mant == 0x0400 {
        rounded_mant = 0;
        out_exp += 1;
        if out_exp >= 31 {
            return sign | 0x7c00;
        }
    }
    sign | ((out_exp << 10) as u16) | (rounded_mant as u16)
}

/// Decodes IEEE-754 binary16 bits to `f32`.
///
/// Exact for every finite value (zeros, subnormals, normals) and `±Inf`; quietens NaNs while
/// preserving sign and payload bits.
#[inline]
pub const fn f16_bits_to_f32(h: u16) -> f32 {
    let bits = h as u32;
    let sign = (bits & 0x8000) << 16;
    let exp = (bits >> 10) & 0x1f;
    let mant = bits & 0x03ff;
    let out = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let shift = mant.leading_zeros() - 21; // 1..=10
            sign | ((113 - shift) << 23) | (((mant << shift) & 0x03ff) << 13)
        }
    } else if exp == 31 {
        if mant == 0 {
            sign | 0x7f80_0000
        } else {
            sign | 0x7fc0_0000 | (mant << 13)
        }
    } else {
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    f32::from_bits(out)
}
