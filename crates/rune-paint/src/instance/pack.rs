//! Scalar IEEE-754 binary16, fade-word, signed clip-radius, and 64-bit payload packing codecs for
//! [`Instance`](super::Instance).

use crate::shader_consts;

/// Bias added to a fade width in `Inh::fade` / `pack_fade` to tag an edge as using the frame's
/// piecewise-linear explicit stops (`ScrollFade::stops`) rather than smoothstep or pure linear.
/// Strictly above `f16::MAX` (`65504.0`) so any normal smoothstep width passes through untouched.
pub const STOP_FADE_BIAS: f32 = 131_072.0;

/// Pure-integer IEEE-754 binary32 → binary16 conversion (round to nearest, ties to even).
/// Always compiled so cross-platform unit tests verify it bit-for-bit against `half::f16`;
/// dispatched at runtime on Android `x86_64`, where QEMU (`-cpu qemu64`) falsely advertises
/// `F16C` via CPUID and traps with `SIGILL` inside `half`'s `vcvtps2ph` path (Ref #4059).
#[cfg_attr(not(any(all(target_os = "android", target_arch = "x86_64"), test)), allow(dead_code))]
#[inline]
pub(super) fn f32_to_f16_bits_scalar(value: f32) -> u16 {
    let bits = value.to_bits();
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
        let rounded = q + u32::from(rem > half || (rem == half && (q & 1) != 0));
        // Carry out of 0x03ff lands directly on 0x0400 (minimum normal).
        return sign | (rounded as u16);
    }
    let q = mant >> 13;
    let rem = mant & 0x1fff;
    let mut rounded_mant = q + u32::from(rem > 0x1000 || (rem == 0x1000 && (q & 1) != 0));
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

/// Pure-integer IEEE-754 binary16 → binary32 conversion avoiding `F16C` (`vcvtph2ps`) on
/// Android `x86_64` emulators (Ref #4059).
#[cfg_attr(not(any(all(target_os = "android", target_arch = "x86_64"), test)), allow(dead_code))]
#[inline]
pub(super) fn f16_bits_to_f32_scalar(bits: u16) -> f32 {
    let h = u32::from(bits);
    let sign = (h & 0x8000) << 16;
    let exp = (h >> 10) & 0x1f;
    let mant = h & 0x03ff;
    let out = if exp == 0 {
        if mant == 0 {
            sign
        } else {
            let shift = mant.leading_zeros() - 21; // 1..=10
            sign | ((113 - shift) << 23) | (((mant << shift) & 0x03ff) << 13)
        }
    } else if exp == 31 {
        if mant == 0 { sign | 0x7f80_0000 } else { sign | 0x7fc0_0000 | (mant << 13) }
    } else {
        sign | ((exp + 112) << 23) | (mant << 13)
    };
    f32::from_bits(out)
}

#[inline]
fn f32_to_f16_bits(value: f32) -> u16 {
    #[cfg(all(target_os = "android", target_arch = "x86_64"))]
    { f32_to_f16_bits_scalar(value) }
    #[cfg(not(all(target_os = "android", target_arch = "x86_64")))]
    { half::f16::from_f32(value).to_bits() }
}

/// Decodes IEEE-754 binary16 bits to `f32`, bypassing `half`'s runtime `F16C` dispatch on
/// Android `x86_64` where emulators falsely advertise `F16C` and trap with `SIGILL`.
#[inline]
pub fn f16_bits_to_f32(bits: u16) -> f32 {
    #[cfg(all(target_os = "android", target_arch = "x86_64"))]
    { f16_bits_to_f32_scalar(bits) }
    #[cfg(not(all(target_os = "android", target_arch = "x86_64")))]
    { half::f16::from_bits(bits).to_f32() }
}

