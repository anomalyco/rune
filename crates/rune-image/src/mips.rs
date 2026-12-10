//! Linear-light mip chains, built whole on a cache worker or a slice at a time where the
//! same thread also draws frames (the browser's main thread), so it can stop between slices.
use super::{ColorGamut, Decoded, ImageError, Mip, MipChain};

pub(super) fn mip_chain(width: u32, height: u32, bytes: &[u8]) -> Result<Decoded, ImageError> {
    mip_chain_with_gamut(width, height, bytes, ColorGamut::Srgb)
}

pub(super) fn mip_chain_with_gamut(
    width: u32,
    height: u32,
    bytes: &[u8],
    gamut: ColorGamut,
) -> Result<Decoded, ImageError> {
    let mut decoded = mip_chain_with_intrinsic(width, height, bytes, None)?;
    decoded.gamut = gamut;
    Ok(decoded)
}

/// Pixel count ceiling (`1024 × 1024`, 4 MiB mip 0) for lazy sub-mip generation. Larger images
/// build their full mip pyramid eagerly on the decode worker so painting never stalls.
pub(crate) const LAZY_MIP_MAX_PIXELS: u64 = 1024 * 1024;

pub(super) fn mip_chain_with_intrinsic(
    width: u32,
    height: u32,
    bytes: &[u8],
    intrinsic: Option<[f32; 2]>,
) -> Result<Decoded, ImageError> {
    let (mip0, has_alpha) = build_mip0(width, height, bytes)?;
    let mips = if width == 1 && height == 1 {
        MipChain::from_mip0(mip0)
    } else if u64::from(width) * u64::from(height) > LAZY_MIP_MAX_PIXELS {
        let mip1 = build_mip1_straight(width, height, bytes);
        let tail = build_sub_mips(&mip1);
        let mut all = Vec::with_capacity(2 + tail.len());
        all.push(mip0);
        all.push(mip1);
        all.extend(tail);
        MipChain::from_eager(all)
    } else if has_alpha {
        MipChain::from_mip0_and_mip1(mip0, build_mip1_straight(width, height, bytes))
    } else {
        MipChain::from_mip0(mip0)
    };
    Ok(Decoded { mips, motion: None, intrinsic, gamut: ColorGamut::Srgb })
}

/// Eagerly builds every mip level down to `1 × 1` into a flat `Vec<Mip>` (used by bounded
/// streaming animation workers that store `Arc<[Mip]>`).
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn mip_chain_eager(width: u32, height: u32, bytes: &[u8]) -> Result<Vec<Mip>, ImageError> {
    let (mip0, _) = build_mip0(width, height, bytes)?;
    if width == 1 && height == 1 {
        return Ok(vec![mip0]);
    }
    let mip1 = build_mip1_straight(width, height, bytes);
    let tail = build_sub_mips(&mip1);
    let mut out = Vec::with_capacity(2 + tail.len());
    out.push(mip0);
    out.push(mip1);
    out.extend(tail);
    Ok(out)
}

/// Number of mip levels from `w × h` down to `1 × 1` inclusive (0 when either side is 0).
#[inline]
pub(crate) fn mip_count_for(mut w: u32, mut h: u32) -> usize {
    if w == 0 || h == 0 {
        return 0;
    }
    let mut count = 1;
    while w > 1 || h > 1 {
        w = (w / 2).max(1);
        h = (h / 2).max(1);
        count += 1;
    }
    count
}

