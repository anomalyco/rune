//! 4- and 8-pixel SIMD row blend dispatch (`x86_64` SSE2/AVX2, `aarch64` NEON, and `wasm32` `simd128`) and bit-exact
//! scalar oracle.
//!
//! Every kernel computes the GPU-matching `Bgra8Unorm` premultiplied source-over blend in 8-bit
//! steps (`q(s + d * (1 - a / 255))`), preserving scalar tails, sparse skips, and exact rounding
//! (no fused multiply-add). For integer `s, d, a in 0..=255`, `q(s + d * (1 - a / 255))` equals
//! `s.saturating_add((((d * (255 - a) + 128) + ((d * (255 - a) + 128) >> 8)) >> 8) as u8)` across
//! all 16,777,216 combinations, and `1.0 - a * (1.0 / 255.0)` produces the exact same rounded byte
//! as `1.0 - a / 255.0`.

#[cfg(target_arch = "x86_64")]
use std::sync::atomic::{AtomicU8, Ordering};

use rune_paint::LCD_MEAN_EPSILON;

use super::super::raster::{LCD_MEAN_ENTRIES, f16x4, sanitize_layer_rgba, unit_opacity};
use super::{Src, opaque, q, steps};

#[cfg(any(
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
    all(target_arch = "wasm32", target_feature = "simd128")
))]
pub(super) const INV_255: f32 = 1.0 / 255.0;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn run_quads(n: usize, f: impl FnOnce(usize)) -> usize {
    let q = n & !3;
    if q > 0 { f(q); }
    q
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
pub(super) fn has_avx2() -> bool {
    if cfg!(target_feature = "avx2") {
        return true;
    }
    static AVX2: AtomicU8 = AtomicU8::new(0);
    let v = AVX2.load(Ordering::Relaxed);
    if v != 0 {
        return v == 2;
    }
    detect_avx2(&AVX2)
}

#[cfg(target_arch = "x86_64")]
#[cold]
#[inline(never)]
fn detect_avx2(slot: &AtomicU8) -> bool {
    let on = std::arch::is_x86_feature_detected!("avx2");
    slot.store(if on { 2 } else { 1 }, Ordering::Relaxed);
    on
}

#[cfg(all(target_arch = "x86_64", not(target_os = "android")))]
#[inline(always)]
pub(super) fn has_avx2_f16c() -> bool {
    if cfg!(all(target_feature = "avx2", target_feature = "f16c")) {
        return true;
    }
    static AVX2_F16C: AtomicU8 = AtomicU8::new(0);
    let v = AVX2_F16C.load(Ordering::Relaxed);
    if v != 0 {
        return v == 2;
    }
    detect_avx2_f16c(&AVX2_F16C)
}

#[cfg(all(target_arch = "x86_64", not(target_os = "android")))]
#[cold]
#[inline(never)]
fn detect_avx2_f16c(slot: &AtomicU8) -> bool {
    let on = std::arch::is_x86_feature_detected!("avx2")
        && std::arch::is_x86_feature_detected!("f16c");
    slot.store(if on { 2 } else { 1 }, Ordering::Relaxed);
    on
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[inline(always)]
pub(super) fn gather_mask<const N: usize>(m: &[u8; N], lut: &[f32; 256]) -> ([f32; N], u64) {
    let mut cov = [0.0f32; N];
    let mut drawn = 0u64;
    for j in 0..N {
        if m[j] != 0 {
            drawn += 1;
            cov[j] = lut[m[j] as usize];
        }
    }
    (cov, drawn)
}

#[cfg(any(
    target_arch = "x86_64",
    all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
    all(target_arch = "wasm32", target_feature = "simd128")
))]
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub(super) fn gather_lcd<const N: usize>(
    m: &[u8],
    channel: &[f32; 256],
    lcd_mean: &[f32; LCD_MEAN_ENTRIES],
) -> ([f32; N], [f32; N], [f32; N], [f32; N], u64, bool) {
    let (mut kr, mut kg, mut kb, mut ma) = ([0.0f32; N], [0.0f32; N], [0.0f32; N], [0.0f32; N]);
    let mut drawn = 0u64;
    let mut active = false;
    for j in 0..N {
        let (r, g, b) = (m[j * 3], m[j * 3 + 1], m[j * 3 + 2]);
        let sum = r as usize + g as usize + b as usize;
        if sum == 0 {
            continue;
        }
        drawn += 1;
        let mean = lcd_mean[sum];
        #[allow(clippy::neg_cmp_op_on_partial_ord)]
        if !(mean >= LCD_MEAN_EPSILON) {
            continue;
        }
        active = true;
        kr[j] = channel[r as usize];
        kg[j] = channel[g as usize];
        kb[j] = channel[b as usize];
        ma[j] = mean;
    }
    (kr, kg, kb, ma, drawn, active)
}

