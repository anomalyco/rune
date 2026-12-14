//! Arbitrary-ratio area resampling of sRGB pixels in linear-premultiplied light using
//! precomputed 15-bit fixed-point separable filter tables and strip-based dyadic `2×` halving.

use super::halve::downsample_mip_rows;
use super::srgb::{SRGB, Srgb};

/// Fixed-point weight precision (`sum(weights) == 32768`). Chosen so `65535 * 32768 < 2^31` fits
/// in `u32` without overflow and final normalization is a single right-shift by `WEIGHT_BITS`.
const WEIGHT_BITS: u32 = 15;
const WEIGHT_SUM: u32 = 1 << WEIGHT_BITS;
const WEIGHT_HALF: u32 = 1 << (WEIGHT_BITS - 1);

/// Output-row polling interval for mid-resample cancellation checks.
const ALIVE_ROW_STRIDE: u32 = 32;
/// Source-row polling interval inside large vertical filter spans or opaque pre-scans.
const ALIVE_SRC_STRIDE: usize = 64;
/// Peak scratch ceiling for strip-based dyadic `2×` pre-halving (`64 KiB`).
const MAX_DYADIC_STRIP_BYTES: u64 = 65_536;

pub(super) trait SourcePixel: Copy {
    const OPAQUE: bool;
    fn rgb(&self) -> [u8; 3];
    fn alpha_u8(&self) -> u8;
}

impl SourcePixel for [u8; 4] {
    const OPAQUE: bool = false;
    #[inline(always)]
    fn rgb(&self) -> [u8; 3] { [self[0], self[1], self[2]] }
    #[inline(always)]
    fn alpha_u8(&self) -> u8 { self[3] }
}

impl SourcePixel for [u8; 3] {
    const OPAQUE: bool = true;
    #[inline(always)]
    fn rgb(&self) -> [u8; 3] { *self }
    #[inline(always)]
    fn alpha_u8(&self) -> u8 { 255 }
}

/// Source tap range and offset into [`AxisWeights`]'s flat weight buffer for one output pixel.
#[derive(Clone, Copy)]
pub(crate) struct AxisSpan {
    pub(crate) start: u32,
    offset: u32,
    pub(crate) len: u32,
}

/// Precomputed 15-bit fixed-point 1D area-filter weights (`sum == 32768` per output index),
/// stored in a single flat `Vec<u16>` so inner resampling loops never recompute float spans.
pub(crate) struct AxisWeights {
    spans: Vec<AxisSpan>,
    weights: Vec<u16>,
}

impl AxisWeights {
    pub(crate) fn new(src_len: u32, dst_len: u32) -> Self {
        let src_f = f64::from(src_len);
        let dst_f = f64::from(dst_len);
        let est_taps = (src_len as usize).saturating_add(dst_len as usize * 2);
        let mut spans = Vec::with_capacity(dst_len as usize);
        let mut weights = Vec::with_capacity(est_taps);
        for d in 0..dst_len {
            let s0 = (f64::from(d) * src_f / dst_f).min(src_f);
            let s1 = if d + 1 == dst_len {
                src_f
            } else {
                (f64::from(d + 1) * src_f / dst_f).min(src_f)
            };
            let start = (s0.floor() as u32).min(src_len.saturating_sub(1));
            let end = (s1.ceil() as u32).clamp(start + 1, src_len);
            let span_len = (s1 - s0).max(f64::EPSILON);
            let offset = weights.len() as u32;
            let mut cum = 0.0f64;
            let mut prev_q = 0u32;
            for s in start..end {
                let raw = (f64::from(s + 1).min(s1) - f64::from(s).max(s0)).max(0.0);
                cum += raw / span_len;
                let next_q = if s + 1 == end {
                    WEIGHT_SUM
                } else {
                    ((cum * f64::from(WEIGHT_SUM)).round() as u32).clamp(prev_q, WEIGHT_SUM)
                };
                weights.push((next_q - prev_q) as u16);
                prev_q = next_q;
            }
            spans.push(AxisSpan { start, offset, len: end - start });
        }
        Self { spans, weights }
    }

    #[inline(always)]
    pub(crate) fn spans(&self) -> &[AxisSpan] {
        &self.spans
    }