/// Dimensions of mip `level` for a base image of `w × h`.
#[inline]
pub(crate) fn mip_dimensions(mut w: u32, mut h: u32, level: usize) -> (u32, u32) {
    for _ in 0..level {
        if w == 1 && h == 1 {
            break;
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    (w, h)
}

/// Chooses the smallest prefiltered mip level for a `w × h` base image whose dimensions still
/// cover both axes of `drawn` (in target device pixels, clamped to `[1, base_side]`; `NaN`
/// behaves as `1.0`). Returns `None` when either side is 0.
pub(crate) fn select_mip_level_for_size(mut w: u32, mut h: u32, drawn: [f32; 2]) -> Option<usize> {
    if w == 0 || h == 0 {
        return None;
    }
    let target_w = if drawn[0].is_nan() { 1.0 } else { drawn[0].clamp(1.0, w as f32) };
    let target_h = if drawn[1].is_nan() { 1.0 } else { drawn[1].clamp(1.0, h as f32) };
    let mut level = 0;
    while w > 1 || h > 1 {
        let nw = (w / 2).max(1);
        let nh = (h / 2).max(1);
        if (nw as f32) < target_w || (nh as f32) < target_h {
            break;
        }
        w = nw;
        h = nh;
        level += 1;
    }
    Some(level)
}

/// Exact CPU byte length of an RGBA8 mip chain from `w × h` down to `1 × 1`.
pub(crate) fn mip_chain_bytes(mut w: u32, mut h: u32) -> usize {
    if w == 0 || h == 0 {
        return 0;
    }
    let mut total = 0usize;
    loop {
        let level = (w as usize).saturating_mul(h as usize).saturating_mul(4);
        total = total.saturating_add(level);
        if w == 1 && h == 1 {
            break;
        }
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    total
}

/// Target dimensions fitting `(w, h)` inside `max_px` square while preserving aspect ratio.
/// Never upscales and never rounds either side below 1.
pub fn scaled_dimensions(w: u32, h: u32, max_px: u32) -> (u32, u32) {
    let longest = w.max(h);
    if max_px == 0 || longest <= max_px {
        return (w, h);
    }
    if w >= h {
        let nh = ((f64::from(h) * f64::from(max_px)) / f64::from(w)).round().clamp(1.0, f64::from(max_px)) as u32;
        (max_px, nh)
    } else {
        let nw = ((f64::from(w) * f64::from(max_px)) / f64::from(h)).round().clamp(1.0, f64::from(max_px)) as u32;
        (nw, max_px)
    }
}

/// Validates straight-alpha RGBA8 `bytes` and resamples them in linear-premultiplied light to
/// `(nw, nh)`. Returns `bytes` unchanged when `(nw, nh) == (w, h)`.
pub fn downsample_rgba_to(
    w: u32,
    h: u32,
    bytes: Vec<u8>,
    nw: u32,
    nh: u32,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    downsample_rgba_to_with_max_source(w, h, bytes, nw, nh, super::MAX_SIDE)
}

/// Like [`downsample_rgba_to`], allowing source sides up to `max_source_side` while keeping
/// output sides within [`super::MAX_SIDE`].
pub(super) fn downsample_rgba_to_with_max_source(
    w: u32,
    h: u32,
    bytes: Vec<u8>,
    nw: u32,
    nh: u32,
    max_source_side: u32,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let expected = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4));
    if w == 0 || h == 0 || nw == 0 || nh == 0
        || w > max_source_side || h > max_source_side
        || nw > super::MAX_SIDE || nh > super::MAX_SIDE
        || expected != Some(bytes.len())
    {
        return Err(ImageError("RGBA image dimensions or byte length are invalid".into()));
    }
    if (nw, nh) == (w, h) {
        return Ok((w, h, bytes));
    }
    Ok((nw, nh, downsample_rgba(w, h, &bytes, nw, nh)))
}

/// Validates opaque sRGB RGB8 `bytes` and resamples them in linear light directly into opaque
/// sRGB RGBA8 (`a = 255`) at `(nw, nh)`, avoiding a full-size RGBA8 intermediate buffer.
#[cfg(test)]
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(feature = "png")), allow(dead_code))]
pub(super) fn downsample_rgb_to_rgba(
    w: u32,
    h: u32,
    bytes: &[u8],
    nw: u32,
    nh: u32,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    downsample_rgb_to_rgba_with_max_source(w, h, bytes, nw, nh, super::MAX_SIDE)
}

/// Like `downsample_rgb_to_rgba`, allowing source sides up to `max_source_side` while keeping
/// output sides within [`super::MAX_SIDE`].
#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(feature = "png")), allow(dead_code))]
pub(super) fn downsample_rgb_to_rgba_with_max_source(
    w: u32,
    h: u32,
    bytes: &[u8],
    nw: u32,
    nh: u32,
    max_source_side: u32,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let expected = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(3));
    if w == 0 || h == 0 || nw == 0 || nh == 0
        || w > max_source_side || h > max_source_side
        || nw > super::MAX_SIDE || nh > super::MAX_SIDE
        || expected != Some(bytes.len())
    {
        return Err(ImageError("RGB image dimensions or byte length are invalid".into()));
    }
    if (nw, nh) == (w, h) {
        let mut out = Vec::with_capacity(w as usize * h as usize * 4);
        for p in bytes.as_chunks::<3>().0 {
            out.extend_from_slice(&[p[0], p[1], p[2], 255]);
        }
        return Ok((w, h, out));
    }
    Ok((nw, nh, downsample_area(w, h, bytes.as_chunks::<3>().0, nw, nh)))
}

