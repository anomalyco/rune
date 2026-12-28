//! Skia-exact premultiplied blending and `Bgra8UnormSrgb` linear-light target helpers used when
//! [`crate::Scene::software_effects`] is enabled.

#![forbid(unsafe_code)]

use std::sync::OnceLock;

use rune_core::BlendMode;
use rune_core::color::{srgb_decode, srgb_encode};

use crate::blend::{fill_row, q, steps};

#[inline]
fn clamp01(v: f32) -> f32 {
    if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 }
}

/// Returns a lazily initialised 256-entry `sRGB u8 -> linear f32` decode table.
#[inline]
pub(crate) fn srgb_decode_table() -> &'static [f32; 256] {
    static LUT: OnceLock<[f32; 256]> = OnceLock::new();
    LUT.get_or_init(|| std::array::from_fn(|i| srgb_decode(i as f32 / 255.0)))
}

/// Decodes one `Bgra8UnormSrgb` pixel `[b, g, r, a]` into premultiplied linear `RGBA` in `0..=1`
/// (matching GPU `Bgra8UnormSrgb` hardware reads: RGB decoded from sRGB, alpha stays linear).
#[inline]
pub(crate) fn decode_bgra_linear(p: [u8; 4]) -> [f32; 4] {
    let lut = srgb_decode_table();
    [
        lut[p[2] as usize],
        lut[p[1] as usize],
        lut[p[0] as usize],
        p[3] as f32 * (1.0 / 255.0),
    ]
}

/// Encodes one premultiplied linear `RGBA` pixel into `Bgra8UnormSrgb` bytes `[b, g, r, a]`.
#[inline]
pub(crate) fn encode_bgra_linear(c: [f32; 4]) -> [u8; 4] {
    [
        q(srgb_encode(clamp01(c[2])) * 255.0),
        q(srgb_encode(clamp01(c[1])) * 255.0),
        q(srgb_encode(clamp01(c[0])) * 255.0),
        q(clamp01(c[3]) * 255.0),
    ]
}

/// Returns `true` when compositing a fully transparent source `[0, 0, 0, 0]` leaves every
/// destination pixel unchanged under Skia-exact premultiplied blend equations.
#[inline]
pub const fn skia_preserves_transparent_source(mode: BlendMode) -> bool {
    matches!(mode, BlendMode::Darken) || mode.preserves_transparent_source()
}

/// Evaluates `mode`'s Skia/W3C-exact premultiplied RGBA float equation (`src` over `dst`),
/// including the translucent-destination terms for `Multiply`, `Darken`, and `Lighten`.
#[inline]
pub fn skia_blend_premul_f32(mode: BlendMode, src: [f32; 4], dst: [f32; 4]) -> [f32; 4] {
    let [sr, sg, sb, sa] = src;
    let [dr, dg, db, da] = dst;
    let inv_sa = 1.0 - sa;
    let inv_da = 1.0 - da;
    match mode {
        BlendMode::Multiply => [
            sr * dr + sr * inv_da + dr * inv_sa,
            sg * dg + sg * inv_da + dg * inv_sa,
            sb * db + sb * inv_da + db * inv_sa,
            sa + da * inv_sa,
        ],
        BlendMode::Darken => [
            sr + dr - (sr * da).max(dr * sa),
            sg + dg - (sg * da).max(dg * sa),
            sb + db - (sb * da).max(db * sa),
            sa + da * inv_sa,
        ],
        BlendMode::Lighten => [
            sr + dr - (sr * da).min(dr * sa),
            sg + dg - (sg * da).min(dg * sa),
            sb + db - (sb * da).min(db * sa),
            sa + da * inv_sa,
        ],
        _ => mode.blend_premul_f32(src, dst),
    }
}

