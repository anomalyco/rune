//! Fade-word, signed clip-radius, and 64-bit payload packing codecs for
//! [`Instance`](super::Instance).

#![forbid(unsafe_code)]

use crate::f16::{f16_bits_to_f32, f32_to_f16_bits};
use crate::shader_consts;

/// Bias added to a fade width in `Inh::fade` / `pack_fade` to tag an edge as using the frame's
/// piecewise-linear explicit stops (`ScrollFade::stops`) rather than smoothstep or pure linear.
/// Strictly above `f16::MAX` (`65504.0`) so any normal smoothstep width passes through untouched.
pub const STOP_FADE_BIAS: f32 = 131_072.0;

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
