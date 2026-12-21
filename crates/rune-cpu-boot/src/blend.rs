//! The GPU's premultiplied source-over on a `Bgra8Unorm` target, byte for byte: the fragment's
//! colour converted to the target's 8-bit steps first (round to nearest, ties to even), then
//! `src + dst × (1 − src.a)`, rounded the same way. Row spans dispatch to 4-/8-pixel SSE2/AVX2,
//! NEON, and `wasm32` `simd128` kernels in `blend/lanes.rs` while retaining exact scalar tails
//! and a scalar oracle.

#![allow(unsafe_code)]

mod lanes;
#[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
mod neon;
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
mod wasm;
#[cfg(target_arch = "x86_64")]
mod x86;
#[cfg(test)]
mod lanes_tests;

use super::raster::{LCD_MEAN_ENTRIES, unit_opacity};

/// Adding 1.5 × 2²³ to a float in [0, 255] rounds it to an integer, ties to even, in the default
/// rounding mode, and leaves that integer in the low mantissa bits.
const MAGIC: f32 = 12_582_912.0;

/// A float in 0..=255 to the byte the GPU stores.
#[inline]
pub(super) fn q(v: f32) -> u8 {
    if v.is_nan() { return 0; }
    (v.clamp(0.0, 255.0) + MAGIC).to_bits() as u8
}

/// `v` (0..=1) in the target's 8-bit steps, as a float in 0..=255.
#[inline]
pub(super) fn steps(v: f32) -> f32 {
    if v.is_nan() { return 0.0; }
    ((v * 255.0).clamp(0.0, 255.0) + MAGIC) - MAGIC
}

/// Premultiplied RGBA `c` (0..=1) as the blender takes it for a B, G, R, A pixel: in 8-bit steps,
/// with the destination's weight `1 − a`.
#[derive(Clone, Copy)]
pub(super) struct Src {
    bgra: [f32; 4],
    keep: f32,
}

impl Src {
    #[inline]
    pub(super) fn new(c: [f32; 4]) -> Src {
        let bgra = [steps(c[2]), steps(c[1]), steps(c[0]), steps(c[3])];
        Src { bgra, keep: 1.0 - bgra[3] / 255.0 }
    }

    /// The pixel it writes over anything when it's opaque.
    #[inline]
    pub(super) fn opaque(&self) -> Option<[u8; 4]> {
        (self.keep == 0.0).then(|| self.bgra_u8())
    }

    /// Exact 8-bit B, G, R, A steps (each `bgra[ch]` is already an integer in `0..=255`).
    #[inline]
    pub(super) fn bgra_u8(&self) -> [u8; 4] {
        [self.bgra[0] as u8, self.bgra[1] as u8, self.bgra[2] as u8, self.bgra[3] as u8]
    }
}