/// Validates straight-alpha RGBA8 `bytes` and, when `max_px` is `Some` and smaller than the
/// longest side, downsamples them in linear-premultiplied light to fit `max_px`.
#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
pub(super) fn maybe_downsample_rgba(
    w: u32,
    h: u32,
    bytes: Vec<u8>,
    max_px: Option<u32>,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    maybe_downsample_rgba_with_max_source(w, h, bytes, max_px, super::MAX_SIDE)
}

/// Like [`maybe_downsample_rgba`], allowing source sides up to `max_source_side`.
pub(super) fn maybe_downsample_rgba_with_max_source(
    w: u32,
    h: u32,
    bytes: Vec<u8>,
    max_px: Option<u32>,
    max_source_side: u32,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let (nw, nh) = match max_px {
        Some(max_px) => scaled_dimensions(w, h, max_px),
        None => (w, h),
    };
    downsample_rgba_to_with_max_source(w, h, bytes, nw, nh, max_source_side)
}

#[derive(Clone, Copy)]
pub(super) struct ColSpan {
    pub(super) x0: f64,
    pub(super) x1: f64,
    pub(super) sx_start: u32,
    pub(super) sx_end: u32,
}

pub(super) fn col_spans(w: u32, nw: u32) -> Vec<ColSpan> {
    let wf = f64::from(w);
    let nwf = f64::from(nw);
    (0..nw)
        .map(|x| {
            let x0 = (f64::from(x) * wf / nwf).min(wf);
            let x1 = if x + 1 == nw { wf } else { (f64::from(x + 1) * wf / nwf).min(wf) };
            ColSpan {
                x0,
                x1,
                sx_start: x0.floor() as u32,
                sx_end: (x1.ceil() as u32).min(w),
            }
        })
        .collect()
}

trait SourcePixel {
    const OPAQUE: bool;
    fn rgb(&self) -> [u8; 3];
    fn alpha(&self) -> f32;
}

impl SourcePixel for [u8; 4] {
    const OPAQUE: bool = false;
    #[inline(always)]
    fn rgb(&self) -> [u8; 3] { [self[0], self[1], self[2]] }
    #[inline(always)]
    fn alpha(&self) -> f32 { self[3] as f32 / 255.0 }
}

impl SourcePixel for [u8; 3] {
    const OPAQUE: bool = true;
    #[inline(always)]
    fn rgb(&self) -> [u8; 3] { *self }
    #[inline(always)]
    fn alpha(&self) -> f32 { 1.0 }
}

/// Area-resamples straight-alpha sRGB RGBA8 `(w × h)` down to `(nw × nh)` in linear-premultiplied
/// light, returning straight-alpha sRGB RGBA8.
fn downsample_rgba(w: u32, h: u32, src: &[u8], nw: u32, nh: u32) -> Vec<u8> {
    downsample_area(w, h, src.as_chunks::<4>().0, nw, nh)
}

/// Area-resamples sRGB pixels (`[u8; 4]` straight RGBA8 or `[u8; 3]` opaque RGB8) from `(w × h)`
/// down to `(nw × nh)` in linear-premultiplied light, returning straight-alpha sRGB RGBA8.
fn downsample_area<P: SourcePixel>(w: u32, h: u32, src: &[P], nw: u32, nh: u32) -> Vec<u8> {
    let srgb = &*SRGB;
    let spans = col_spans(w, nw);
    let mut out = Vec::with_capacity(nw as usize * nh as usize * 4);
    let mut row_sum = vec![[0.0f64; 4]; nw as usize];
    let hf = f64::from(h);
    let nhf = f64::from(nh);
    let w_usize = w as usize;
    for y in 0..nh {
        row_sum.fill([0.0; 4]);
        let y0 = (f64::from(y) * hf / nhf).min(hf);
        let y1 = if y + 1 == nh { hf } else { (f64::from(y + 1) * hf / nhf).min(hf) };
        let sy_start = y0.floor() as u32;
        let sy_end = (y1.ceil() as u32).min(h);
        for sy in sy_start..sy_end {
            let wy = (f64::from(sy + 1).min(y1) - f64::from(sy).max(y0)).max(0.0);
            if wy == 0.0 { continue; }
            let src_row = &src[sy as usize * w_usize..(sy as usize + 1) * w_usize];
            for (span, acc) in spans.iter().zip(&mut row_sum) {
                for sx in span.sx_start..span.sx_end {
                    let wx = (f64::from(sx + 1).min(span.x1) - f64::from(sx).max(span.x0)).max(0.0);
                    let weight = wx * wy;
                    let p = &src_row[sx as usize];
                    let aw = if P::OPAQUE { weight } else { f64::from(p.alpha()) * weight };
                    let [r, g, b] = p.rgb();
                    acc[0] += f64::from(srgb.decode[r as usize]) * aw;
                    acc[1] += f64::from(srgb.decode[g as usize]) * aw;
                    acc[2] += f64::from(srgb.decode[b as usize]) * aw;
                    acc[3] += aw;
                }
            }
        }
        let y_span = (y1 - y0).max(f64::EPSILON);
        for (span, sum) in spans.iter().zip(&row_sum) {
            if P::OPAQUE {
                let inv_w = if sum[3] > 0.0 { 1.0 / sum[3] } else { 0.0 };
                out.extend_from_slice(&[
                    srgb.encode((sum[0] * inv_w) as f32, 255),
                    srgb.encode((sum[1] * inv_w) as f32, 255),
                    srgb.encode((sum[2] * inv_w) as f32, 255),
                    255,
                ]);
            } else {
                let area = (span.x1 - span.x0).max(f64::EPSILON) * y_span;
                let a = byte((sum[3] / area) as f32);
                if a == 0 || sum[3] <= 0.0 {
                    out.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    let inv_a = 1.0 / sum[3];
                    out.extend_from_slice(&[
                        srgb.encode((sum[0] * inv_a) as f32, 255),
                        srgb.encode((sum[1] * inv_a) as f32, 255),
                        srgb.encode((sum[2] * inv_a) as f32, 255),
                        a,
                    ]);
                }
            }
        }
    }
    out
}