    #[inline(always)]
    pub(crate) fn span(&self, dst_idx: usize) -> AxisSpan {
        self.spans[dst_idx]
    }

    #[inline(always)]
    pub(crate) fn weights(&self, span: AxisSpan) -> &[u16] {
        let start = span.offset as usize;
        &self.weights[start..start + span.len as usize]
    }
}

/// Horizontal fixed-point linear-light filter for one opaque pixel row (`[u8; 3]` or `[u8; 4]`).
#[inline]
fn horiz_opaque_pixel<P: SourcePixel>(row: &[P], x_weights: &AxisWeights, horiz: &mut [[u32; 3]]) {
    let dec = &SRGB.decode_u16;
    for (&span, acc) in x_weights.spans().iter().zip(horiz.iter_mut()) {
        let mut r = 0u32;
        let mut g = 0u32;
        let mut b = 0u32;
        let src_slice = &row[span.start as usize..(span.start + span.len) as usize];
        for (p, &wx) in src_slice.iter().zip(x_weights.weights(span)) {
            let [pr, pg, pb] = p.rgb();
            let w = u32::from(wx);
            r += u32::from(dec[pr as usize]) * w;
            g += u32::from(dec[pg as usize]) * w;
            b += u32::from(dec[pb as usize]) * w;
        }
        *acc = [
            (r + WEIGHT_HALF) >> WEIGHT_BITS,
            (g + WEIGHT_HALF) >> WEIGHT_BITS,
            (b + WEIGHT_HALF) >> WEIGHT_BITS,
        ];
    }
}

/// Horizontal fixed-point linear-light filter for one opaque sRGB RGB8 row.
#[allow(dead_code)]
#[inline]
pub(crate) fn horiz_opaque_rgb(row: &[[u8; 3]], x_weights: &AxisWeights, horiz: &mut [[u32; 3]]) {
    horiz_opaque_pixel(row, x_weights, horiz);
}

/// Horizontal fixed-point linear-light filter for one opaque sRGB RGBA8 row (alpha ignored).
#[allow(dead_code)]
#[inline]
pub(crate) fn horiz_opaque_rgba(row: &[[u8; 4]], x_weights: &AxisWeights, horiz: &mut [[u32; 3]]) {
    horiz_opaque_pixel(row, x_weights, horiz);
}

/// Horizontal fixed-point linear-premultiplied filter for one straight-alpha sRGB RGBA8 row.
///
/// Stores `sum(decode_u16 * alpha * wx) >> 8` in `horiz[..3]` (`<= 2.14e9`, fitting `u32` with 7
/// fractional bits above `decode_u16 * alpha`) and `sum(alpha * wx)` in `horiz[3]`.
#[allow(dead_code)]
#[inline]
pub(crate) fn horiz_rgba(row: &[[u8; 4]], x_weights: &AxisWeights, horiz: &mut [[u32; 4]]) {
    horiz_rgba_pixel(row, x_weights, horiz);
}

#[inline]
fn horiz_rgba_pixel<P: SourcePixel>(row: &[P], x_weights: &AxisWeights, horiz: &mut [[u32; 4]]) {
    let dec = &SRGB.decode_u16;
    for (&span, acc) in x_weights.spans().iter().zip(horiz.iter_mut()) {
        let mut r = 0u64;
        let mut g = 0u64;
        let mut b = 0u64;
        let mut a = 0u32;
        let src_slice = &row[span.start as usize..(span.start + span.len) as usize];
        for (p, &wx) in src_slice.iter().zip(x_weights.weights(span)) {
            let pa = u32::from(p.alpha_u8());
            if pa == 0 {
                continue;
            }
            let [pr, pg, pb] = p.rgb();
            let aw = pa * u32::from(wx);
            let aw64 = u64::from(aw);
            r += u64::from(dec[pr as usize]) * aw64;
            g += u64::from(dec[pg as usize]) * aw64;
            b += u64::from(dec[pb as usize]) * aw64;
            a += aw;
        }
        *acc = [
            ((r + 128) >> 8) as u32,
            ((g + 128) >> 8) as u32,
            ((b + 128) >> 8) as u32,
            a,
        ];
    }
}

