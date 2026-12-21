//! Arbitrary-ratio area resampling of sRGB pixels in linear-premultiplied light using
//! precomputed 24-bit fixed-point separable filter tables and linear-`u16` strip dyadic `2×`
//! halving.

use super::srgb::SRGB;
use crate::ImageError;

/// Fixed-point weight precision (`sum(weights) == 1 << 24 = 16,777,216`). High precision prevents
/// periodic rounding bias on extreme downscale ratios (such as `6144×1 -> 1×1`) while `65535 *
/// 2^24` fits cleanly in `u64` and final normalization is a single right-shift by `WEIGHT_BITS`.
const WEIGHT_BITS: u32 = 24;
const WEIGHT_SUM: u32 = 1 << WEIGHT_BITS;
const WEIGHT_HALF: u64 = 1u64 << (WEIGHT_BITS - 1);

/// Output-row polling interval for mid-resample cancellation checks.
pub(super) const ALIVE_ROW_STRIDE: u32 = 32;
/// Source-row polling interval inside large vertical filter spans or opaque pre-scans.
pub(super) const ALIVE_SRC_STRIDE: usize = 64;
/// Peak scratch ceiling for linear-`u16` strip dyadic `2×` pre-halving (`48 KiB`).
const MAX_DYADIC_STRIP_BYTES: u64 = 48_000;
/// Maximum single-axis downscale ratio for 24-bit fixed-point `AxisWeights` (`16,384×`, keeping
/// `>= 1024` fixed-point weight units per tap). Larger ratios use exact `f64` area resampling.
const MAX_FIXED_POINT_RATIO: u64 = 16_384;

#[cold]
#[inline(never)]
fn oom_err() -> ImageError {
    ImageError("out of memory allocating RGBA resampling buffer".into())
}

/// Fallibly allocates a zero-initialized scratch vector of `len` elements.
pub(super) fn try_vec_zeroed<T: Copy>(len: usize, zero: T) -> Result<Vec<T>, ImageError> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| oom_err())?;
    v.resize(len, zero);
    Ok(v)
}

/// Fallibly resizes a reusable scratch vector to `len` elements without aborting on OOM.
fn try_resize_zeroed<T: Copy>(v: &mut Vec<T>, len: usize, zero: T) -> Result<(), ImageError> {
    v.clear();
    v.try_reserve_exact(len).map_err(|_| oom_err())?;
    v.resize(len, zero);
    Ok(())
}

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

/// Precomputed 24-bit fixed-point 1D area-filter weights (`sum == 1 << 24` per output index),
/// stored in a single flat `Vec<u32>` so inner resampling loops never recompute float spans.
pub(crate) struct AxisWeights {
    spans: Vec<AxisSpan>,
    weights: Vec<u32>,
}

impl AxisWeights {
    pub(crate) fn try_new(src_len: u32, dst_len: u32) -> Result<Self, ImageError> {
        let src_f = f64::from(src_len);
        let dst_f = f64::from(dst_len);
        let dst_usize = usize::try_from(dst_len).map_err(|_| oom_err())?;
        let est_taps = usize::try_from(src_len)
            .ok()
            .and_then(|s| dst_usize.checked_mul(2).and_then(|d2| s.checked_add(d2)))
            .ok_or_else(oom_err)?;
        let mut spans = Vec::new();
        spans.try_reserve_exact(dst_usize).map_err(|_| oom_err())?;
        let mut weights = Vec::new();
        weights.try_reserve_exact(est_taps).map_err(|_| oom_err())?;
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
                weights.push(next_q - prev_q);
                prev_q = next_q;
            }
            spans.push(AxisSpan { start, offset, len: end - start });
        }
        Ok(Self { spans, weights })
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
    pub(crate) fn weights(&self, span: AxisSpan) -> &[u32] {
        let start = span.offset as usize;
        &self.weights[start..start + span.len as usize]
    }
}

