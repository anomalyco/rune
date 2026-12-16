//! Element-local triangular-PDF (TPDF) dithering for 8-bit gradient and soft-shadow output.
//!
//! Pure `f32`/`u32` helpers with zero runtime, windowing, or GPU dependencies, designed to match
//! the WGSL implementation pixel-for-pixel in Part B of #7417. Coordinates are supplied in
//! element-local device pixels so integer-pixel translations keep grain locked to the element.

#![forbid(unsafe_code)]

use rune_core::color::{srgb_decode, srgb_encode};

/// Peak half-width of gradient RGB TPDF noise in normalized sRGB (`±2 / 255`).
pub const GRADIENT_RGB_DITHER: f32 = 2.0 / 255.0;

/// Peak half-width of translucent gradient alpha TPDF noise (`±3 / 255`).
pub const GRADIENT_ALPHA_DITHER: f32 = 3.0 / 255.0;

/// Peak half-width of soft-shadow alpha TPDF noise (`±3 / 255`).
pub const SHADOW_ALPHA_DITHER: f32 = 3.0 / 255.0;

/// Upper edge of the smoothstep gate suppressing dither noise in faint shadow tails (`4 / 255`).
pub const DITHER_ZERO_GATE: f32 = 4.0 / 255.0;

/// 2D PCG hash (Jarzynski & Olano, 2020) using explicit wrapping 32-bit unsigned arithmetic.
#[inline]
pub const fn pcg2d(mut v: [u32; 2]) -> [u32; 2] {
    v[0] = v[0].wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    v[1] = v[1].wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
    v[0] = v[0].wrapping_add(v[1].wrapping_mul(1_664_525));
    v[1] = v[1].wrapping_add(v[0].wrapping_mul(1_664_525));
    v[0] ^= v[0] >> 16;
    v[1] ^= v[1] >> 16;
    v[0] = v[0].wrapping_add(v[1].wrapping_mul(1_664_525));
    v[1] = v[1].wrapping_add(v[0].wrapping_mul(1_664_525));
    v[0] ^= v[0] >> 16;
    v[1] ^= v[1] >> 16;
    v
}

/// Deterministic triangular-PDF noise in `[-1.0, 1.0)` keyed by floored element-local coordinates.
///
/// Returns `0.0` for non-finite coordinates before converting to signed/unsigned 32-bit integers.
#[inline]
pub fn grain(local: [f32; 2]) -> f32 {
    if !local[0].is_finite() || !local[1].is_finite() {
        return 0.0;
    }
    let h = pcg2d([local[0].floor() as i32 as u32, local[1].floor() as i32 as u32]);
    let u0 = (h[0] >> 8) as f32 * (1.0 / 16_777_216.0);
    let u1 = (h[1] >> 8) as f32 * (1.0 / 16_777_216.0);
    u0 + u1 - 1.0
}

/// Smoothstep ramp from `0.0` to [`DITHER_ZERO_GATE`] for attenuating shadow-tail alpha dither.
///
/// Returns `0.0` for non-finite inputs (`NaN`, `±inf`).
#[inline]
pub fn zero_gate(a: f32) -> f32 {
    if !a.is_finite() {
        return 0.0;
    }
    let t = (a / DITHER_ZERO_GATE).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Dithers a premultiplied gradient sample `col` interpolated between premultiplied stops `a` and
/// `b` at element-local coordinates `local`.
///
/// Leaves fully transparent, non-finite-alpha, and equal-stop (`a == b`) samples untouched, and
/// sanitizes non-finite RGB channels to `0.0`. Keeps `alpha == 1.0` strictly when both stops are
/// opaque (`a[3] >= 1.0 && b[3] >= 1.0`). When `srgb_blend` is `true`, straight RGB is dithered
/// directly; otherwise it is round-tripped through [`srgb_encode`] and [`srgb_decode`] so noise
/// amplitude stays uniform in 8-bit sRGB steps.
#[inline]
pub fn dither_gradient(
    col: [f32; 4],
    a: [f32; 4],
    b: [f32; 4],
    local: [f32; 2],
    srgb_blend: bool,
) -> [f32; 4] {
    if col[3] <= 0.0 || !col[3].is_finite() || a == b {
        return col;
    }
    let n = grain(local);
    let alpha = if a[3] >= 1.0 && b[3] >= 1.0 {
        1.0
    } else {
        (col[3] + n * GRADIENT_ALPHA_DITHER).clamp(0.0, 1.0)
    };
    if alpha <= 0.0 {
        return [0.0; 4];
    }
    let dither_ch = |premul: f32| {
        if !premul.is_finite() {
            return 0.0;
        }
        let straight = (premul / col[3]).clamp(0.0, 1.0);
        let encoded = if srgb_blend { straight } else { srgb_encode(straight) };
        let nudged = (encoded + n * GRADIENT_RGB_DITHER).clamp(0.0, 1.0);
        let rgb = if srgb_blend { nudged } else { srgb_decode(nudged) };
        let out = rgb * alpha;
        if out.is_finite() { out.clamp(0.0, alpha) } else { 0.0 }
    };
    [dither_ch(col[0]), dither_ch(col[1]), dither_ch(col[2]), alpha]
}

/// Dithers the alpha channel of a premultiplied soft-shadow sample `col` at element-local
/// coordinates `local`, sanitizing non-finite RGB channels to `0.0`, scaling RGB proportionally,
/// and clamping to preserve `rgb <= a`.
#[inline]
pub fn dither_alpha(col: [f32; 4], local: [f32; 2]) -> [f32; 4] {
    let a0 = col[3];
    if a0 <= 0.0 || !a0.is_finite() {
        return col;
    }
    let a = (a0 + grain(local) * SHADOW_ALPHA_DITHER * zero_gate(a0)).clamp(0.0, 1.0);
    if a <= 0.0 {
        return [0.0; 4];
    }
    let scale = a / a0;
    let scale_ch = |premul: f32| {
        if premul.is_finite() { (premul * scale).clamp(0.0, a) } else { 0.0 }
    };
    [scale_ch(col[0]), scale_ch(col[1]), scale_ch(col[2]), a]
}

/// Returns `true` when premultiplied `c` is all-finite and guaranteed to round to zero on an 8-bit
/// target even after adding the maximum positive [`dither_alpha`] perturbation.
#[inline]
pub fn can_skip_dithered_alpha_8bit(c: [f32; 4]) -> bool {
    if !c.iter().all(|v| v.is_finite()) {
        return false;
    }
    let m = c[0].max(c[1]).max(c[2]).max(c[3]);
    (m + SHADOW_ALPHA_DITHER * zero_gate(c[3])) * 255.0 <= 0.5
}