/// Accumulates one horizontally filtered opaque row into the vertical `u32` row accumulator.
#[inline]
pub(crate) fn accum_vert_opaque(horiz: &[[u32; 3]], wy: u16, vert: &mut [[u32; 3]]) {
    let wy = u32::from(wy);
    for (dst, h) in vert.iter_mut().zip(horiz) {
        dst[0] += h[0] * wy;
        dst[1] += h[1] * wy;
        dst[2] += h[2] * wy;
    }
}

/// Accumulates one horizontally filtered RGBA row into the vertical `u64` row accumulator.
#[inline]
pub(crate) fn accum_vert_rgba(horiz: &[[u32; 4]], wy: u16, vert: &mut [[u64; 4]]) {
    let wy = u64::from(wy);
    for (dst, h) in vert.iter_mut().zip(horiz) {
        dst[0] += u64::from(h[0]) * wy;
        dst[1] += u64::from(h[1]) * wy;
        dst[2] += u64::from(h[2]) * wy;
        dst[3] += u64::from(h[3]) * wy;
    }
}

/// Encodes one finished opaque vertical accumulator row as sRGB RGBA8 (`a = 255`).
#[inline]
pub(crate) fn emit_opaque_row(vert: &[[u32; 3]], out: &mut Vec<u8>) {
    let srgb = &*SRGB;
    for v in vert {
        let r = ((v[0] + WEIGHT_HALF) >> WEIGHT_BITS).min(65535) as u16;
        let g = ((v[1] + WEIGHT_HALF) >> WEIGHT_BITS).min(65535) as u16;
        let b = ((v[2] + WEIGHT_HALF) >> WEIGHT_BITS).min(65535) as u16;
        out.extend_from_slice(&[
            srgb.encode_u16_opaque(r),
            srgb.encode_u16_opaque(g),
            srgb.encode_u16_opaque(b),
            255,
        ]);
    }
}

/// Encodes one finished translucent vertical accumulator row as straight-alpha sRGB RGBA8.
#[inline]
pub(crate) fn emit_rgba_row(vert: &[[u64; 4]], out: &mut Vec<u8>) {
    let srgb = &*SRGB;
    const ALPHA_SHIFT: u32 = WEIGHT_BITS * 2;
    const ALPHA_HALF: u64 = 1u64 << (ALPHA_SHIFT - 1);
    for v in vert {
        let va = v[3];
        let a = ((va + ALPHA_HALF) >> ALPHA_SHIFT).min(255) as u8;
        if a == 0 || va == 0 {
            out.extend_from_slice(&[0, 0, 0, 0]);
        } else {
            let half = va >> 1;
            let r = (((v[0] << 8) + half) / va).min(65535) as u16;
            let g = (((v[1] << 8) + half) / va).min(65535) as u16;
            let b = (((v[2] << 8) + half) / va).min(65535) as u16;
            out.extend_from_slice(&[
                srgb.encode_u16_opaque(r),
                srgb.encode_u16_opaque(g),
                srgb.encode_u16_opaque(b),
                a,
            ]);
        }
    }
}

/// First `2×2` box-halving step on a strip of opaque `[u8; 3]` or `[u8; 4]` rows into RGBA8,
/// matching `downsample_mip_rows` on opaque pixels bit-for-bit.
fn halve_source_strip_opaque<P: SourcePixel>(
    w: u32,
    strip: &[P],
    out_rows: u32,
    out: &mut Vec<u8>,
    srgb: &Srgb,
) {
    let dec = &srgb.decode_u16;
    let w = w as usize;
    let nw = w / 2;
    out.clear();
    out.resize(out_rows as usize * nw * 4, 0);
    let dst_rows = out.as_chunks_mut::<4>().0.chunks_exact_mut(nw);
    for (y, dst_row) in (0..out_rows as usize).zip(dst_rows) {
        let row0 = &strip[2 * y * w..(2 * y + 1) * w];
        let row1 = &strip[(2 * y + 1) * w..(2 * y + 2) * w];
        for ((&[p0, p1], &[p2, p3]), dst) in
            row0.as_chunks::<2>().0.iter().zip(row1.as_chunks::<2>().0).zip(dst_row)
        {
            let c0 = p0.rgb();
            let c1 = p1.rgb();
            let c2 = p2.rgb();
            let c3 = p3.rgb();
            let avg = |c: usize| {
                ((u32::from(dec[c0[c] as usize])
                    + u32::from(dec[c1[c] as usize])
                    + u32::from(dec[c2[c] as usize])
                    + u32::from(dec[c3[c] as usize])
                    + 2)
                    >> 2) as u16
            };
            *dst = [
                srgb.encode_u16_opaque(avg(0)),
                srgb.encode_u16_opaque(avg(1)),
                srgb.encode_u16_opaque(avg(2)),
                255,
            ];
        }
    }
}