/// Horizontal fixed-point linear-light filter for one opaque pixel row (`[u8; 3]` or `[u8; 4]`).
#[inline]
fn horiz_opaque_pixel<P: SourcePixel>(row: &[P], x_weights: &AxisWeights, horiz: &mut [[u32; 3]]) {
    let dec = &SRGB.decode_u16;
    for (&span, acc) in x_weights.spans().iter().zip(horiz.iter_mut()) {
        let mut r = 0u64;
        let mut g = 0u64;
        let mut b = 0u64;
        let src_slice = &row[span.start as usize..(span.start + span.len) as usize];
        for (p, &wx) in src_slice.iter().zip(x_weights.weights(span)) {
            let [pr, pg, pb] = p.rgb();
            let w = u64::from(wx);
            r += u64::from(dec[pr as usize]) * w;
            g += u64::from(dec[pg as usize]) * w;
            b += u64::from(dec[pb as usize]) * w;
        }
        *acc = [
            ((r + WEIGHT_HALF) >> WEIGHT_BITS) as u32,
            ((g + WEIGHT_HALF) >> WEIGHT_BITS) as u32,
            ((b + WEIGHT_HALF) >> WEIGHT_BITS) as u32,
        ];
    }
}

/// Horizontal fixed-point linear-light filter for one already-linear `u16` RGB row (from strip
/// dyadic `2×` pre-halving), avoiding intermediate sRGB encode/decode round-trips.
#[inline]
fn horiz_opaque_linear_u16(row: &[[u16; 3]], x_weights: &AxisWeights, horiz: &mut [[u32; 3]]) {
    for (&span, acc) in x_weights.spans().iter().zip(horiz.iter_mut()) {
        let mut r = 0u64;
        let mut g = 0u64;
        let mut b = 0u64;
        let src_slice = &row[span.start as usize..(span.start + span.len) as usize];
        for (p, &wx) in src_slice.iter().zip(x_weights.weights(span)) {
            let w = u64::from(wx);
            r += u64::from(p[0]) * w;
            g += u64::from(p[1]) * w;
            b += u64::from(p[2]) * w;
        }
        *acc = [
            ((r + WEIGHT_HALF) >> WEIGHT_BITS) as u32,
            ((g + WEIGHT_HALF) >> WEIGHT_BITS) as u32,
            ((b + WEIGHT_HALF) >> WEIGHT_BITS) as u32,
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
/// Stores `sum(decode_u16 * alpha * wx) >> 17` in `horiz[..3]` (`<= 2.14e9`, fitting `u32` with 7
/// fractional bits above `decode_u16 * alpha`) and `sum(alpha * wx)` in `horiz[3]` (`<= 4.28e9`).
#[allow(dead_code)]
#[inline]
pub(crate) fn horiz_rgba(row: &[[u8; 4]], x_weights: &AxisWeights, horiz: &mut [[u32; 4]]) {
    horiz_rgba_pixel::<[u8; 4], false>(row, x_weights, horiz);
}

#[inline]
fn horiz_rgba_pixel<P: SourcePixel, const PREMUL: bool>(row: &[P], x_weights: &AxisWeights, horiz: &mut [[u32; 4]]) {
    let dec = &SRGB.decode_u16;
    for (&span, acc) in x_weights.spans().iter().zip(horiz.iter_mut()) {
        let mut r = 0u64;
        let mut g = 0u64;
        let mut b = 0u64;
        let mut a = 0u64;
        let src_slice = &row[span.start as usize..(span.start + span.len) as usize];
        for (p, &wx) in src_slice.iter().zip(x_weights.weights(span)) {
            let pa = u64::from(p.alpha_u8());
            if pa == 0 {
                continue;
            }
            let [pr, pg, pb] = p.rgb();
            let aw = pa * u64::from(wx);
            let rw = if PREMUL { 255u64 * u64::from(wx) } else { aw };
            r += u64::from(dec[pr as usize]) * rw;
            g += u64::from(dec[pg as usize]) * rw;
            b += u64::from(dec[pb as usize]) * rw;
            a += aw;
        }
        *acc = [
            ((r + (1u64 << 16)) >> 17) as u32,
            ((g + (1u64 << 16)) >> 17) as u32,
            ((b + (1u64 << 16)) >> 17) as u32,
            a as u32,
        ];
    }
}

/// Accumulates one horizontally filtered opaque row into the vertical `u64` row accumulator.
#[inline]
pub(crate) fn accum_vert_opaque(horiz: &[[u32; 3]], wy: u32, vert: &mut [[u64; 3]]) {
    let wy = u64::from(wy);
    for (dst, h) in vert.iter_mut().zip(horiz) {
        dst[0] += u64::from(h[0]) * wy;
        dst[1] += u64::from(h[1]) * wy;
        dst[2] += u64::from(h[2]) * wy;
    }
}

/// Accumulates one horizontally filtered RGBA row into the vertical `u64` row accumulator.
#[inline]
pub(crate) fn accum_vert_rgba(horiz: &[[u32; 4]], wy: u32, vert: &mut [[u64; 4]]) {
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
pub(crate) fn emit_opaque_row(vert: &[[u64; 3]], out: &mut Vec<u8>) {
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
            let va128 = u128::from(va);
            let half = va128 >> 1;
            let r = (((u128::from(v[0]) << 17) + half) / va128).min(65535) as u16;
            let g = (((u128::from(v[1]) << 17) + half) / va128).min(65535) as u16;
            let b = (((u128::from(v[2]) << 17) + half) / va128).min(65535) as u16;
            out.extend_from_slice(&[
                srgb.encode_u16_opaque(r),
                srgb.encode_u16_opaque(g),
                srgb.encode_u16_opaque(b),
                a,
            ]);
        }
    }
}

/// First `2×2` box-halving step on a strip of opaque `[u8; 3]` or `[u8; 4]` rows directly into
/// linear `u16` RGB (`0..=65535`), avoiding intermediate sRGB quantization.
fn halve_source_strip_linear_u16<P: SourcePixel>(
    w: u32,
    strip: &[P],
    out_rows: u32,
    out: &mut Vec<[u16; 3]>,
    dec: &[u16; 256],
) -> Result<(), ImageError> {
    let w = w as usize;
    let nw = w / 2;
    try_resize_zeroed(out, out_rows as usize * nw, [0; 3])?;
    let dst_rows = out.chunks_exact_mut(nw);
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
            *dst = [
                ((u32::from(dec[c0[0] as usize])
                    + u32::from(dec[c1[0] as usize])
                    + u32::from(dec[c2[0] as usize])
                    + u32::from(dec[c3[0] as usize])
                    + 2)
                    >> 2) as u16,
                ((u32::from(dec[c0[1] as usize])
                    + u32::from(dec[c1[1] as usize])
                    + u32::from(dec[c2[1] as usize])
                    + u32::from(dec[c3[1] as usize])
                    + 2)
                    >> 2) as u16,
                ((u32::from(dec[c0[2] as usize])
                    + u32::from(dec[c1[2] as usize])
                    + u32::from(dec[c2[2] as usize])
                    + u32::from(dec[c3[2] as usize])
                    + 2)
                    >> 2) as u16,
            ];
        }
    }
    Ok(())
}