/// Blends premultiplied RGBA `c` (0..=1) over B, G, R, A pixel `p` in one go.
#[inline]
pub(super) fn over_rgba(p: &mut [u8], c: [f32; 4]) {
    #[cfg(target_arch = "x86_64")]
    // SAFETY: SSE2 is part of x86-64; `p` holds at least four bytes (checked).
    unsafe {
        use std::arch::x86_64::*;
        assert!(p.len() >= 4);
        let zero = _mm_setzero_si128();
        let (lo, hi, magic) = (_mm_setzero_ps(), _mm_set1_ps(255.0), _mm_set1_ps(MAGIC));
        // R, G, B, A to B, G, R, A, then `steps`: × 255, clamped, rounded.
        let c = _mm_loadu_ps(c.as_ptr());
        let c = _mm_shuffle_ps::<0b11_00_01_10>(c, c);
        let s = _mm_sub_ps(_mm_add_ps(_mm_min_ps(_mm_max_ps(_mm_mul_ps(c, hi), lo), hi), magic), magic);
        let a = _mm_shuffle_ps::<0b11_11_11_11>(s, s);
        let keep = _mm_sub_ps(_mm_set1_ps(1.0), _mm_mul_ps(a, _mm_set1_ps(1.0 / 255.0)));
        let px = _mm_cvtsi32_si128(i32::from_ne_bytes([p[0], p[1], p[2], p[3]]));
        let d = _mm_cvtepi32_ps(_mm_unpacklo_epi16(_mm_unpacklo_epi8(px, zero), zero));
        let r = _mm_add_ps(_mm_min_ps(_mm_max_ps(_mm_add_ps(s, _mm_mul_ps(d, keep)), lo), hi), magic);
        let bytes = _mm_and_si128(_mm_castps_si128(r), _mm_set1_epi32(0xff));
        let packed = _mm_packus_epi16(_mm_packs_epi32(bytes, zero), zero);
        p[..4].copy_from_slice(&_mm_cvtsi128_si32(packed).to_ne_bytes());
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    wasm::over_rgba_px(p, c);
    #[cfg(not(any(
        target_arch = "x86_64",
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    lanes::scalar::over_rgba_px(p, c);
}

/// The B, G, R, A bytes an opaque premultiplied RGBA `c` (`c[3] == 1`) writes over any pixel.
#[inline]
pub(super) fn opaque(c: [f32; 4]) -> [u8; 4] {
    [q(c[2] * 255.0), q(c[1] * 255.0), q(c[0] * 255.0), q(c[3] * 255.0)]
}

/// A layer's row composited whole (inside its clip, no hole) over B, G, R, A pixels: each texel
/// by `opacity`, then `over_rgba`. An opaque texel at opacity 1 comes out as `opaque`, a clear
/// one leaves the pixel, so neither needs its own case.
#[inline]
pub(super) fn composite_row(row: &mut [u8], src: &[[f32; 4]]) {
    composite_row_by(row, src, 1.0)
}

/// `composite_row` for a layer of any opacity.
#[inline]
pub(super) fn composite_row_by(row: &mut [u8], src: &[[f32; 4]], opacity: f32) {
    lanes::composite_row_by(row, src, opacity);
}

/// Blends `s` over every pixel of `row`.
#[inline]
pub(super) fn over_row(row: &mut [u8], s: &Src) {
    if let Some(px) = s.opaque() { return fill_row(row, px); }
    if s.bgra == [0.0; 4] { return; }
    lanes::over_row(row, s);
}

/// The dual-source blend of subpixel text: each colour channel kept by its own `1 − k`, where
/// `k` (0..=1, red to blue) is the second output, in 8-bit steps like the first.
#[inline]
pub(super) fn over_lcd(p: &mut [u8], c: [f32; 4], k: [f32; 3]) {
    lanes::scalar::over_lcd_px(p, c, k);
}

/// Blends an unclipped grayscale glyph mask span over B, G, R, A pixels `dst`, returning the
/// count of non-zero mask pixels touched.
#[inline]
pub(super) fn over_mask_row(dst: &mut [u8], mask: &[u8], fill: [f32; 4], lut: &[f32; 256]) -> u64 {
    lanes::over_mask_row(dst, mask, fill, lut)
}

/// Blends an unclipped grayscale glyph mask span over an `f16`-quantized RGBA layer row `dst`,
/// matching `Painter::put` at `depth > 0` bit-for-bit, returning the count of non-zero mask
/// pixels touched.
#[inline]
pub(super) fn over_mask_layer_row(
    dst: &mut [[f32; 4]],
    mask: &[u8],
    fill: [f32; 4],
    lut: &[f32; 256],
    additive: bool,
) -> u64 {
    lanes::over_mask_layer_row(dst, mask, fill, lut, additive)
}

/// Blends an unclipped LCD subpixel glyph mask span (`3` bytes per pixel) over B, G, R, A pixels
/// `dst`, returning the count of non-zero triplets touched.
#[inline]
pub(super) fn over_lcd_row(
    dst: &mut [u8],
    mask_rgb: &[u8],
    fill: [f32; 4],
    channel: &[f32; 256],
    lcd_mean: &[f32; LCD_MEAN_ENTRIES],
) -> u64 {
    lanes::over_lcd_row(dst, mask_rgb, fill, channel, lcd_mean)
}

/// Interpolates B, G, R, A pixel `p` toward premultiplied RGBA `col` by coverage `cov`
/// (`col * cov + dst * (1 - cov)`) in 8-bit steps, clamping `cov` to `0.0..=1.0` (`NaN` and
/// `<= 0.0` leave `p` unchanged). Matches `over_rgba` byte-for-byte when `col[3] == 1.0`,
/// without leaking sharp destination pixels when `col[3] < 1.0`.
#[inline]
pub(super) fn lerp_rgba(p: &mut [u8], col: [f32; 4], cov: f32) {
    let cov = unit_opacity(cov);
    if cov <= 0.0 { return; }
    let s = [steps(col[2] * cov), steps(col[1] * cov), steps(col[0] * cov), steps(col[3] * cov)];
    let keep = 1.0 - steps(cov) / 255.0;
    for ch in 0..4 { p[ch] = q(s[ch] + p[ch] as f32 * keep); }
}

/// Writes premultiplied RGBA pixels produced by `sample(idx)` directly into B, G, R, A row `dst`
/// via [`opaque`] with zero destination reads.
///
/// Matches [`lerp_rgba`] byte-for-byte for every `col[3]` in `0.0..=1.0` whenever
/// `steps(cov) == 255.0` (callers clamp `cov` to `0.0..=1.0` first and pass
/// `col.map(|v| v * cov)` when `cov != 1.0`).
#[inline]
pub(super) fn write_opaque_row(dst: &mut [u8], sample: impl FnMut(usize) -> [f32; 4]) {
    lanes::write_opaque_row(dst, sample);
}

/// Writes premultiplied RGBA pixels from `src` directly into B, G, R, A row `dst` via 4-pixel SIMD
/// batches with exact scalar tails.
#[inline]
pub(super) fn write_opaque_slice(dst: &mut [u8], src: &[[f32; 4]]) {
    lanes::write_opaque_slice(dst, src);
}

/// Interpolates each B, G, R, A pixel in `dst` toward `sample(idx)` by constant coverage `cov`
/// (`0.0 < steps(cov) < 255.0`), reusing the row-hoisted `keep = 1.0 - steps(cov) / 255.0`.
/// Matches [`lerp_rgba`] byte-for-byte.
#[inline]
pub(super) fn lerp_row_const_cov(
    dst: &mut [u8],
    cov: f32,
    keep: f32,
    sample: impl FnMut(usize) -> [f32; 4],
) {
    lanes::lerp_row_const_cov(dst, cov, keep, sample);
}

/// Interpolates each B, G, R, A pixel in `dst` toward `src` by constant coverage `cov` using the
/// row-hoisted `keep = 1.0 - steps(cov) / 255.0`, via 4-pixel SIMD batches with exact tails.
#[inline]
pub(super) fn lerp_slice_const_cov(dst: &mut [u8], src: &[[f32; 4]], cov: f32, keep: f32) {
    lanes::lerp_slice_const_cov(dst, src, cov, keep);
}

/// Blends one premultiplied sRGB `Bgra8` pixel `s` over destination `Bgra8` pixel `p`,
/// matching `over_rgba` byte for byte when `s` is already in 8-bit steps.
#[inline]
pub(super) fn over_bgra8_px(p: &mut [u8], s: [u8; 4]) {
    lanes::scalar::over_bgra8_px(p, s);
}

/// Blends a tightly packed row of premultiplied sRGB `Bgra8` texels over destination row `dst`
/// at full opacity, skipping clear pixels and copying opaque pixels directly.
#[inline]
pub(super) fn over_bgra8_row(dst: &mut [u8], src: &[u8]) {
    lanes::over_bgra8_row(dst, src);
}

/// Blends a tightly packed row of premultiplied sRGB `Bgra8` texels scaled by `opacity` over
/// destination row `dst`.
#[inline]
pub(super) fn over_bgra8_row_by(dst: &mut [u8], src: &[u8], opacity: f32) {
    lanes::over_bgra8_row_by(dst, src, opacity);
}

/// Writes pixel `px` over every pixel of `row`, as words when the row is word aligned.
#[inline]
pub(super) fn fill_row(row: &mut [u8], px: [u8; 4]) {
    match bytemuck::try_cast_slice_mut::<u8, u32>(row) {
        Ok(words) => words.fill(u32::from_ne_bytes(px)),
        Err(_) => for p in row.as_chunks_mut::<4>().0 { p.copy_from_slice(&px) },
    }
}

/// Blends premultiplied RGBA `c` (0..=1) over B, G, R, A pixel `p` using hardware-matching
/// [`BlendMode`](rune_core::BlendMode) math (`Normal` delegates to `over_rgba`).
#[inline]
pub(super) fn blend_rgba(p: &mut [u8], c: [f32; 4], mode: rune_core::BlendMode) {
    if mode.is_normal() {
        over_rgba(p, c);
        return;
    }
    blend_rgba_other(p, c, mode);
}

#[cold]
#[inline(never)]
fn blend_rgba_other(p: &mut [u8], c: [f32; 4], mode: rune_core::BlendMode) {
    if let Some((px, _)) = p.split_first_chunk_mut::<4>() {
        mode.blend_bgra_u8(px, c);
    }
}

/// Composites a layer row over B, G, R, A pixels with `opacity` and `mode`.
/// `BlendMode::Normal` stays on the fast SIMD `composite_row`/`composite_row_by` path.
#[inline]
pub(super) fn composite_row_mode(
    row: &mut [u8],
    src: &[[f32; 4]],
    opacity: f32,
    mode: rune_core::BlendMode,
) {
    let opacity = unit_opacity(opacity);
    if mode.is_normal() {
        if opacity <= 0.0 {
            return;
        }
        if opacity == 1.0 {
            composite_row(row, src);
        } else {
            composite_row_by(row, src, opacity);
        }
        return;
    }
    composite_row_mode_other(row, src, opacity, mode);
}

#[cold]
#[inline(never)]
fn composite_row_mode_other(
    row: &mut [u8],
    src: &[[f32; 4]],
    opacity: f32,
    mode: rune_core::BlendMode,
) {
    let skip_zero = mode.preserves_transparent_source();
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
        mode.blend_bgra_u8(p, c);
    }
}