/// Halves `1 << shifts` opaque source rows down to 1 RGBA8 row of width `w >> shifts` in `cur`,
/// chaining `downsample_mip_rows` across ping-pong strip buffers (`<= 64 KiB` scratch).
fn halve_strip_to_one_row<P: SourcePixel>(
    w: u32,
    strip: &[P],
    shifts: u32,
    cur: &mut Vec<u8>,
    next: &mut Vec<u8>,
    srgb: &Srgb,
) {
    let mut sw = w >> 1;
    let mut sh = 1u32 << (shifts - 1);
    halve_source_strip_opaque(w, strip, sh, cur, srgb);
    for _ in 1..shifts {
        next.clear();
        downsample_mip_rows(sw, sh, cur, false, 0..(sh >> 1), next, srgb);
        std::mem::swap(cur, next);
        sw >>= 1;
        sh >>= 1;
    }
}

/// Strip-based dyadic `2×` pre-halving for opaque inputs whose dimensions align with `(nw, nh)`
/// by `2^shifts` along both axes, keeping scratch memory `<= 80 KiB` even on 8K inputs.
fn downsample_dyadic_opaque_alive<P: SourcePixel>(
    w: u32,
    src: &[P],
    nw: u32,
    nh: u32,
    cw: u32,
    ch: u32,
    shifts: u32,
    alive: &dyn Fn() -> bool,
) -> Option<Vec<u8>> {
    let srgb = &*SRGB;
    let strip_h = 1usize << shifts;
    let strip_pixels = strip_h * w as usize;
    let mut cur = Vec::new();
    let mut next = Vec::new();
    let mut out = Vec::with_capacity(nw as usize * nh as usize * 4);

    if cw == nw && ch == nh {
        for y in 0..nh {
            if y % ALIVE_ROW_STRIDE == 0 && !alive() {
                return None;
            }
            let base = y as usize * strip_pixels;
            halve_strip_to_one_row(w, &src[base..base + strip_pixels], shifts, &mut cur, &mut next, srgb);
            out.extend_from_slice(&cur);
        }
        return Some(out);
    }

    let x_weights = AxisWeights::new(cw, nw);
    let y_weights = AxisWeights::new(ch, nh);
    let mut horiz = vec![[0u32; 3]; nw as usize];
    let mut vert = vec![[0u32; 3]; nw as usize];
    for y in 0..nh {
        if y % ALIVE_ROW_STRIDE == 0 && !alive() {
            return None;
        }
        vert.fill([0; 3]);
        let ys = y_weights.span(y as usize);
        for (yi, &wy) in y_weights.weights(ys).iter().enumerate() {
            if wy == 0 {
                continue;
            }
            if yi > 0 && yi % ALIVE_SRC_STRIDE == 0 && !alive() {
                return None;
            }
            let hy = (ys.start + yi as u32) as usize;
            let base = hy * strip_pixels;
            halve_strip_to_one_row(w, &src[base..base + strip_pixels], shifts, &mut cur, &mut next, srgb);
            horiz_opaque_rgba(cur.as_chunks::<4>().0, &x_weights, &mut horiz);
            accum_vert_opaque(&horiz, wy, &mut vert);
        }
        emit_opaque_row(&vert, &mut out);
    }
    Some(out)
}

/// Area-resamples straight-alpha sRGB RGBA8 `(w × h)` down to `(nw × nh)` in linear-premultiplied
/// light, returning `None` if `alive` becomes false mid-resample.
pub(super) fn downsample_rgba_alive(
    w: u32,
    h: u32,
    src: &[u8],
    nw: u32,
    nh: u32,
    alive: &dyn Fn() -> bool,
) -> Option<Vec<u8>> {
    downsample_area_alive(w, h, src.as_chunks::<4>().0, nw, nh, alive)
}