/// Pure linear `u16` `2×2` box-halving step (`sw × sh` -> `(sw/2) × (sh/2)`) with zero sRGB
/// re-encoding between dyadic levels.
fn halve_linear_u16_rows(
    sw: u32,
    sh: u32,
    src: &[[u16; 3]],
    out: &mut Vec<[u16; 3]>,
) -> Result<(), ImageError> {
    let w = sw as usize;
    let nw = w / 2;
    let nh = (sh / 2) as usize;
    try_resize_zeroed(out, nh * nw, [0; 3])?;
    let dst_rows = out.chunks_exact_mut(nw);
    for (y, dst_row) in (0..nh).zip(dst_rows) {
        let row0 = &src[2 * y * w..(2 * y + 1) * w];
        let row1 = &src[(2 * y + 1) * w..(2 * y + 2) * w];
        for ((&[p0, p1], &[p2, p3]), dst) in
            row0.as_chunks::<2>().0.iter().zip(row1.as_chunks::<2>().0).zip(dst_row)
        {
            *dst = [
                ((u32::from(p0[0]) + u32::from(p1[0]) + u32::from(p2[0]) + u32::from(p3[0]) + 2)
                    >> 2) as u16,
                ((u32::from(p0[1]) + u32::from(p1[1]) + u32::from(p2[1]) + u32::from(p3[1]) + 2)
                    >> 2) as u16,
                ((u32::from(p0[2]) + u32::from(p1[2]) + u32::from(p2[2]) + u32::from(p3[2]) + 2)
                    >> 2) as u16,
            ];
        }
    }
    Ok(())
}