/// Bit-exact scalar reference implementations used as tails, fallbacks on non-SIMD targets, and
/// the pixel-for-pixel oracle verified by `lanes_tests`.
pub(super) mod scalar {
    use super::{LCD_MEAN_ENTRIES, LCD_MEAN_EPSILON, Src, f16x4, opaque, q, sanitize_layer_rgba, steps, unit_opacity};

    #[inline]
    pub(in super::super) fn over_px(p: &mut [u8], s: &Src) {
        for (px, src) in p.iter_mut().zip(s.bgra) {
            *px = q(src + *px as f32 * s.keep);
        }
    }

    #[inline]
    pub(in super::super) fn over_rgba_px(p: &mut [u8], c: [f32; 4]) {
        over_px(p, &Src::new(c));
    }

    #[inline]
    pub(in super::super) fn over_lcd_px(p: &mut [u8], c: [f32; 4], k: [f32; 3]) {
        let s = [steps(c[2]), steps(c[1]), steps(c[0]), steps(c[3])];
        let keep = [
            1.0 - steps(k[2]) / 255.0,
            1.0 - steps(k[1]) / 255.0,
            1.0 - steps(k[0]) / 255.0,
            1.0 - s[3] / 255.0,
        ];
        for ch in 0..4 {
            p[ch] = q(s[ch] + p[ch] as f32 * keep[ch]);
        }
    }

    #[inline]
    pub(in super::super) fn over_bgra8_px(p: &mut [u8], s: [u8; 4]) {
        if u32::from_ne_bytes(s) == 0 {
            return;
        }
        if s[3] == 255 {
            p[..4].copy_from_slice(&s);
            return;
        }
        let keep = 1.0 - s[3] as f32 / 255.0;
        for ch in 0..4 {
            p[ch] = q(s[ch] as f32 + p[ch] as f32 * keep);
        }
    }

    #[inline]
    pub(in super::super) fn over_row(row: &mut [u8], s: &Src) {
        let [b, g, r, a] = s.bgra;
        let keep = s.keep;
        for p in row.as_chunks_mut::<4>().0 {
            p[0] = q(b + p[0] as f32 * keep);
            p[1] = q(g + p[1] as f32 * keep);
            p[2] = q(r + p[2] as f32 * keep);
            p[3] = q(a + p[3] as f32 * keep);
        }
    }