/// Builds mip level 0 (linear-premultiplied sRGB RGBA8) from straight-alpha `bytes`, returning
/// `(mip0, has_alpha)` where `has_alpha` is true if any pixel had `alpha < 255`.
pub(crate) fn build_mip0(width: u32, height: u32, bytes: &[u8]) -> Result<(Mip, bool), ImageError> {
    if width == 0 || height == 0 || width > super::MAX_SIDE || height > super::MAX_SIDE
        || bytes.len() != width as usize * height as usize * 4
    {
        return Err(ImageError("RGBA image dimensions or byte length are invalid".into()));
    }
    let srgb = &*SRGB;
    // Mip 0 is the source with RGB premultiplied in linear light; an opaque pixel is unchanged.
    let mut top = bytes.to_vec();
    let mut has_alpha = false;
    let dec = &srgb.decode_u16;
    for p in top.as_chunks_mut::<4>().0 {
        let a = p[3];
        if a == 255 { continue; }
        has_alpha = true;
        if a == 0 {
            *p = [0; 4];
            continue;
        }
        let a32 = u32::from(a);
        for c in 0..3 {
            let lin = ((u32::from(dec[p[c] as usize]) * a32 + 127) / 255) as u16;
            p[c] = srgb.encode_u16(lin, a);
        }
    }
    Ok((Mip { width, height, pixels: top.into_boxed_slice() }, has_alpha))
}

fn downsample_mip_rows(w: u32, h: u32, src: &[u8], straight: bool, range: std::ops::Range<u32>, out: &mut Vec<u8>, srgb: &Srgb) {
    if w.is_multiple_of(2) && h.is_multiple_of(2) {
        if straight { downsample_rows_2x2_straight_u16(w, src, range, out, srgb); }
        else { downsample_rows_2x2_premul_u16(w, src, range, out, srgb); }
    } else if straight {
        downsample_rows_odd(w, h, src, range, out, srgb, |p| {
            let a = p[3] as f32 / 255.0;
            [srgb.decode[p[0] as usize] * a, srgb.decode[p[1] as usize] * a, srgb.decode[p[2] as usize] * a, a]
        });
    } else {
        downsample_rows_odd(w, h, src, range, out, srgb, |p| {
            [srgb.decode[p[0] as usize], srgb.decode[p[1] as usize], srgb.decode[p[2] as usize], p[3] as f32 / 255.0]
        });
    }
}

/// Builds mip 1 directly from straight-alpha `src` so translucent edges premultiply once.
fn build_mip1_straight(w: u32, h: u32, src: &[u8]) -> Mip {
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    let mut out = Vec::with_capacity(nw as usize * nh as usize * 4);
    downsample_mip_rows(w, h, src, true, 0..nh, &mut out, &SRGB);
    Mip { width: nw, height: nh, pixels: out.into_boxed_slice() }
}