/// Finishes the remaining `shifts - 1` linear-`u16` `2×2` box-halving steps after the first
/// source-strip halving pass, leaving one row of width `src_w >> shifts` in `cur`.
fn halve_strip_remaining(
    src_w: u32,
    shifts: u32,
    cur: &mut Vec<[u16; 3]>,
    next: &mut Vec<[u16; 3]>,
) -> Result<(), ImageError> {
    let mut sw = src_w >> 1;
    let mut sh = 1u32 << (shifts - 1);
    for _ in 1..shifts {
        halve_linear_u16_rows(sw, sh, cur, next)?;
        std::mem::swap(cur, next);
        sw >>= 1;
        sh >>= 1;
    }
    Ok(())
}

/// Fallibly allocates an output straight-alpha RGBA8 buffer for `nw × nh` pixels.
pub(super) fn alloc_rgba_out(nw: u32, nh: u32) -> Result<Vec<u8>, ImageError> {
    let len = usize::try_from(nw)
        .ok()
        .and_then(|w| usize::try_from(nh).ok().and_then(|h| w.checked_mul(h)?.checked_mul(4)))
        .ok_or_else(|| ImageError("RGBA output dimensions overflow buffer size".into()))?;
    let mut out = Vec::new();
    out.try_reserve_exact(len).map_err(|_| oom_err())?;
    Ok(out)
}

/// Validates dimensions, byte length, raster caps, and axis filter-table budget for
/// [`downsample_rgba`] before any allocation occurs.
pub(crate) fn validate_downsample_rgba(
    width: u32,
    height: u32,
    byte_len: usize,
    dst_width: u32,
    dst_height: u32,
) -> Result<(), ImageError> {
    if width == 0 || height == 0 || dst_width == 0 || dst_height == 0 {
        return Err(ImageError("RGBA image dimensions must be non-zero".into()));
    }
    if dst_width > width || dst_height > height {
        return Err(ImageError(
            "downsample_rgba only supports downscaling (destination exceeds source dimensions)"
                .into(),
        ));
    }
    if dst_width > crate::MAX_SIDE
        || dst_height > crate::MAX_SIDE
        || u64::from(dst_width) * u64::from(dst_height) * 4 > crate::MAX_ALLOC
    {
        return Err(ImageError(
            "RGBA destination dimensions exceed maximum raster limits".into(),
        ));
    }
    let expected = usize::try_from(width)
        .ok()
        .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)?.checked_mul(4)));
    if expected != Some(byte_len) {
        return Err(ImageError(
            "RGBA buffer length does not match width * height * 4".into(),
        ));
    }
    if u64::from(width) + 2 * u64::from(dst_width) > crate::MAX_PIXELS
        || u64::from(height) + 2 * u64::from(dst_height) > crate::MAX_PIXELS
    {
        return Err(ImageError(
            "RGBA source dimensions exceed maximum filter table budget".into(),
        ));
    }
    Ok(())
}