#[inline]
pub fn pack_fade(width: [f32; 4], origin: [f32; 4], clip: [f32; 4]) -> [u32; 4] {
    // A negative width is a linear ramp (`El::clip_fade_linear`); `width > STOP_FADE_BIAS` tags
    // an edge using explicit piecewise-linear stops (`ScrollFade::stops`, bit 7 of its offset byte).
    let pack_edge = |w_in: f32, distance: f32| -> (u32, u8) {
        let is_stops = w_in > STOP_FADE_BIAS;
        let raw_w = if is_stops { w_in - STOP_FADE_BIAS } else { w_in };
        let half = u32::from(f32_to_f16_bits(raw_w.clamp(-65504.0, 65504.0)));
        let w = raw_w.abs();
        let offset = if w > 0.0 { (distance / w).clamp(0.0, 1.0) } else { 0.0 };
        let byte = (((offset * 127.0 + 0.5) as u32).min(127) as u8) | if is_stops { 0x80 } else { 0 };
        (half, byte)
    };
    let [w0, w1, w2, w3] = width;
    let [o0, o1, o2, o3] = origin;
    let [c0, c1, c2, c3] = clip;
    let (h0, b0) = pack_edge(w0, c0 - o0);
    let (h1, b1) = pack_edge(w1, c1 - o1);
    let (h2, b2) = pack_edge(w2, o2 - c2);
    let (h3, b3) = pack_edge(w3, o3 - c3);
    [h0 | (h1 << 16), h2 | (h3 << 16), u32::from_le_bytes([b0, b1, b2, b3]), 0]
}

/// Decode widths and normalized origin offsets for tools inspecting the instance stream. A
/// negative width is a linear ramp.
pub fn unpack_fade(fade: [u32; 4]) -> ([f32; 4], [f32; 4]) {
    (
        std::array::from_fn(|e| f16_bits_to_f32((fade[e / 2] >> ((e % 2) * 16)) as u16)),
        std::array::from_fn(|e| ((fade[2] >> (e * 8)) & 0x7f) as f32 / 127.0),
    )
}

/// Pack per-corner signed clip radii `[tl, tr, br, bl]` (negative = continuous corners)
/// into `Instance::fade[3]`, clamping each corner to half the shorter `clip` side.
/// Uniform corners stay an exact IEEE-754 `f32`; mixed corners use the `0x6000_0000`
/// high-exponent tag (`|r| >= 2^65` in IEEE-754) with 4 × 7-bit magnitudes.
/// Mixed radii round to 0.5 px through 63.5 px, otherwise 2 px, saturating at 254 px.
/// All nonzero radii must have the same sign (one curve style per clip). Uniform radii
/// saturate just below the tag's exponent range, far beyond device-pixel coordinates.
/// `NaN` corner radii and clips with non-positive or `NaN` extents clamp to `0.0`.
#[inline]
pub fn pack_clip_radii(clip: [f32; 4], radii: [f32; 4]) -> u32 {
    const UNIFORM_MAX: f32 = f32::from_bits(shader_consts::CLIP_RADII_MIXED_TAG - 1);
    const LANE_MAX: f32 = shader_consts::CLIP_RADII_LANE_MASK as f32;
    const FINE_MAX: f32 = LANE_MAX * shader_consts::CLIP_RADII_FINE_STEP;
    const INV_COARSE: f32 = 1.0 / shader_consts::CLIP_RADII_COARSE_STEP;
    const INV_FINE: f32 = 1.0 / shader_consts::CLIP_RADII_FINE_STEP;
    let w = (clip[2] - clip[0]).max(0.0);
    let h = (clip[3] - clip[1]).max(0.0);
    let half = (w.min(h) * 0.5).min(UNIFORM_MAX);
    let clamped = radii.map(|radius| {
        // Guard NaN before `.min(half)`: IEEE 754 `f32::min` returns the non-NaN operand (`half`).
        let r = if radius.is_nan() { 0.0 } else { radius.abs().min(half) };
        if r == 0.0 { 0.0 } else if radius < 0.0 { -r } else { r }
    });
    if clamped[0] == clamped[1] && clamped[1] == clamped[2] && clamped[2] == clamped[3] {
        return if clamped[0] == 0.0 { 0 } else { clamped[0].to_bits() };
    }
    let continuous = clamped.iter().any(|&r| r < 0.0);
    let max_r = clamped.iter().fold(0.0f32, |m, r| m.max(r.abs()));
    let coarse = max_r > FINE_MAX;
    let inv_step = if coarse { INV_COARSE } else { INV_FINE };
    let mut bits = shader_consts::CLIP_RADII_MIXED_TAG
        | if continuous { shader_consts::CLIP_RADII_CONTINUOUS_BIT } else { 0 }
        | if coarse { shader_consts::CLIP_RADII_COARSE_BIT } else { 0 };
    for (idx, r) in clamped.into_iter().enumerate() {
        let q = (r.abs() * inv_step).round().clamp(0.0, LANE_MAX) as u32;
        bits |= q << (idx as u32 * shader_consts::CLIP_RADII_LANE_BITS);
    }
    bits
}