/// Lazily builds every remaining sub-mip strictly below `base` down to `1 × 1`.
pub(crate) fn build_sub_mips(base: &Mip) -> Box<[Mip]> {
    let count = mip_count_for(base.width, base.height).saturating_sub(1);
    if count == 0 { return Box::new([]); }
    let srgb = &*SRGB;
    let mut out: Vec<Mip> = Vec::with_capacity(count);
    let mut next = Vec::new();
    for _ in 0..count {
        let last = out.last().unwrap_or(base);
        let (w, h) = (last.width, last.height);
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        next.reserve_exact(nw as usize * nh as usize * 4);
        downsample_mip_rows(w, h, &last.pixels, false, 0..nh, &mut next, srgb);
        out.push(Mip { width: nw, height: nh, pixels: std::mem::take(&mut next).into_boxed_slice() });
    }
    out.into_boxed_slice()
}

/// A mip chain under construction: mip 0 at once, then the smaller levels a slice of rows at a time.
#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) struct MipSteps<'a> {
    source: &'a [u8],
    mips: Vec<Mip>,
    next: Vec<u8>,
    row: u32,
}

#[cfg(any(test, all(target_arch = "wasm32", target_os = "unknown")))]
impl<'a> MipSteps<'a> {
    pub(super) fn new(width: u32, height: u32, bytes: &'a [u8]) -> Result<Self, ImageError> {
        let (mip0, _) = build_mip0(width, height, bytes)?;
        Ok(MipSteps { source: bytes, mips: vec![mip0], next: Vec::new(), row: 0 })
    }

    pub(super) fn step(&mut self, mut budget: usize) -> bool {
        let srgb = &*SRGB;
        loop {
            let last = self.mips.last().expect("mip 0 is built first");
            let (w, h) = (last.width, last.height);
            if w == 1 && h == 1 { return true; }
            if budget == 0 { return false; }
            let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
            if self.row == 0 { self.next.reserve_exact(nw as usize * nh as usize * 4); }
            let rows = (budget / nw as usize).clamp(1, (nh - self.row) as usize) as u32;
            let straight = self.mips.len() == 1;
            let src = if straight { self.source } else { &last.pixels };
            downsample_mip_rows(w, h, src, straight, self.row..self.row + rows, &mut self.next, srgb);
            self.row += rows;
            budget = budget.saturating_sub(rows as usize * nw as usize);
            if self.row == nh {
                self.mips.push(Mip { width: nw, height: nh, pixels: std::mem::take(&mut self.next).into_boxed_slice() });
                self.row = 0;
            }
        }
    }

    pub(super) fn finish(self) -> Decoded {
        Decoded { mips: MipChain::from_eager(self.mips), motion: None, intrinsic: None, gamut: ColorGamut::Srgb }
    }
}

/// Pure-integer `u16` linear-light 2×2 box halving for straight-alpha sRGB RGBA8 (`mip 0 → mip 1`),
/// premultiplying each pixel once before averaging so translucent edges keep full precision.
fn downsample_rows_2x2_straight_u16(
    w: u32,
    src: &[u8],
    rows: std::ops::Range<u32>,
    out: &mut Vec<u8>,
    srgb: &Srgb,
) {
    let src = src.as_chunks::<4>().0;
    let (w, dec) = (w as usize, &srgb.decode_u16);
    let nw = w / 2;
    let start = out.len();
    out.resize(start + (rows.end - rows.start) as usize * nw * 4, 0);
    let dst_rows = out[start..].as_chunks_mut::<4>().0.chunks_exact_mut(nw);
    for (y, dst_row) in (rows.start as usize..rows.end as usize).zip(dst_rows) {
        let (row0, row1) = (&src[2 * y * w..(2 * y + 1) * w], &src[(2 * y + 1) * w..(2 * y + 2) * w]);
        for ((&[p0, p1], &[p2, p3]), dst) in row0.as_chunks::<2>().0.iter().zip(row1.as_chunks::<2>().0).zip(dst_row) {
            if (p0[3] & p1[3] & p2[3] & p3[3]) == 255 {
                let avg = |c: usize| ((u32::from(dec[p0[c] as usize]) + u32::from(dec[p1[c] as usize]) + u32::from(dec[p2[c] as usize]) + u32::from(dec[p3[c] as usize]) + 2) >> 2) as u16;
                *dst = [srgb.encode_u16_opaque(avg(0)), srgb.encode_u16_opaque(avg(1)), srgb.encode_u16_opaque(avg(2)), 255];
                continue;
            }
            let (a0, a1, a2, a3) = (u32::from(p0[3]), u32::from(p1[3]), u32::from(p2[3]), u32::from(p3[3]));
            let a = ((a0 + a1 + a2 + a3 + 2) >> 2) as u8;
            if a == 0 { continue; }
            let avg_a = |c: usize| ((u32::from(dec[p0[c] as usize]) * a0 + u32::from(dec[p1[c] as usize]) * a1 + u32::from(dec[p2[c] as usize]) * a2 + u32::from(dec[p3[c] as usize]) * a3 + 510) / 1020) as u16;
            *dst = [srgb.encode_u16(avg_a(0), a), srgb.encode_u16(avg_a(1), a), srgb.encode_u16(avg_a(2), a), a];
        }
    }
}