    #[inline]
    pub(in super::super) fn over_bgra8_row(dst: &mut [u8], src: &[u8]) {
        for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
            over_bgra8_px(d, *s);
        }
    }

    #[inline]
    pub(in super::super) fn over_bgra8_row_by(dst: &mut [u8], src: &[u8], opacity: f32) {
        let opacity = unit_opacity(opacity);
        if opacity <= 0.0 {
            return;
        }
        let k = opacity / 255.0;
        for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
            if u32::from_ne_bytes(*s) == 0 {
                continue;
            }
            over_rgba_px(d, [s[2] as f32 * k, s[1] as f32 * k, s[0] as f32 * k, s[3] as f32 * k]);
        }
    }

    #[inline]
    pub(in super::super) fn composite_row_by(row: &mut [u8], src: &[[f32; 4]], opacity: f32) {
        let opacity = unit_opacity(opacity);
        if opacity <= 0.0 {
            return;
        }
        for (p, s) in row.as_chunks_mut::<4>().0.iter_mut().zip(src) {
            if *s == [0.0; 4] {
                continue;
            }
            over_rgba_px(p, [s[0] * opacity, s[1] * opacity, s[2] * opacity, s[3] * opacity]);
        }
    }

    #[inline]
    pub(in super::super) fn write_opaque_row(dst: &mut [u8], mut sample: impl FnMut(usize) -> [f32; 4]) {
        for (idx, p) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            *p = opaque(sample(idx));
        }
    }

    #[inline]
    pub(in super::super) fn lerp_row_const_cov(
        dst: &mut [u8],
        cov: f32,
        keep: f32,
        mut sample: impl FnMut(usize) -> [f32; 4],
    ) {
        let cov = unit_opacity(cov);
        for (idx, p) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let col = sample(idx);
            let s = [steps(col[2] * cov), steps(col[1] * cov), steps(col[0] * cov), steps(col[3] * cov)];
            for ch in 0..4 {
                p[ch] = q(s[ch] + p[ch] as f32 * keep);
            }
        }
    }

    #[inline]
    pub(in super::super) fn over_mask_row(dst: &mut [u8], mask: &[u8], fill: [f32; 4], lut: &[f32; 256]) -> u64 {
        let mut drawn = 0u64;
        for (p, &v) in dst.as_chunks_mut::<4>().0.iter_mut().zip(mask) {
            if v == 0 {
                continue;
            }
            drawn += 1;
            let cov = lut[v as usize];
            let c = [fill[0] * cov, fill[1] * cov, fill[2] * cov, fill[3] * cov];
            if c[0].max(c[1]).max(c[2]).max(c[3]) * 255.0 <= 0.5 {
                continue;
            }
            over_rgba_px(p, c);
        }
        drawn
    }

    #[inline]
    pub(in super::super) fn over_mask_layer_row(
        dst: &mut [[f32; 4]],
        mask: &[u8],
        fill: [f32; 4],
        lut: &[f32; 256],
        additive: bool,
    ) -> u64 {
        let mut drawn = 0u64;
        let fill_finite = fill.iter().all(|v| v.is_finite());
        for (d, &v) in dst.iter_mut().zip(mask) {
            if v == 0 {
                continue;
            }
            drawn += 1;
            let cov = lut[v as usize];
            if !fill_finite || !cov.is_finite() {
                continue;
            }
            let c = f16x4(sanitize_layer_rgba([fill[0] * cov, fill[1] * cov, fill[2] * cov, fill[3] * cov]));
            let k = if additive { 1.0 } else { 1.0 - c[3] };
            *d = f16x4(sanitize_layer_rgba([c[0] + d[0] * k, c[1] + d[1] * k, c[2] + d[2] * k, c[3] + d[3] * k]));
        }
        drawn
    }

    #[inline]
    pub(in super::super) fn over_lcd_row(
        dst: &mut [u8],
        mask_rgb: &[u8],
        fill: [f32; 4],
        channel: &[f32; 256],
        lcd_mean: &[f32; LCD_MEAN_ENTRIES],
    ) -> u64 {
        let mut drawn = 0u64;
        for (p, c3) in dst.as_chunks_mut::<4>().0.iter_mut().zip(mask_rgb.as_chunks::<3>().0) {
            if *c3 == [0; 3] {
                continue;
            }
            drawn += 1;
            let mean = lcd_mean[c3[0] as usize + c3[1] as usize + c3[2] as usize];
            #[allow(clippy::neg_cmp_op_on_partial_ord)]
            if !(mean >= LCD_MEAN_EPSILON) {
                continue;
            }
            let kc = [channel[c3[0] as usize], channel[c3[1] as usize], channel[c3[2] as usize]];
            over_lcd_px(
                p,
                [fill[0] * kc[0], fill[1] * kc[1], fill[2] * kc[2], fill[3] * mean],
                [fill[3] * kc[0], fill[3] * kc[1], fill[3] * kc[2]],
            );
        }
        drawn
    }
}

