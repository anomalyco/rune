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

/// Bit 12 of `Kind::Layer` `params[0]`: composite with alpha-only dithering (`±3/255`, gated near zero).
pub const LAYER_DITHER_ALPHA_BIT: u32 = 1 << 12;

/// Bit 13 of `Kind::Layer` `params[0]`: composite with full RGB + alpha dithering (`±2/255` RGB, `±3/255` alpha).
pub const LAYER_DITHER_FULL_BIT: u32 = 1 << 13;

/// Mask covering both `Kind::Layer` `params[0]` composite-dither bits (`12..=13`).
pub const LAYER_DITHER_MASK: u32 = LAYER_DITHER_ALPHA_BIT | LAYER_DITHER_FULL_BIT;

/// Dithering mode requested when compositing an isolated layer onto an 8-bit render target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum LayerDither {
    /// No composite dithering (flat fills, text, images, or already-dithered 8-bit content).
    #[default]
    None = 0,
    /// Alpha-only TPDF dithering (`±3/255` with [`zero_gate`]) for soft shadows and soft insets.
    Alpha = 1,
    /// Full RGB (`±2/255`) and alpha (`±3/255` with [`zero_gate`]) TPDF dithering for gradients and blurs.
    Full = 2,
}

impl LayerDither {
    /// Combines two layer dither requirements, keeping the stronger mode (`Full > Alpha > None`).
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        if (self as u8) >= (other as u8) { self } else { other }
    }

    /// Encodes this mode into `Kind::Layer` `params[0]` bits `12..=13`.
    #[inline]
    pub const fn to_flag_bits(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Alpha => LAYER_DITHER_ALPHA_BIT,
            Self::Full => LAYER_DITHER_FULL_BIT,
        }
    }

    /// Decodes a mode from `Kind::Layer` `params[0]` flag bits (`Full` wins if both bits are set).
    #[inline]
    pub const fn from_flag_bits(flags: u32) -> Self {
        if (flags & LAYER_DITHER_FULL_BIT) != 0 {
            Self::Full
        } else if (flags & LAYER_DITHER_ALPHA_BIT) != 0 {
            Self::Alpha
        } else {
            Self::None
        }
    }

    /// Returns the dithering requirement introduced by a single non-scope [`crate::Instance`].
    #[inline]
    pub fn of_instance(i: &crate::Instance) -> Self {
        use crate::{Kind, shader_consts};
        match i.kind() {
            Some(Kind::Shadow) if i.params[2] > 0.5 && i.fill[3] > 0.0 => Self::Alpha,
            Some(Kind::Inset)
                if i.params[2] >= shader_consts::INSET_SHARP_SIGMA && i.fill[3] > 0.0 =>
            {
                Self::Alpha
            }
            Some(Kind::Gradient) => {
                let differs = if i.params[0] > 0.0 { i.border != i.uv } else { i.fill != i.uv };
                if differs { Self::Full } else { Self::None }
            }
            Some(Kind::Dashed)
                if (i.uv[3] <= 0.5 || i.uv[3].is_nan()) && i.fill != i.border =>
            {
                Self::Full
            }
            Some(Kind::Radial) if i.fill != i.border => Self::Full,
            _ => Self::None,
        }
    }
}

/// Dithers a premultiplied isolated-layer composite sample `col` at layer-local coordinates `local`.
///
/// Keeps `a <= 0.0`, non-finite alpha, and `a >= 1.0` alpha values exact (`LayerDither::Alpha`
/// leaves opaque pixels completely untouched; `LayerDither::Full` still dithers opaque RGB by
/// `±2/255` while preserving `alpha == col[3]`). Translucent alpha is dithered by
/// `±3/255 * zero_gate(a)`, preserving `rgb <= a`.
#[inline]
pub fn dither_layer(
    col: [f32; 4],
    mode: LayerDither,
    local: [f32; 2],
    srgb_blend: bool,
) -> [f32; 4] {
    let a0 = col[3];
    if mode == LayerDither::None || a0 <= 0.0 || !a0.is_finite() {
        return col;
    }
    if mode == LayerDither::Alpha {
        return if a0 >= 1.0 { col } else { dither_alpha(col, local) };
    }
    let n = grain(local);
    let alpha = if a0 >= 1.0 {
        a0
    } else {
        (a0 + n * SHADOW_ALPHA_DITHER * zero_gate(a0)).clamp(0.0, 1.0)
    };
    if alpha <= 0.0 {
        return [0.0; 4];
    }
    let dither_ch = |premul: f32| {
        if !premul.is_finite() {
            return 0.0;
        }
        let straight = (premul / a0).clamp(0.0, 1.0);
        let encoded = if srgb_blend { straight } else { srgb_encode(straight) };
        let nudged = (encoded + n * GRADIENT_RGB_DITHER).clamp(0.0, 1.0);
        let rgb = if srgb_blend { nudged } else { srgb_decode(nudged) };
        let out = rgb * alpha;
        if out.is_finite() { out.clamp(0.0, alpha) } else { 0.0 }
    };
    [dither_ch(col[0]), dither_ch(col[1]), dither_ch(col[2]), alpha]
}

impl crate::Instance {
    /// Decodes the composite [`LayerDither`] mode (`params[0]` bits `12..=13`) from a `Kind::Layer` record.
    #[inline]
    pub fn layer_dither(&self) -> LayerDither {
        let p = self.params[0];
        if matches!(self.kind(), Some(crate::Kind::Layer))
            && p.is_finite()
            && (0.0..=65535.0).contains(&p)
            && p.fract() == 0.0
        {
            LayerDither::from_flag_bits(p as u32)
        } else {
            LayerDither::None
        }
    }

    /// Sets the composite [`LayerDither`] mode (`params[0]` bits `12..=13`) on a `Kind::Layer`
    /// record, preserving all other layer flag bits.
    #[inline]
    pub fn with_layer_dither(mut self, mode: LayerDither) -> Self {
        if matches!(self.kind(), Some(crate::Kind::Layer)) {
            let p = self.params[0];
            let flags = if p.is_finite() && (0.0..=65535.0).contains(&p) && p.fract() == 0.0 {
                p as u32
            } else {
                0
            };
            self.params[0] = ((flags & !LAYER_DITHER_MASK) | mode.to_flag_bits()) as f32;
        }
        self
    }
}