/// Pure-integer `u16` linear-light 2×2 box halving for already-premultiplied sRGB RGBA8
/// (`mip k → mip k+1` for `k ≥ 1`).
fn downsample_rows_2x2_premul_u16(
    w: u32,
    src: &[u8],
    rows: std::ops::Range<u32>,
    out: &mut Vec<u8>,
    srgb: &Srgb,
) {
    let src = src.as_chunks::<4>().0;
    let w = w as usize;
    let nw = w / 2;
    let dec = &srgb.decode_u16;
    let row_count = (rows.end - rows.start) as usize;
    let start = out.len();
    out.resize(start + row_count * nw * 4, 0);
    let dst_rows = out[start..].as_chunks_mut::<4>().0.chunks_exact_mut(nw);
    for (y, dst_row) in (rows.start as usize..rows.end as usize).zip(dst_rows) {
        let row0 = &src[2 * y * w..(2 * y + 1) * w];
        let row1 = &src[(2 * y + 1) * w..(2 * y + 2) * w];
        for ((&[p0, p1], &[p2, p3]), dst) in row0.as_chunks::<2>().0.iter().zip(row1.as_chunks::<2>().0).zip(dst_row) {
            let sum_a = u32::from(p0[3]) + u32::from(p1[3]) + u32::from(p2[3]) + u32::from(p3[3]);
            let a = ((sum_a + 2) >> 2) as u8;
            if a == 0 {
                continue;
            }
            let r = ((u32::from(dec[p0[0] as usize])
                + u32::from(dec[p1[0] as usize])
                + u32::from(dec[p2[0] as usize])
                + u32::from(dec[p3[0] as usize])
                + 2) >> 2) as u16;
            let g = ((u32::from(dec[p0[1] as usize])
                + u32::from(dec[p1[1] as usize])
                + u32::from(dec[p2[1] as usize])
                + u32::from(dec[p3[1] as usize])
                + 2) >> 2) as u16;
            let b = ((u32::from(dec[p0[2] as usize])
                + u32::from(dec[p1[2] as usize])
                + u32::from(dec[p2[2] as usize])
                + u32::from(dec[p3[2] as usize])
                + 2) >> 2) as u16;
            *dst = [srgb.encode_u16(r, a), srgb.encode_u16(g, a), srgb.encode_u16(b, a), a];
        }
    }
}

/// Rows `rows` of odd-sized `w`×`h` RGBA8 `src` halved by area, appended to `out`, summing `linear`
/// (premultiplied linear RGBA) of each source pixel so the last odd row/column is included.
fn downsample_rows_odd(
    w: u32,
    h: u32,
    src: &[u8],
    rows: std::ops::Range<u32>,
    out: &mut Vec<u8>,
    srgb: &Srgb,
    linear: impl Fn(&[u8; 4]) -> [f32; 4],
) {
    let src = src.as_chunks::<4>().0;
    let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
    for y in rows { for x in 0..nw {
        let (x0, x1) = (x as f32 * w as f32 / nw as f32, (x + 1) as f32 * w as f32 / nw as f32);
        let (y0, y1) = (y as f32 * h as f32 / nh as f32, (y + 1) as f32 * h as f32 / nh as f32);
        let mut sum = [0.0; 4];
        for sy in y0.floor() as u32..(y1.ceil() as u32).min(h) {
            for sx in x0.floor() as u32..(x1.ceil() as u32).min(w) {
                let weight = ((sx + 1) as f32).min(x1) - (sx as f32).max(x0);
                let weight = weight * (((sy + 1) as f32).min(y1) - (sy as f32).max(y0));
                let p = linear(&src[(sy * w + sx) as usize]);
                for c in 0..4 { sum[c] += p[c] * weight; }
            }
        }
        let area = (x1 - x0) * (y1 - y0);
        let [r, g, b, a] = sum.map(|v| v / area);
        let a = byte(a);
        out.extend_from_slice(&[srgb.encode(r, a), srgb.encode(g, a), srgb.encode(b, a), a]);
    }}
}
/// Chooses the mip level and dimensions for a `w × h` base image drawn at `drawn` under
/// `filter`, stepping down until both sides fit `limit` (or reaching `1 × 1`), without
/// materializing sub-mip pixel buffers.
pub(crate) fn pick_mip_level_for_size(
    w: u32,
    h: u32,
    drawn: [f32; 2],
    filter: crate::place::ImageFilter,
    limit: u32,
) -> (usize, u32, u32) {
    let mut level = if filter == crate::place::ImageFilter::Linear {
        select_mip_level_for_size(w, h, drawn).unwrap_or(0)
    } else {
        0
    };
    let (mut mw, mut mh) = mip_dimensions(w, h, level);
    while mw.max(mh) > limit && (mw > 1 || mh > 1) {
        mw = (mw / 2).max(1);
        mh = (mh / 2).max(1);
        level += 1;
    }
    (level, mw, mh)
}