/// Downscales straight-alpha sRGB RGBA8 pixels (`width * height * 4` bytes, rows top first)
/// from `width × height` to `dst_width × dst_height` using area resampling in linear-premultiplied
/// light.
///
/// Source dimensions may exceed `8192` pixels per side so callers can shrink large raw pixel
/// buffers (such as panoramic screenshots or cameras) before upload, while destination dimensions
/// stay within Rune's raster caps (`8192` px per side and `256 MiB` RGBA8) and each 1D filter
/// table stays bounded (`src + 2 * dst <= 8192²`).
///
/// When `(dst_width, dst_height) == (width, height)`, copies `rgba` verbatim with exact bit
/// identity and no linear/premultiply round-trip.
///
/// # Errors
///
/// Returns [`ImageError`] without allocating if any dimension is zero, `dst_width > width` or
/// `dst_height > height`, the destination exceeds `8192` px per side or `256 MiB`, `rgba.len()`
/// does not equal `width * height * 4`, an axis exceeds the filter-table budget, or allocation
/// fails.
pub fn downsample_rgba(
    width: u32,
    height: u32,
    rgba: &[u8],
    dst_width: u32,
    dst_height: u32,
) -> Result<Vec<u8>, ImageError> {
    validate_downsample_rgba(width, height, rgba.len(), dst_width, dst_height)?;
    if (dst_width, dst_height) == (width, height) {
        let mut out = Vec::new();
        out.try_reserve_exact(rgba.len()).map_err(|_| oom_err())?;
        out.extend_from_slice(rgba);
        return Ok(out);
    }
    downsample_rgba_alive(width, height, rgba, dst_width, dst_height, &|| true)
        .expect("always alive")
}

/// Source and destination dimensions for a separable area resampling pass.
#[derive(Clone, Copy)]
pub(super) struct ResampleDims {
    pub(super) w: u32,
    pub(super) h: u32,
    pub(super) nw: u32,
    pub(super) nh: u32,
}

#[inline]
fn exceeds_fixed_point_ratio(dims: ResampleDims) -> bool {
    u64::from(dims.w) > u64::from(dims.nw) * MAX_FIXED_POINT_RATIO
        || u64::from(dims.h) > u64::from(dims.nh) * MAX_FIXED_POINT_RATIO
}

#[inline(never)]
fn scan_opaque_alive(
    len: usize,
    w_usize: usize,
    alive: &dyn Fn() -> bool,
    chunk_opaque: &dyn Fn(usize, usize) -> bool,
) -> Option<bool> {
    let chunk_pixels = w_usize.saturating_mul(ALIVE_SRC_STRIDE).max(1);
    let mut start = 0;
    while start < len {
        if start > 0 && !alive() {
            return None;
        }
        let end = start.saturating_add(chunk_pixels).min(len);
        if !chunk_opaque(start, end) {
            return Some(false);
        }
        start = end;
    }
    Some(true)
}

#[inline(never)]
fn compute_dyadic_shifts(dims: ResampleDims) -> (u32, u32, u32) {
    let mut shifts = 0u32;
    let mut cw = dims.w;
    let mut ch = dims.h;
    while cw >= dims.nw.saturating_mul(2)
        && ch >= dims.nh.saturating_mul(2)
        && cw % dims.nw.saturating_mul(2) == 0
        && ch % dims.nh.saturating_mul(2) == 0
    {
        let next_shifts = shifts + 1;
        // Strip size after step 0: (w / 2) * 2^(next_shifts - 1) * 6 bytes = 3 * w * 2^(next_shifts - 1).
        if (u64::from(dims.w) * 3)
            .checked_shl(next_shifts - 1)
            .is_none_or(|b| b > MAX_DYADIC_STRIP_BYTES)
        {
            break;
        }
        cw >>= 1;
        ch >>= 1;
        shifts = next_shifts;
    }
    (cw, ch, shifts)
}