/// Decode `Instance::fade[3]` into four signed corner radii `[tl, tr, br, bl]`.
#[inline]
pub fn unpack_clip_radii(w: u32) -> [f32; 4] {
    if w == 0 {
        return [0.0; 4];
    }
    if (w & shader_consts::CLIP_RADII_MIXED_TAG) != shader_consts::CLIP_RADII_MIXED_TAG {
        return [f32::from_bits(w); 4];
    }
    let step = if (w & shader_consts::CLIP_RADII_COARSE_BIT) != 0 {
        shader_consts::CLIP_RADII_COARSE_STEP
    } else {
        shader_consts::CLIP_RADII_FINE_STEP
    };
    let sign = if (w & shader_consts::CLIP_RADII_CONTINUOUS_BIT) != 0 { -1.0 } else { 1.0 };
    std::array::from_fn(|idx| {
        let q = (w >> (idx as u32 * shader_consts::CLIP_RADII_LANE_BITS)) & shader_consts::CLIP_RADII_LANE_MASK;
        if q == 0 { 0.0 } else { q as f32 * step * sign }
    })
}

/// Pack a 64-bit integer into four exact non-negative 16-bit integer floats (`0.0..=65535.0`).
pub fn pack_u64_f32(v: u64) -> [f32; 4] { std::array::from_fn(|i| ((v >> (i * 16)) & 0xFFFF) as f32) }

/// Unpack a 64-bit integer from [`pack_u64_f32`].
#[inline]
pub fn unpack_u64_f32(a: [f32; 4]) -> u64 {
    (a[0] as u64 & 0xFFFF)
        | ((a[1] as u64 & 0xFFFF) << 16)
        | ((a[2] as u64 & 0xFFFF) << 32)
        | ((a[3] as u64 & 0xFFFF) << 48)
}

#[cfg(test)]
mod fade_tests {
    use super::*;

    fn pack_fade_ref(width: [f32; 4], origin: [f32; 4], clip: [f32; 4]) -> [u32; 4] {
        let mut halves = [0u32; 4];
        let mut offsets = 0u32;
        for edge in 0..4 {
            let is_stops = width[edge] > STOP_FADE_BIAS;
            let raw_w = if is_stops { width[edge] - STOP_FADE_BIAS } else { width[edge] };
            halves[edge] = u32::from(f32_to_f16_bits(raw_w.clamp(-65504.0, 65504.0)));
            let distance =
                if edge < 2 { clip[edge] - origin[edge] } else { origin[edge] - clip[edge] };
            let w = raw_w.abs();
            let offset = if w > 0.0 { (distance / w).clamp(0.0, 1.0) } else { 0.0 };
            let byte = ((offset * 127.0 + 0.5) as u32).min(127) | if is_stops { 0x80 } else { 0 };
            offsets |= byte << (edge * 8);
        }
        [halves[0] | (halves[1] << 16), halves[2] | (halves[3] << 16), offsets, 0]
    }

    #[test]
    fn pack_fade_matches_indexed_reference_bit_for_bit() {
        let cases = [
            ([0.0, 16.0, -24.0, STOP_FADE_BIAS + 32.0], [10.0, 20.0, 300.0, 400.0], [14.0, 30.0, 288.0, 360.0]),
            ([STOP_FADE_BIAS + 8.0, -100_000.0, 100_000.0, 0.5], [0.0, 50.0, 100.0, 200.0], [20.0, 10.0, 120.0, 199.75]),
        ];
        for (w, o, c) in cases {
            assert_eq!(pack_fade(w, o, c), pack_fade_ref(w, o, c));
        }
    }
}