/// Linear-premultiplied mip bytes back to straight-alpha RGBA8 in the stored pixels' native
/// [`ColorGamut`] (sRGB or Display P3, both sharing the sRGB transfer curve) without gamut
/// conversion or Display P3 clipping.
///
/// Opaque pixels (`a == 255`) pass through unchanged, translucent pixels (`1..=254`) undo
/// linear-light premultiplication, and fully transparent pixels (`a == 0`) zero RGB.
pub(crate) fn straight_rgba_native(pixels: &[u8]) -> Vec<u8> {
    straight_rgba_for_gamut(pixels, ColorGamut::Srgb)
}

/// Linear-premultiplied mip bytes back to straight-alpha sRGB RGBA8, undoing [`build_mip0`]:
/// opaque sRGB pixels are unchanged, translucent ones un-premultiply in linear light, and
/// [`ColorGamut::DisplayP3`] pixels convert to clamped sRGB in linear light.
pub(super) fn straight_rgba_for_gamut(pixels: &[u8], gamut: ColorGamut) -> Vec<u8> {
    let srgb = &*SRGB;
    let mut out = pixels.to_vec();
    match gamut {
        ColorGamut::Srgb => {
            for p in out.as_chunks_mut::<4>().0 {
                match p[3] {
                    255 => {}
                    0 => *p = [0; 4],
                    alpha => {
                        let a = alpha as f32 / 255.0;
                        for c in &mut p[..3] { *c = srgb.encode(srgb.decode[*c as usize] / a, 255); }
                    }
                }
            }
        }
        ColorGamut::DisplayP3 | ColorGamut::Bt2020 => {
            let to_srgb: fn([f32; 3]) -> [f32; 3] = if gamut == ColorGamut::Bt2020 {
                rune_core::color::linear_bt2020_to_srgb
            } else {
                rune_core::color::linear_p3_to_srgb
            };
            for p in out.as_chunks_mut::<4>().0 {
                match p[3] {
                    0 => *p = [0; 4],
                    alpha => {
                        let lin = if alpha == 255 {
                            [
                                srgb.decode[p[0] as usize],
                                srgb.decode[p[1] as usize],
                                srgb.decode[p[2] as usize],
                            ]
                        } else {
                            let inv_a = 255.0 / alpha as f32;
                            [
                                srgb.decode[p[0] as usize] * inv_a,
                                srgb.decode[p[1] as usize] * inv_a,
                                srgb.decode[p[2] as usize] * inv_a,
                            ]
                        };
                        let [sr, sg, sb] = to_srgb(lin);
                        p[0] = srgb.encode(sr, 255);
                        p[1] = srgb.encode(sg, 255);
                        p[2] = srgb.encode(sb, 255);
                    }
                }
            }
        }
    }
    out
}

fn convert_straight_gamut_to_srgb(rgba: &mut [u8], to_srgb: fn([f32; 3]) -> [f32; 3]) {
    let srgb = &*SRGB;
    for p in rgba.as_chunks_mut::<4>().0 {
        let lin = [
            srgb.decode[p[0] as usize],
            srgb.decode[p[1] as usize],
            srgb.decode[p[2] as usize],
        ];
        let [sr, sg, sb] = to_srgb(lin);
        p[0] = srgb.encode(sr, 255);
        p[1] = srgb.encode(sg, 255);
        p[2] = srgb.encode(sb, 255);
    }
}

/// Converts straight-alpha Display P3 RGBA8 pixels in place to clamped sRGB RGBA8 (for sRGB-only
/// callers such as `png_rgba8` on `cICP`-tagged Display P3 PNGs and `Pixels::to_rgba` /
/// `Pixels::with_copy_pixels` on Display P3 `Pixels` buffers).
pub(super) fn convert_straight_p3_to_srgb(rgba: &mut [u8]) {
    convert_straight_gamut_to_srgb(rgba, rune_core::color::linear_p3_to_srgb);
}