#[inline(never)]
fn downsample_opaque_rows_alive(
    dims: ResampleDims,
    alive: &dyn Fn() -> bool,
    fill_row: &mut dyn FnMut(usize, &AxisWeights, &mut [[u32; 3]]) -> Result<(), ImageError>,
) -> Result<Option<Vec<u8>>, ImageError> {
    let mut out = alloc_rgba_out(dims.nw, dims.nh)?;
    let x_weights = AxisWeights::try_new(dims.w, dims.nw)?;
    let y_weights = AxisWeights::try_new(dims.h, dims.nh)?;
    let mut horiz = try_vec_zeroed(dims.nw as usize, [0u32; 3])?;
    let mut vert = try_vec_zeroed(dims.nw as usize, [0u64; 3])?;
    for y in 0..dims.nh {
        if y % ALIVE_ROW_STRIDE == 0 && !alive() {
            return Ok(None);
        }
        vert.fill([0; 3]);
        let ys = y_weights.span(y as usize);
        for (yi, &wy) in y_weights.weights(ys).iter().enumerate() {
            if wy == 0 {
                continue;
            }
            if yi > 0 && yi % ALIVE_SRC_STRIDE == 0 && !alive() {
                return Ok(None);
            }
            fill_row((ys.start + yi as u32) as usize, &x_weights, &mut horiz)?;
            accum_vert_opaque(&horiz, wy, &mut vert);
        }
        emit_opaque_row(&vert, &mut out);
    }
    Ok(Some(out))
}

#[inline(never)]
fn downsample_rgba_rows_alive(
    dims: ResampleDims,
    alive: &dyn Fn() -> bool,
    fill_row: &mut dyn FnMut(usize, &AxisWeights, &mut [[u32; 4]]),
) -> Result<Option<Vec<u8>>, ImageError> {
    let mut out = alloc_rgba_out(dims.nw, dims.nh)?;
    let x_weights = AxisWeights::try_new(dims.w, dims.nw)?;
    let y_weights = AxisWeights::try_new(dims.h, dims.nh)?;
    let mut horiz = try_vec_zeroed(dims.nw as usize, [0u32; 4])?;
    let mut vert = try_vec_zeroed(dims.nw as usize, [0u64; 4])?;
    for y in 0..dims.nh {
        if y % ALIVE_ROW_STRIDE == 0 && !alive() {
            return Ok(None);
        }
        vert.fill([0; 4]);
        let ys = y_weights.span(y as usize);
        for (yi, &wy) in y_weights.weights(ys).iter().enumerate() {
            if wy == 0 {
                continue;
            }
            if yi > 0 && yi % ALIVE_SRC_STRIDE == 0 && !alive() {
                return Ok(None);
            }
            fill_row((ys.start + yi as u32) as usize, &x_weights, &mut horiz);
            accum_vert_rgba(&horiz, wy, &mut vert);
        }
        emit_rgba_row(&vert, &mut out);
    }
    Ok(Some(out))
}

/// Strip-based linear-`u16` dyadic `2×` pre-halving for opaque inputs whose dimensions align with
/// `(dims.nw, dims.nh)` by `2^shifts` along both axes, encoding sRGB RGBA8 once at the final output.
#[inline(never)]
fn downsample_dyadic_opaque_inner(
    dims: ResampleDims,
    src_w: u32,
    shifts: u32,
    alive: &dyn Fn() -> bool,
    halve_first: &mut dyn FnMut(usize, u32, &mut Vec<[u16; 3]>, &[u16; 256]) -> Result<(), ImageError>,
) -> Result<Option<Vec<u8>>, ImageError> {
    let srgb = &*SRGB;
    let dec = &srgb.decode_u16;
    let first_rows = 1u32 << (shifts - 1);
    let mut cur: Vec<[u16; 3]> = Vec::new();
    let mut next: Vec<[u16; 3]> = Vec::new();
    if dims.w == dims.nw && dims.h == dims.nh {
        let mut out = alloc_rgba_out(dims.nw, dims.nh)?;
        for y in 0..dims.nh {
            if y % ALIVE_ROW_STRIDE == 0 && !alive() {
                return Ok(None);
            }
            halve_first(y as usize, first_rows, &mut cur, dec)?;
            halve_strip_remaining(src_w, shifts, &mut cur, &mut next)?;
            for p in &cur {
                out.extend_from_slice(&[
                    srgb.encode_u16_opaque(p[0]),
                    srgb.encode_u16_opaque(p[1]),
                    srgb.encode_u16_opaque(p[2]),
                    255,
                ]);
            }
        }
        return Ok(Some(out));
    }
    downsample_opaque_rows_alive(dims, alive, &mut |hy, x_weights, horiz| {
        halve_first(hy, first_rows, &mut cur, dec)?;
        halve_strip_remaining(src_w, shifts, &mut cur, &mut next)?;
        horiz_opaque_linear_u16(&cur, x_weights, horiz);
        Ok(())
    })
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
) -> Option<Result<Vec<u8>, ImageError>> {
    downsample_area_mode_alive::<[u8; 4], false>(w, h, src.as_chunks::<4>().0, nw, nh, alive)
}