/// Blends premultiplied RGBA `src_rgba` (`0..=1`) over a `Bgra8Unorm` pixel using Skia-exact
/// equations for all 29 [`BlendMode`]s.
#[inline]
pub fn skia_blend_bgra_u8(mode: BlendMode, dst: &mut [u8; 4], src_rgba: [f32; 4]) {
    match mode {
        BlendMode::Multiply | BlendMode::Darken | BlendMode::Lighten => {
            let s = [
                steps(src_rgba[2]),
                steps(src_rgba[1]),
                steps(src_rgba[0]),
                steps(src_rgba[3]),
            ];
            let d = [dst[0] as f32, dst[1] as f32, dst[2] as f32, dst[3] as f32];
            let inv = 1.0 / 255.0;
            let sa_n = s[3] * inv;
            let da_n = d[3] * inv;
            let inv_sa = 1.0 - sa_n;
            let inv_da = 1.0 - da_n;
            match mode {
                BlendMode::Multiply => {
                    for ch in 0..3 {
                        dst[ch] = q(s[ch] * (d[ch] * inv) + s[ch] * inv_da + d[ch] * inv_sa);
                    }
                }
                BlendMode::Darken => {
                    for ch in 0..3 {
                        dst[ch] = q(s[ch] + d[ch] - (s[ch] * da_n).max(d[ch] * sa_n));
                    }
                }
                BlendMode::Lighten => {
                    for ch in 0..3 {
                        dst[ch] = q(s[ch] + d[ch] - (s[ch] * da_n).min(d[ch] * sa_n));
                    }
                }
                _ => {}
            }
            dst[3] = q(s[3] + d[3] * inv_sa);
        }
        _ => mode.blend_bgra_u8(dst, src_rgba),
    }
}

/// Blends premultiplied linear `RGBA` `c` over a `Bgra8UnormSrgb` pixel (source-over).
#[inline]
pub(crate) fn over_rgba_linear(p: &mut [u8], c: [f32; 4]) {
    let Some((px, _)) = p.split_first_chunk_mut::<4>() else { return };
    let s = c.map(clamp01);
    if s[3] >= 1.0 {
        *px = encode_bgra_linear(s);
        return;
    }
    if s == [0.0; 4] {
        return;
    }
    let d = decode_bgra_linear(*px);
    let keep = 1.0 - s[3];
    *px = encode_bgra_linear([
        s[0] + d[0] * keep,
        s[1] + d[1] * keep,
        s[2] + d[2] * keep,
        s[3] + d[3] * keep,
    ]);
}

/// Blends premultiplied linear `RGBA` `c` over a `Bgra8UnormSrgb` row (source-over).
#[cold]
#[inline(never)]
pub(crate) fn over_row_linear(row: &mut [u8], c: [f32; 4]) {
    let s = c.map(clamp01);
    if s[3] >= 1.0 {
        fill_row(row, encode_bgra_linear(s));
        return;
    }
    if s == [0.0; 4] {
        return;
    }
    let keep = 1.0 - s[3];
    for px in row.as_chunks_mut::<4>().0 {
        let d = decode_bgra_linear(*px);
        *px = encode_bgra_linear([
            s[0] + d[0] * keep,
            s[1] + d[1] * keep,
            s[2] + d[2] * keep,
            s[3] + d[3] * keep,
        ]);
    }
}

/// Blends premultiplied linear `RGBA` `c` over a `Bgra8UnormSrgb` pixel with Skia-exact `mode`.
#[inline]
pub(crate) fn blend_rgba_linear(p: &mut [u8], c: [f32; 4], mode: BlendMode) {
    if mode.is_normal() {
        over_rgba_linear(p, c);
        return;
    }
    let Some((px, _)) = p.split_first_chunk_mut::<4>() else { return };
    let s = c.map(clamp01);
    let d = decode_bgra_linear(*px);
    let out = skia_blend_premul_f32(mode, s, d);
    *px = encode_bgra_linear(out);
}

/// Blends premultiplied `RGBA` `c` over a `Bgra8Unorm` pixel using Skia-exact `mode`.
#[inline]
pub(crate) fn blend_rgba_skia(p: &mut [u8], c: [f32; 4], mode: BlendMode) {
    if let Some((px, _)) = p.split_first_chunk_mut::<4>() {
        skia_blend_bgra_u8(mode, px, c);
    }
}