/// Blends constant premultiplied source `s` over every 4-byte BGRA pixel in `row`.
#[inline]
pub(super) fn over_row(row: &mut [u8], s: &Src) {
    let n = row.len() / 4;
    #[cfg(target_arch = "x86_64")]
    let done = {
        let mut done = 0usize;
        if n >= 8 && has_avx2() {
            let octets = n / 8;
            // SAFETY: AVX2 is verified by `has_avx2()` and `octets * 32 <= row.len()`.
            #[allow(unsafe_code)]
            unsafe { super::x86::over_row_avx2(&mut row[..octets * 32], s.bgra_u8()); }
            done = octets * 8;
        }
        let quads = (n - done) / 4;
        if quads > 0 {
            super::x86::over_row_sse2(&mut row[done * 4..(done + quads * 4) * 4], s.bgra_u8());
            done += quads * 4;
        }
        done
    };
    #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
    let done = {
        let quads = n / 4;
        if quads > 0 {
            super::neon::over_row_neon(&mut row[..quads * 16], s.bgra_u8());
        }
        quads * 4
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let done = run_quads(n, |q| super::wasm::over_row_wasm(&mut row[..q * 4], s.bgra_u8()));
    #[cfg(not(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    let done = 0usize;
    if done < n {
        scalar::over_row(&mut row[done * 4..n * 4], s);
    }
}

/// Blends tightly packed premultiplied BGRA8 texels `src` over `dst` at full opacity.
#[inline]
pub(super) fn over_bgra8_row(dst: &mut [u8], src: &[u8]) {
    let n = (dst.len() / 4).min(src.len() / 4);
    #[cfg(target_arch = "x86_64")]
    let done = {
        let mut done = 0usize;
        if n >= 8 && has_avx2() {
            let octets = n / 8;
            // SAFETY: AVX2 is verified by `has_avx2()` and `octets * 32` is in bounds for both slices.
            #[allow(unsafe_code)]
            unsafe { super::x86::over_bgra8_row_avx2(&mut dst[..octets * 32], &src[..octets * 32]); }
            done = octets * 8;
        }
        let quads = (n - done) / 4;
        if quads > 0 {
            let (a, b) = (done * 4, (done + quads * 4) * 4);
            super::x86::over_bgra8_row_sse2(&mut dst[a..b], &src[a..b]);
            done += quads * 4;
        }
        done
    };
    #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
    let done = {
        let quads = n / 4;
        if quads > 0 {
            super::neon::over_bgra8_row_neon(&mut dst[..quads * 16], &src[..quads * 16]);
        }
        quads * 4
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let done = run_quads(n, |q| super::wasm::over_bgra8_row_wasm(&mut dst[..q * 4], &src[..q * 4]));
    #[cfg(not(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    let done = 0usize;
    if done < n {
        scalar::over_bgra8_row(&mut dst[done * 4..n * 4], &src[done * 4..n * 4]);
    }
}

/// Blends tightly packed premultiplied BGRA8 texels `src` scaled by `opacity` over `dst`.
#[inline]
pub(super) fn over_bgra8_row_by(dst: &mut [u8], src: &[u8], opacity: f32) {
    let opacity = unit_opacity(opacity);
    if opacity <= 0.0 {
        return;
    }
    let n = (dst.len() / 4).min(src.len() / 4);
    #[cfg(target_arch = "x86_64")]
    let done = {
        let mut done = 0usize;
        if n >= 8 && has_avx2() {
            let octets = n / 8;
            // SAFETY: AVX2 is verified by `has_avx2()` and `octets * 32` is in bounds for both slices.
            #[allow(unsafe_code)]
            unsafe { super::x86::over_bgra8_row_by_avx2(&mut dst[..octets * 32], &src[..octets * 32], opacity); }
            done = octets * 8;
        }
        let quads = (n - done) / 4;
        if quads > 0 {
            let (a, b) = (done * 4, (done + quads * 4) * 4);
            super::x86::over_bgra8_row_by_sse2(&mut dst[a..b], &src[a..b], opacity);
            done += quads * 4;
        }
        done
    };
    #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
    let done = {
        let quads = n / 4;
        if quads > 0 {
            super::neon::over_bgra8_row_by_neon(&mut dst[..quads * 16], &src[..quads * 16], opacity);
        }
        quads * 4
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let done = run_quads(n, |q| super::wasm::over_bgra8_row_by_wasm(&mut dst[..q * 4], &src[..q * 4], opacity));
    #[cfg(not(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    let done = 0usize;
    if done < n {
        scalar::over_bgra8_row_by(&mut dst[done * 4..n * 4], &src[done * 4..n * 4], opacity);
    }
}

/// Composites premultiplied RGBA `f32` layer texels `src` scaled by `opacity` over BGRA8 `row`.
#[inline]
pub(super) fn composite_row_by(row: &mut [u8], src: &[[f32; 4]], opacity: f32) {
    let opacity = unit_opacity(opacity);
    if opacity <= 0.0 {
        return;
    }
    let n = (row.len() / 4).min(src.len());
    #[cfg(target_arch = "x86_64")]
    let done = {
        let mut done = 0usize;
        if n >= 8 && has_avx2() {
            let octets = n / 8;
            // SAFETY: AVX2 is verified by `has_avx2()` and both slices cover `octets * 8` pixels.
            #[allow(unsafe_code)]
            unsafe { super::x86::composite_row_by_avx2(&mut row[..octets * 32], &src[..octets * 8], opacity); }
            done = octets * 8;
        }
        let quads = (n - done) / 4;
        if quads > 0 {
            super::x86::composite_row_by_sse2(&mut row[done * 4..(done + quads * 4) * 4], &src[done..done + quads * 4], opacity);
            done += quads * 4;
        }
        done
    };
    #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
    let done = {
        let quads = n / 4;
        if quads > 0 {
            super::neon::composite_row_by_neon(&mut row[..quads * 16], &src[..quads * 4], opacity);
        }
        quads * 4
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let done = run_quads(n, |q| super::wasm::composite_row_by_wasm(&mut row[..q * 4], &src[..q], opacity));
    #[cfg(not(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    let done = 0usize;
    if done < n {
        scalar::composite_row_by(&mut row[done * 4..n * 4], &src[done..n], opacity);
    }
}

/// Blends an unclipped grayscale glyph mask span over BGRA8 `dst`, returning the count of
/// non-zero mask pixels touched.
#[inline]
pub(super) fn over_mask_row(dst: &mut [u8], mask: &[u8], fill: [f32; 4], lut: &[f32; 256]) -> u64 {
    let n = (dst.len() / 4).min(mask.len());
    let mut drawn = 0u64;
    #[cfg(target_arch = "x86_64")]
    let done = {
        let mut done = 0usize;
        if n >= 8 && has_avx2() {
            let octets = n / 8;
            // SAFETY: AVX2 is verified by `has_avx2()` and both slices cover `octets * 8` pixels.
            #[allow(unsafe_code)]
            unsafe { drawn += super::x86::over_mask_row_avx2(&mut dst[..octets * 32], &mask[..octets * 8], fill, lut); }
            done = octets * 8;
        }
        let quads = (n - done) / 4;
        if quads > 0 {
            drawn += super::x86::over_mask_row_sse2(&mut dst[done * 4..(done + quads * 4) * 4], &mask[done..done + quads * 4], fill, lut);
            done += quads * 4;
        }
        done
    };
    #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
    let done = {
        let quads = n / 4;
        if quads > 0 {
            drawn += super::neon::over_mask_row_neon(&mut dst[..quads * 16], &mask[..quads * 4], fill, lut);
        }
        quads * 4
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let done = run_quads(n, |q| drawn += super::wasm::over_mask_row_wasm(&mut dst[..q * 4], &mask[..q], fill, lut));
    #[cfg(not(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    let done = 0usize;
    if done < n {
        drawn += scalar::over_mask_row(&mut dst[done * 4..n * 4], &mask[done..n], fill, lut);
    }
    drawn
}

/// Blends an unclipped grayscale glyph mask span over an `f16`-quantized RGBA layer row `dst`,
/// returning the count of non-zero mask pixels touched.
#[inline]
pub(super) fn over_mask_layer_row(
    dst: &mut [[f32; 4]],
    mask: &[u8],
    fill: [f32; 4],
    lut: &[f32; 256],
    additive: bool,
) -> u64 {
    let n = dst.len().min(mask.len());
    #[cfg(all(target_arch = "x86_64", not(target_os = "android")))]
    if n >= 2
        && has_avx2_f16c()
        && fill.iter().all(|v| v.is_finite() && v.abs() <= super::super::raster::F16_MAX)
        && lut[1..].iter().all(|v| v.is_finite() && v.abs() <= 1.0)
    {
        // SAFETY: AVX2 + F16C are verified by `has_avx2_f16c()` and both slices cover `n` pixels.
        #[allow(unsafe_code)]
        return unsafe {
            super::x86::over_mask_layer_row_avx2_f16c(&mut dst[..n], &mask[..n], fill, lut, additive)
        };
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if n >= 1 && fill.iter().all(|v| v.is_finite()) {
        return super::wasm::over_mask_layer_row_wasm(&mut dst[..n], &mask[..n], fill, lut, additive);
    }
    scalar::over_mask_layer_row(&mut dst[..n], &mask[..n], fill, lut, additive)
}

/// Blends an unclipped LCD subpixel glyph mask span (`3` bytes per pixel) over BGRA8 `dst` using
/// the gamma channel LUT and exact 766-entry mean LUT, returning the count of non-zero triplets.
#[inline]
pub(super) fn over_lcd_row(
    dst: &mut [u8],
    mask_rgb: &[u8],
    fill: [f32; 4],
    channel: &[f32; 256],
    lcd_mean: &[f32; LCD_MEAN_ENTRIES],
) -> u64 {
    let n = (dst.len() / 4).min(mask_rgb.len() / 3);
    let mut drawn = 0u64;
    #[cfg(target_arch = "x86_64")]
    let done = {
        let mut done = 0usize;
        if n >= 8 && has_avx2() {
            let octets = n / 8;
            // SAFETY: AVX2 is verified by `has_avx2()` and both slices cover `octets * 8` pixels.
            #[allow(unsafe_code)]
            unsafe {
                drawn += super::x86::over_lcd_row_avx2(&mut dst[..octets * 32], &mask_rgb[..octets * 24], fill, channel, lcd_mean);
            }
            done = octets * 8;
        }
        let quads = (n - done) / 4;
        if quads > 0 {
            drawn += super::x86::over_lcd_row_sse2(
                &mut dst[done * 4..(done + quads * 4) * 4],
                &mask_rgb[done * 3..(done + quads * 4) * 3],
                fill,
                channel,
                lcd_mean,
            );
            done += quads * 4;
        }
        done
    };
    #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
    let done = {
        let quads = n / 4;
        if quads > 0 {
            drawn += super::neon::over_lcd_row_neon(&mut dst[..quads * 16], &mask_rgb[..quads * 12], fill, channel, lcd_mean);
        }
        quads * 4
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let done = run_quads(n, |q| drawn += super::wasm::over_lcd_row_wasm(&mut dst[..q * 4], &mask_rgb[..q * 3], fill, channel, lcd_mean));
    #[cfg(not(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    let done = 0usize;
    if done < n {
        drawn += scalar::over_lcd_row(&mut dst[done * 4..n * 4], &mask_rgb[done * 3..n * 3], fill, channel, lcd_mean);
    }
    drawn
}

/// Writes premultiplied RGBA pixels from `src` directly into BGRA8 row `dst`, dispatching
/// 4-pixel SIMD batches with exact scalar tails.
#[inline]
pub(super) fn write_opaque_slice(dst: &mut [u8], src: &[[f32; 4]]) {
    let n = (dst.len() / 4).min(src.len());
    #[cfg(target_arch = "x86_64")]
    let done = if n >= 4 {
        let simd = n & !3;
        if has_avx2() {
            // SAFETY: AVX2 is verified by `has_avx2()` and `simd <= n <= dst.len() / 4`.
            #[allow(unsafe_code)]
            unsafe {
                super::x86::write_opaque_row_avx2(&mut dst[..simd * 4], &src[..simd]);
            }
        } else {
            super::x86::write_opaque_row_sse2(&mut dst[..simd * 4], &src[..simd]);
        }
        simd
    } else {
        0
    };
    #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
    let done = if n >= 4 {
        let simd = n & !3;
        super::neon::write_opaque_row_neon(&mut dst[..simd * 4], &src[..simd]);
        simd
    } else {
        0
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let done = run_quads(n, |q| super::wasm::write_opaque_row_wasm(&mut dst[..q * 4], &src[..q]));
    #[cfg(not(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    let done = 0usize;
    if done < n {
        scalar::write_opaque_row(&mut dst[done * 4..n * 4], |off| src[done + off]);
    }
}

/// Interpolates each BGRA8 pixel in `dst` toward `src` by constant coverage `cov` with
/// precomputed destination weight `keep`, dispatching 4-pixel SIMD batches with exact tails.
#[inline]
pub(super) fn lerp_slice_const_cov(dst: &mut [u8], src: &[[f32; 4]], cov: f32, keep: f32) {
    let cov = unit_opacity(cov);
    let n = (dst.len() / 4).min(src.len());
    #[cfg(target_arch = "x86_64")]
    let done = if n >= 4 {
        let simd = n & !3;
        if has_avx2() {
            // SAFETY: AVX2 is verified by `has_avx2()` and `simd <= n <= dst.len() / 4`.
            #[allow(unsafe_code)]
            unsafe {
                super::x86::lerp_row_const_cov_avx2(&mut dst[..simd * 4], &src[..simd], cov, keep);
            }
        } else {
            super::x86::lerp_row_const_cov_sse2(&mut dst[..simd * 4], &src[..simd], cov, keep);
        }
        simd
    } else {
        0
    };
    #[cfg(all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"))]
    let done = if n >= 4 {
        let simd = n & !3;
        super::neon::lerp_row_const_cov_neon(&mut dst[..simd * 4], &src[..simd], cov, keep);
        simd
    } else {
        0
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let done = run_quads(n, |q| super::wasm::lerp_row_const_cov_wasm(&mut dst[..q * 4], &src[..q], cov, keep));
    #[cfg(not(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    let done = 0usize;
    if done < n {
        scalar::lerp_row_const_cov(&mut dst[done * 4..n * 4], cov, keep, |off| src[done + off]);
    }
}

/// Writes premultiplied RGBA pixels produced by `sample(idx)` directly into BGRA8 row `dst`,
/// dispatching 4-pixel SIMD batches with exact scalar tails.
#[inline]
pub(super) fn write_opaque_row(dst: &mut [u8], mut sample: impl FnMut(usize) -> [f32; 4]) {
    let n = dst.len() / 4;
    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
        all(target_arch = "wasm32", target_feature = "simd128")
    ))]
    let done = if n >= 4 {
        let mut buf = [[0.0f32; 4]; 32];
        let mut done = 0usize;
        while done + 4 <= n {
            let take = ((n - done) & !3).min(buf.len());
            for (k, slot) in buf[..take].iter_mut().enumerate() {
                *slot = sample(done + k);
            }
            write_opaque_slice(&mut dst[done * 4..(done + take) * 4], &buf[..take]);
            done += take;
        }
        done
    } else {
        0
    };
    #[cfg(not(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    let done = 0usize;
    if done < n {
        scalar::write_opaque_row(&mut dst[done * 4..n * 4], |off| sample(done + off));
    }
}

/// Interpolates each BGRA8 pixel in `dst` toward `sample(idx)` by constant coverage `cov` with
/// precomputed destination weight `keep`, dispatching 4-pixel SIMD batches with exact tails.
#[inline]
pub(super) fn lerp_row_const_cov(
    dst: &mut [u8],
    cov: f32,
    keep: f32,
    mut sample: impl FnMut(usize) -> [f32; 4],
) {
    let cov = unit_opacity(cov);
    let n = dst.len() / 4;
    #[cfg(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
        all(target_arch = "wasm32", target_feature = "simd128")
    ))]
    let done = if n >= 4 {
        let mut buf = [[0.0f32; 4]; 32];
        let mut done = 0usize;
        while done + 4 <= n {
            let take = ((n - done) & !3).min(buf.len());
            for (k, slot) in buf[..take].iter_mut().enumerate() {
                *slot = sample(done + k);
            }
            lerp_slice_const_cov(&mut dst[done * 4..(done + take) * 4], &buf[..take], cov, keep);
            done += take;
        }
        done
    } else {
        0
    };
    #[cfg(not(any(
        target_arch = "x86_64",
        all(target_arch = "aarch64", target_feature = "neon", target_endian = "little"),
        all(target_arch = "wasm32", target_feature = "simd128")
    )))]
    let done = 0usize;
    if done < n {
        scalar::lerp_row_const_cov(&mut dst[done * 4..n * 4], cov, keep, |off| sample(done + off));
    }
}