/// Area-resamples linear-premultiplied `Mip0` sRGB RGBA8 `(w × h)` directly down to straight-alpha
/// `(nw × nh)` without un-premultiplying the full-resolution source buffer.
pub(super) fn downsample_premul_rgba_alive(
    w: u32,
    h: u32,
    src: &[u8],
    nw: u32,
    nh: u32,
    alive: &dyn Fn() -> bool,
) -> Option<Result<Vec<u8>, ImageError>> {
    downsample_area_mode_alive::<[u8; 4], true>(w, h, src.as_chunks::<4>().0, nw, nh, alive)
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
) -> Option<Result<Vec<u8>, ImageError>> {
    downsample_area_mode_alive::<P, false>(w, h, src, nw, nh, alive)
}

#[inline]
fn downsample_opaque_pixel_alive<P: SourcePixel>(
    dims: ResampleDims, src: &[P], alive: &dyn Fn() -> bool,
) -> Option<Result<Vec<u8>, ImageError>> {
    if exceeds_fixed_point_ratio(dims) {
        return super::precise::downsample_opaque_f64_alive(dims, src, alive);
    }
    let w_usize = dims.w as usize;
    let (cw, ch, shifts) = compute_dyadic_shifts(dims);
    if shifts > 0 {
        let strip_pixels = (1usize << shifts) * w_usize;
        let coarse = ResampleDims { w: cw, h: ch, nw: dims.nw, nh: dims.nh };
        return downsample_dyadic_opaque_inner(coarse, dims.w, shifts, alive, &mut |si, rows, cur, dec| {
            halve_source_strip_linear_u16(dims.w, &src[si * strip_pixels..(si + 1) * strip_pixels], rows, cur, dec)
        })
        .transpose();
    }
    downsample_opaque_rows_alive(dims, alive, &mut |sy, xw, horiz| {
        horiz_opaque_pixel(&src[sy * w_usize..(sy + 1) * w_usize], xw, horiz);
        Ok(())
    })
    .transpose()
}

fn downsample_area_mode_alive<P: SourcePixel, const PREMUL: bool>(
    w: u32, h: u32, src: &[P], nw: u32, nh: u32, alive: &dyn Fn() -> bool,
) -> Option<Result<Vec<u8>, ImageError>> {
    if !alive() {
        return None;
    }
    let dims = ResampleDims { w, h, nw, nh };
    let w_usize = w as usize;
    let is_opaque = if P::OPAQUE {
        true
    } else {
        scan_opaque_alive(src.len(), w_usize, alive, &|s, e| src[s..e].iter().all(|p| p.alpha_u8() == 255))?
    };
    if is_opaque {
        return downsample_opaque_pixel_alive(dims, src, alive);
    }
    if exceeds_fixed_point_ratio(dims) {
        return super::precise::downsample_rgba_f64_alive::<P, PREMUL>(dims, src, alive);
    }
    downsample_rgba_rows_alive(dims, alive, &mut |sy, xw, horiz| {
        horiz_rgba_pixel::<P, PREMUL>(&src[sy * w_usize..(sy + 1) * w_usize], xw, horiz);
    })
    .transpose()
}