/// Area-resamples sRGB pixels (`[u8; 4]` straight RGBA8 or `[u8; 3]` opaque RGB8) from `(w × h)`
/// down to `(nw × nh)` in linear-premultiplied light, returning straight-alpha sRGB RGBA8 or `None`
/// if `alive` becomes false mid-resample.
pub(super) fn downsample_area_alive<P: SourcePixel>(
    w: u32,
    h: u32,
    src: &[P],
    nw: u32,
    nh: u32,
    alive: &dyn Fn() -> bool,
) -> Option<Vec<u8>> {
    if !alive() {
        return None;
    }
    let w_usize = w as usize;
    let is_opaque = if P::OPAQUE {
        true
    } else {
        let chunk_pixels = w_usize.saturating_mul(ALIVE_SRC_STRIDE).max(1);
        let mut opaque = true;
        for (idx, chunk) in src.chunks(chunk_pixels).enumerate() {
            if idx > 0 && !alive() {
                return None;
            }
            if !chunk.iter().all(|p| p.alpha_u8() == 255) {
                opaque = false;
                break;
            }
        }
        opaque
    };

    if is_opaque {
        let mut shifts = 0u32;
        let mut cw = w;
        let mut ch = h;
        while cw >= nw.saturating_mul(2)
            && ch >= nh.saturating_mul(2)
            && cw % nw.saturating_mul(2) == 0
            && ch % nh.saturating_mul(2) == 0
        {
            let next_shifts = shifts + 1;
            if u64::from(w).checked_shl(next_shifts).is_none_or(|b| b > MAX_DYADIC_STRIP_BYTES) {
                break;
            }
            cw >>= 1;
            ch >>= 1;
            shifts = next_shifts;
        }
        if shifts > 0 {
            return downsample_dyadic_opaque_alive(w, src, nw, nh, cw, ch, shifts, alive);
        }

        let x_weights = AxisWeights::new(w, nw);
        let y_weights = AxisWeights::new(h, nh);
        let mut out = Vec::with_capacity(nw as usize * nh as usize * 4);
        let mut horiz = vec![[0u32; 3]; nw as usize];
        let mut vert = vec![[0u32; 3]; nw as usize];
        for y in 0..nh {
            if y % ALIVE_ROW_STRIDE == 0 && !alive() {
                return None;
            }
            vert.fill([0; 3]);
            let ys = y_weights.span(y as usize);
            for (yi, &wy) in y_weights.weights(ys).iter().enumerate() {
                if wy == 0 {
                    continue;
                }
                if yi > 0 && yi % ALIVE_SRC_STRIDE == 0 && !alive() {
                    return None;
                }
                let sy = (ys.start + yi as u32) as usize;
                let src_row = &src[sy * w_usize..(sy + 1) * w_usize];
                horiz_opaque_pixel(src_row, &x_weights, &mut horiz);
                accum_vert_opaque(&horiz, wy, &mut vert);
            }
            emit_opaque_row(&vert, &mut out);
        }
        return Some(out);
    }

    let x_weights = AxisWeights::new(w, nw);
    let y_weights = AxisWeights::new(h, nh);
    let mut out = Vec::with_capacity(nw as usize * nh as usize * 4);
    let mut horiz = vec![[0u32; 4]; nw as usize];
    let mut vert = vec![[0u64; 4]; nw as usize];
    for y in 0..nh {
        if y % ALIVE_ROW_STRIDE == 0 && !alive() {
            return None;
        }
        vert.fill([0; 4]);
        let ys = y_weights.span(y as usize);
        for (yi, &wy) in y_weights.weights(ys).iter().enumerate() {
            if wy == 0 {
                continue;
            }
            if yi > 0 && yi % ALIVE_SRC_STRIDE == 0 && !alive() {
                return None;
            }
            let sy = (ys.start + yi as u32) as usize;
            let src_row = &src[sy * w_usize..(sy + 1) * w_usize];
            horiz_rgba_pixel(src_row, &x_weights, &mut horiz);
            accum_vert_rgba(&horiz, wy, &mut vert);
        }
        emit_rgba_row(&vert, &mut out);
    }
    Some(out)
}