/// Composites a layer row over a `Bgra8Unorm` (or `Bgra8UnormSrgb` when `linear`) row with
/// Skia-exact `mode`.
#[cold]
#[inline(never)]
pub(crate) fn composite_row_skia(
    row: &mut [u8],
    src: &[[f32; 4]],
    opacity: f32,
    mode: BlendMode,
    linear: bool,
) {
    let opacity = clamp01(opacity);
    let skip_zero = skia_preserves_transparent_source(mode);
    if opacity <= 0.0 && skip_zero {
        return;
    }
    for (p, s) in row.as_chunks_mut::<4>().0.iter_mut().zip(src) {
        if skip_zero && *s == [0.0; 4] {
            continue;
        }
        let c = if opacity <= 0.0 {
            [0.0; 4]
        } else if opacity == 1.0 {
            *s
        } else {
            s.map(|v| {
                let scaled = v * opacity;
                if scaled.is_nan() { 0.0 } else { scaled }
            })
        };
        if skip_zero && c == [0.0; 4] {
            continue;
        }
        if linear {
            blend_rgba_linear(p, c, mode);
        } else {
            skia_blend_bgra_u8(mode, p, c);
        }
    }
}

/// Linearly interpolates a `Bgra8UnormSrgb` pixel toward premultiplied linear `col` by `cov`.
#[inline]
pub(crate) fn lerp_rgba_linear(p: &mut [u8], col: [f32; 4], cov: f32) {
    let cov = clamp01(cov);
    if cov <= 0.0 {
        return;
    }
    let Some((px, _)) = p.split_first_chunk_mut::<4>() else { return };
    if cov >= 1.0 {
        *px = encode_bgra_linear(col);
        return;
    }
    let d = decode_bgra_linear(*px);
    let keep = 1.0 - cov;
    *px = encode_bgra_linear([
        col[0] * cov + d[0] * keep,
        col[1] * cov + d[1] * keep,
        col[2] * cov + d[2] * keep,
        col[3] * cov + d[3] * keep,
    ]);
}

/// Dual-source subpixel LCD blend into a `Bgra8UnormSrgb` pixel in linear light.
#[inline]
pub(crate) fn over_lcd_linear(p: &mut [u8], c: [f32; 4], k: [f32; 3]) {
    let Some((px, _)) = p.split_first_chunk_mut::<4>() else { return };
    let s = c.map(clamp01);
    let k = k.map(clamp01);
    let d = decode_bgra_linear(*px);
    *px = encode_bgra_linear([
        s[0] + d[0] * (1.0 - k[0]),
        s[1] + d[1] * (1.0 - k[1]),
        s[2] + d[2] * (1.0 - k[2]),
        s[3] + d[3] * (1.0 - s[3]),
    ]);
}

/// Adds premultiplied `c` into a `Bgra8Unorm` or `Bgra8UnormSrgb` row (`Blend::PlusLighter`).
#[cold]
#[inline(never)]
pub(crate) fn add_row(row: &mut [u8], c: [f32; 4], linear: bool) {
    if c == [0.0; 4] {
        return;
    }
    for px in row.as_chunks_mut::<4>().0 {
        if linear {
            blend_rgba_linear(px, c, BlendMode::PlusLighter);
        } else {
            BlendMode::PlusLighter.blend_bgra_u8(px, c);
        }
    }
}

/// Decodes one `Rgba8UnormSrgb` image-atlas texel directly to premultiplied linear `RGBA`
/// (matching `shader.wgsl` when `srgb_blend == false`).
#[inline]
pub(crate) fn decode_image_texel_linear(
    c: [u8; 4],
    premultiplied: bool,
    gamut: u8,
    decoded: &[f32; 256],
) -> [f32; 4] {
    let a = c[3] as f32 * (1.0 / 255.0);
    if a <= 0.0 {
        return [0.0; 4];
    }
    let raw = [decoded[c[0] as usize], decoded[c[1] as usize], decoded[c[2] as usize]];
    let pm = if premultiplied { raw } else { [raw[0] * a, raw[1] * a, raw[2] * a] };
    let [r, g, b] = match gamut {
        1 => rune_core::color::linear_p3_to_srgb(pm),
        2 => rune_core::color::linear_bt2020_to_srgb(pm),
        _ => pm,
    };
    [r, g, b, a]
}