/// Converts straight-alpha BT.2020 RGBA8 pixels in place to clamped sRGB RGBA8.
pub(super) fn convert_straight_bt2020_to_srgb(rgba: &mut [u8]) {
    convert_straight_gamut_to_srgb(rgba, rune_core::color::linear_bt2020_to_srgb);
}

pub(super) fn byte(v: f32) -> u8 { (v.clamp(0.0, 1.0) * 255.0).round() as u8 }

#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(feature = "png")), allow(dead_code))]
#[inline(always)]
pub(super) fn srgb_decode_f64(b: u8) -> f64 { f64::from(SRGB.decode[b as usize]) }

#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown", not(feature = "png")), allow(dead_code))]
#[inline(always)]
pub(super) fn srgb_encode_f64(v: f64, a: u8) -> u8 { SRGB.encode(v as f32, a) }

#[cfg(test)]
pub(super) fn srgb_encode_u16(v: u16, a: u8) -> u8 { SRGB.encode_u16(v, a) }

#[cfg(test)]
pub(super) fn srgb_decode_u16(b: u8) -> u16 { SRGB.decode_u16[b as usize] }

/// sRGB transfer tables, so mip generation runs no `powf` per pixel.
struct Srgb {
    /// Linear light of each sRGB byte in `[0.0, 1.0]`.
    decode: [f32; 256],
    /// `up[k]`: the linear value at and above which the sRGB encoding rounds past byte `k`.
    up: [f32; 256],
    /// The byte at the low edge of each 1/`STEPS` of linear light. The curve's steepest
    /// slope (12.92) crosses under one byte per step, so one `up` comparison finishes it.
    coarse: [u8; STEPS + 1],
    /// Linear light of each sRGB byte quantized to `0..=65535`.
    decode_u16: [u16; 256],
    /// `up_u16[k]`: the smallest `u16` linear value whose sRGB encoding rounds past byte `k`.
    up_u16: [u16; 256],
    /// The byte at the low edge of each 16-wide `u16` bin `(v >> 4)`, capped at 254 so
    /// `b + u8::from(v >= up_u16[b])` reaches 255 without overflowing `u8`.
    coarse_u16: [u8; STEPS],
}
const STEPS: usize = 4096;
static SRGB: std::sync::LazyLock<Srgb> = std::sync::LazyLock::new(|| {
    let decode: [f32; 256] = std::array::from_fn(|i| rune_core::color::srgb_decode(i as f32 / 255.0));
    let mut up: [f32; 256] = std::array::from_fn(|k| rune_core::color::srgb_decode((k as f32 + 0.5) / 255.0));
    up[255] = f32::INFINITY;
    let decode_u16: [u16; 256] = std::array::from_fn(|i| (decode[i] * 65535.0).round() as u16);
    let mut up_u16 = [u16::MAX; 256];
    for k in 0..255usize {
        let mut t = (up[k] * 65535.0).floor().clamp(0.0, 65535.0) as u32;
        while t < 65535 && byte(rune_core::color::srgb_encode(t as f32 / 65535.0)) <= k as u8 {
            t += 1;
        }
        up_u16[k] = t as u16;
    }
    let coarse_u16: [u8; STEPS] = std::array::from_fn(|bin| {
        let low = (bin as u16) << 4;
        (up_u16.partition_point(|&t| t <= low) as u8).min(254)
    });
    Srgb {
        coarse: std::array::from_fn(|i| up.partition_point(|&t| t <= i as f32 / STEPS as f32) as u8),
        decode,
        up,
        decode_u16,
        up_u16,
        coarse_u16,
    }
});
impl Srgb {
    /// The sRGB byte of premultiplied linear `v`, capped by its quantized alpha `a` so a pixel
    /// whose alpha rounded to zero emits no light.
    fn encode(&self, v: f32, a: u8) -> u8 {
        let v = v.clamp(0.0, a as f32 / 255.0);
        let b = self.coarse[(v * STEPS as f32) as usize];
        b + u8::from(v >= self.up[b as usize])
    }

    /// The sRGB byte of opaque linear `v` (`0..=65535`), using pure integer bit-shift + LUT.
    #[inline(always)]
    fn encode_u16_opaque(&self, v: u16) -> u8 {
        let b = self.coarse_u16[(v >> 4) as usize];
        b + u8::from(v >= self.up_u16[b as usize])
    }

    /// The sRGB byte of premultiplied linear `v` (`0..=65535`), capped by its quantized alpha `a`
    /// (`a * 257` maps `0..=255` onto `0..=65535` identically to `a / 255.0`).
    #[inline(always)]
    fn encode_u16(&self, v: u16, a: u8) -> u8 {
        self.encode_u16_opaque(v.min(u16::from(a) * 257))
    }
}
