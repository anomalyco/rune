//! Chroma upsampling (triangle/fancy and nearest-neighbor) and integer fixed-point color
//! conversion (`YCbCr`, `Gray`, `Rgb`, `Cmyk`, `Ycck` -> `RGBA8`, `RGB8`, or raw).

use alloc::vec::Vec;

use crate::info::ColorSpace;

/// Chroma upsampling filter applied when a component has smaller sampling factors than the frame
/// maximum `(max_h, max_v)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UpsampleFilter {
    /// Separable triangle (bilinear) filter matching libjpeg-turbo's fancy upsampling (`3:1` for
    /// 4:2:2 / 4:4:0, `9:3:3:1` for 4:2:0, and half-pixel-centered bilinear for general ratios).
    #[default]
    Triangle,
    /// Box (nearest-neighbor) sample replication.
    Nearest,
}

/// Requested pixel layout for output conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OutputFormat {
    Rgba8,
    Rgb8,
    Raw,
}

impl OutputFormat {
    #[inline]
    pub(crate) const fn channels(self, color_space: ColorSpace) -> usize {
        match self {
            Self::Rgba8 => 4,
            Self::Rgb8 => 3,
            Self::Raw => color_space.channels(),
        }
    }
}

/// Exact rounded `round(a * b / 255.0)` for all `256 * 256` pairs.
#[inline]
pub(crate) const fn mul_div_255(a: u8, b: u8) -> u8 {
    let t = (a as u32) * (b as u32) + 128;
    ((t + (t >> 8)) >> 8) as u8
}

#[inline]
const fn clamp_u8(v: i32) -> u8 {
    if v <= 0 {
        0
    } else if v >= 255 {
        255
    } else {
        v as u8
    }
}

/// Converts one ITU-R BT.601 / JFIF `YCbCr` pixel to `(R, G, B)` using libjpeg's 16-bit
/// fixed-point constants.
#[inline]
pub(crate) const fn ycbcr_to_rgb(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let y = y as i32;
    let cb = (cb as i32) - 128;
    let cr = (cr as i32) - 128;
    let r = y + ((91_881 * cr + 32_768) >> 16);
    let g = y + ((-22_554 * cb - 46_802 * cr + 32_768) >> 16);
    let b = y + ((116_130 * cb + 32_768) >> 16);
    [clamp_u8(r), clamp_u8(g), clamp_u8(b)]
}

/// Tile width in pixels for stack-buffered sequential row appends (`64 * 4 = 256` bytes).
pub(crate) const ROW_TILE_PIXELS: usize = 64;

#[inline]
fn convert_ycbcr_rgb8(py: &[u8], pcb: &[u8], pcr: &[u8], dst: &mut [u8]) {
    for (((px, &y), &cb), &cr) in dst.chunks_exact_mut(3).zip(py).zip(pcb).zip(pcr) {
        let [r, g, b] = ycbcr_to_rgb(y, cb, cr);
        px[0] = r;
        px[1] = g;
        px[2] = b;
    }
}

#[inline]
fn convert_ycbcr_rgba8(py: &[u8], pcb: &[u8], pcr: &[u8], dst: &mut [u8]) {
    for (((px, &y), &cb), &cr) in dst.chunks_exact_mut(4).zip(py).zip(pcb).zip(pcr) {
        let [r, g, b] = ycbcr_to_rgb(y, cb, cr);
        px[0] = r;
        px[1] = g;
        px[2] = b;
        px[3] = 255;
    }
}

/// Converts upsampled planar component rows for one scanline of width `w` and appends the packed
/// bytes directly to `out` via a reusable stack tile, avoiding pre-zeroing of the output `Vec`.
pub(crate) fn append_row(
    color_space: ColorSpace,
    format: OutputFormat,
    planes: &[&[u8]; 4],
    w: usize,
    tile: &mut [u8; ROW_TILE_PIXELS * 4],
    out: &mut Vec<u8>,
) {
    match (color_space, format) {
        (ColorSpace::Gray, OutputFormat::Raw) => {
            out.extend_from_slice(&planes[0][..w]);
        }
        (ColorSpace::YCbCr, OutputFormat::Rgba8) => {
            let (py, pcb, pcr) = (&planes[0][..w], &planes[1][..w], &planes[2][..w]);
            for ((cy, ccb), ccr) in py
                .chunks(ROW_TILE_PIXELS)
                .zip(pcb.chunks(ROW_TILE_PIXELS))
                .zip(pcr.chunks(ROW_TILE_PIXELS))
            {
                let bytes = cy.len() * 4;
                convert_ycbcr_rgba8(cy, ccb, ccr, &mut tile[..bytes]);
                out.extend_from_slice(&tile[..bytes]);
            }
        }
        (ColorSpace::YCbCr, OutputFormat::Rgb8) => {
            let (py, pcb, pcr) = (&planes[0][..w], &planes[1][..w], &planes[2][..w]);
            for ((cy, ccb), ccr) in py
                .chunks(ROW_TILE_PIXELS)
                .zip(pcb.chunks(ROW_TILE_PIXELS))
                .zip(pcr.chunks(ROW_TILE_PIXELS))
            {
                let bytes = cy.len() * 3;
                convert_ycbcr_rgb8(cy, ccb, ccr, &mut tile[..bytes]);
                out.extend_from_slice(&tile[..bytes]);
            }
        }
        _ => {
            let bpp = format.channels(color_space);
            let active = color_space.channels();
            let mut x = 0usize;
            while x < w {
                let n = (w - x).min(ROW_TILE_PIXELS);
                let mut sub: [&[u8]; 4] = [&[]; 4];
                for i in 0..active {
                    sub[i] = &planes[i][x..x + n];
                }
                let bytes = n * bpp;
                convert_row(color_space, format, &sub, n, &mut tile[..bytes]);
                out.extend_from_slice(&tile[..bytes]);
                x += n;
            }
        }
    }
}

/// Converts upsampled planar component rows for one scanline of width `w` into `dst`.
///
/// For `OutputFormat::Raw`:
/// - `Gray` writes `[Y]`
/// - `Rgb` writes `[R, G, B]`
/// - `YCbCr` writes `[Y, Cb, Cr]`
/// - `Cmyk` writes `[C, M, Y, K]` (Adobe inverted convention)
/// - `Ycck` writes `[C, M, Y, K]` (converted to Adobe inverted CMYK via `255 - ycbcr_to_rgb`)
pub(crate) fn convert_row(
    color_space: ColorSpace,
    format: OutputFormat,
    planes: &[&[u8]; 4],
    w: usize,
    dst: &mut [u8],
) {
    match (color_space, format) {
        (ColorSpace::Gray, OutputFormat::Raw) => {
            dst[..w].copy_from_slice(&planes[0][..w]);
        }
        (ColorSpace::Gray, OutputFormat::Rgb8) => {
            let y_row = &planes[0][..w];
            for (px, &y) in dst.chunks_exact_mut(3).zip(y_row) {
                px[0] = y;
                px[1] = y;
                px[2] = y;
            }
        }
        (ColorSpace::Gray, OutputFormat::Rgba8) => {
            let y_row = &planes[0][..w];
            for (px, &y) in dst.chunks_exact_mut(4).zip(y_row) {
                px[0] = y;
                px[1] = y;
                px[2] = y;
                px[3] = 255;
            }
        }
        (ColorSpace::Rgb, OutputFormat::Rgb8 | OutputFormat::Raw)
        | (ColorSpace::YCbCr, OutputFormat::Raw) => {
            let (p0, p1, p2) = (&planes[0][..w], &planes[1][..w], &planes[2][..w]);
            for i in 0..w {
                let o = i * 3;
                dst[o] = p0[i];
                dst[o + 1] = p1[i];
                dst[o + 2] = p2[i];
            }
        }
        (ColorSpace::Rgb, OutputFormat::Rgba8) => {
            let (p0, p1, p2) = (&planes[0][..w], &planes[1][..w], &planes[2][..w]);
            for i in 0..w {
                let o = i * 4;
                dst[o] = p0[i];
                dst[o + 1] = p1[i];
                dst[o + 2] = p2[i];
                dst[o + 3] = 255;
            }
        }
        (ColorSpace::YCbCr, OutputFormat::Rgb8) => {
            convert_ycbcr_rgb8(
                &planes[0][..w],
                &planes[1][..w],
                &planes[2][..w],
                &mut dst[..w * 3],
            );
        }
        (ColorSpace::YCbCr, OutputFormat::Rgba8) => {
            convert_ycbcr_rgba8(
                &planes[0][..w],
                &planes[1][..w],
                &planes[2][..w],
                &mut dst[..w * 4],
            );
        }
        (ColorSpace::Cmyk, OutputFormat::Raw) => {
            let (pc, pm, py, pk) =
                (&planes[0][..w], &planes[1][..w], &planes[2][..w], &planes[3][..w]);
            for i in 0..w {
                let o = i * 4;
                dst[o] = pc[i];
                dst[o + 1] = pm[i];
                dst[o + 2] = py[i];
                dst[o + 3] = pk[i];
            }
        }
        (ColorSpace::Cmyk, OutputFormat::Rgb8) => {
            let (pc, pm, py, pk) =
                (&planes[0][..w], &planes[1][..w], &planes[2][..w], &planes[3][..w]);
            for i in 0..w {
                let k = pk[i];
                let o = i * 3;
                dst[o] = mul_div_255(pc[i], k);
                dst[o + 1] = mul_div_255(pm[i], k);
                dst[o + 2] = mul_div_255(py[i], k);
            }
        }
        (ColorSpace::Cmyk, OutputFormat::Rgba8) => {
            let (pc, pm, py, pk) =
                (&planes[0][..w], &planes[1][..w], &planes[2][..w], &planes[3][..w]);
            for i in 0..w {
                let k = pk[i];
                let o = i * 4;
                dst[o] = mul_div_255(pc[i], k);
                dst[o + 1] = mul_div_255(pm[i], k);
                dst[o + 2] = mul_div_255(py[i], k);
                dst[o + 3] = 255;
            }
        }
        (ColorSpace::Ycck, OutputFormat::Raw) => {
            // Adobe YCCK -> inverted CMYK (matches libjpeg `ycck_cmyk_convert`).
            let (py, pcb, pcr, pk) =
                (&planes[0][..w], &planes[1][..w], &planes[2][..w], &planes[3][..w]);
            for i in 0..w {
                let [r, g, b] = ycbcr_to_rgb(py[i], pcb[i], pcr[i]);
                let o = i * 4;
                dst[o] = 255 - r;
                dst[o + 1] = 255 - g;
                dst[o + 2] = 255 - b;
                dst[o + 3] = pk[i];
            }
        }
        (ColorSpace::Ycck, OutputFormat::Rgb8) => {
            let (py, pcb, pcr, pk) =
                (&planes[0][..w], &planes[1][..w], &planes[2][..w], &planes[3][..w]);
            for i in 0..w {
                let [r, g, b] = ycbcr_to_rgb(py[i], pcb[i], pcr[i]);
                let k = pk[i];
                let o = i * 3;
                dst[o] = mul_div_255(255 - r, k);
                dst[o + 1] = mul_div_255(255 - g, k);
                dst[o + 2] = mul_div_255(255 - b, k);
            }
        }
        (ColorSpace::Ycck, OutputFormat::Rgba8) => {
            let (py, pcb, pcr, pk) =
                (&planes[0][..w], &planes[1][..w], &planes[2][..w], &planes[3][..w]);
            for i in 0..w {
                let [r, g, b] = ycbcr_to_rgb(py[i], pcb[i], pcr[i]);
                let k = pk[i];
                let o = i * 4;
                dst[o] = mul_div_255(255 - r, k);
                dst[o + 1] = mul_div_255(255 - g, k);
                dst[o + 2] = mul_div_255(255 - b, k);
                dst[o + 3] = 255;
            }
        }
    }
}

/// Upsamples one component row with integer sampling ratios `(ratio_x, ratio_y)` into `out[..w]`.
///
/// `cur` holds row `cy = (y / ratio_y).min(comp_h - 1)` and `near` holds the single vertically
/// adjacent row used when `filter == UpsampleFilter::Triangle` and `ratio_y > 1`.
pub(crate) fn upsample_row_integer(
    cur: &[u8],
    near: &[u8],
    comp_w: usize,
    w: usize,
    ratio_x: usize,
    ratio_y: usize,
    y: usize,
    filter: UpsampleFilter,
    out: &mut [u8],
) {
    match (filter, ratio_x, ratio_y) {
        (_, 1, 1) => out[..w].copy_from_slice(&cur[..w]),
        (UpsampleFilter::Nearest, 1, _) => out[..w].copy_from_slice(&cur[..w]),
        (UpsampleFilter::Nearest, 2, _) => upsample_h2_nearest(cur, comp_w, w, out),
        (UpsampleFilter::Nearest, rx, _) => upsample_hx_nearest(cur, comp_w, w, rx, out),
        (UpsampleFilter::Triangle, 2, 1) => upsample_h2v1_fancy(cur, comp_w, w, out),
        (UpsampleFilter::Triangle, 1, 2) => upsample_h1v2_fancy(cur, near, w, y & 1 == 1, out),
        (UpsampleFilter::Triangle, 2, 2) => upsample_h2v2_fancy(cur, near, comp_w, w, out),
        (UpsampleFilter::Triangle, rx, ry) => {
            upsample_integer_general_fancy(cur, near, comp_w, w, rx, ry, y, out);
        }
    }
}

/// Returns `(cy, near_cy)` in `0..comp_h` for vertical integer upsampling ratio `ratio_y`.
#[inline]
pub(crate) fn vertical_pair_integer(y: usize, ratio_y: usize, comp_h: usize) -> (usize, usize) {
    let last = comp_h - 1;
    let cy = (y / ratio_y).min(last);
    if ratio_y <= 1 {
        return (cy, cy);
    }
    let phase = y % ratio_y;
    let near = if phase * 2 < ratio_y { cy.saturating_sub(1) } else { (cy + 1).min(last) };
    (cy, near)
}

#[inline]
fn upsample_h2_nearest(cur: &[u8], comp_w: usize, w: usize, out: &mut [u8]) {
    let last = comp_w - 1;
    let mut i = 0usize;
    let pairs = w / 2;
    while i < pairs {
        let v = cur[i.min(last)];
        out[i * 2] = v;
        out[i * 2 + 1] = v;
        i += 1;
    }
    if w & 1 == 1 {
        out[w - 1] = cur[pairs.min(last)];
    }
}

fn upsample_hx_nearest(cur: &[u8], comp_w: usize, w: usize, rx: usize, out: &mut [u8]) {
    let last = comp_w - 1;
    for x in 0..w {
        out[x] = cur[(x / rx).min(last)];
    }
}

/// Matches libjpeg `h2v1_fancy_upsample` (`3:1` horizontal filter).
fn upsample_h2v1_fancy(cur: &[u8], comp_w: usize, w: usize, out: &mut [u8]) {
    if comp_w == 1 {
        out[..w].fill(cur[0]);
        return;
    }
    out[0] = cur[0];
    if w > 1 {
        out[1] = ((u32::from(cur[0]) * 3 + u32::from(cur[1]) + 2) >> 2) as u8;
    }
    for i in 1..(comp_w - 1) {
        let x = i * 2;
        if x >= w {
            return;
        }
        let c3 = u32::from(cur[i]) * 3;
        out[x] = ((c3 + u32::from(cur[i - 1]) + 1) >> 2) as u8;
        if x + 1 < w {
            out[x + 1] = ((c3 + u32::from(cur[i + 1]) + 2) >> 2) as u8;
        }
    }
    let last = comp_w - 1;
    let x = last * 2;
    if x < w {
        out[x] = ((u32::from(cur[last]) * 3 + u32::from(cur[last - 1]) + 1) >> 2) as u8;
    }
    if x + 1 < w {
        out[x + 1] = cur[last];
    }
}

/// `3:1` vertical filter for 4:4:0 (`1×2`).
fn upsample_h1v2_fancy(cur: &[u8], near: &[u8], w: usize, is_odd: bool, out: &mut [u8]) {
    let bias = if is_odd { 2u32 } else { 1u32 };
    for x in 0..w {
        out[x] = ((u32::from(cur[x]) * 3 + u32::from(near[x]) + bias) >> 2) as u8;
    }
}

/// Matches libjpeg `h2v2_fancy_upsample` (`9:3:3:1` separable triangle filter).
fn upsample_h2v2_fancy(cur: &[u8], near: &[u8], comp_w: usize, w: usize, out: &mut [u8]) {
    let v0 = u32::from(cur[0]) * 3 + u32::from(near[0]);
    if comp_w == 1 {
        let px = ((v0 * 4 + 8) >> 4) as u8;
        out[..w].fill(px);
        return;
    }
    let mut last_sum = v0;
    let mut this_sum = u32::from(cur[1]) * 3 + u32::from(near[1]);
    out[0] = ((v0 * 4 + 8) >> 4) as u8;
    if w > 1 {
        out[1] = ((v0 * 3 + this_sum + 7) >> 4) as u8;
    }
    for i in 1..(comp_w - 1) {
        let next_sum = u32::from(cur[i + 1]) * 3 + u32::from(near[i + 1]);
        let x = i * 2;
        if x >= w {
            return;
        }
        out[x] = ((this_sum * 3 + last_sum + 8) >> 4) as u8;
        if x + 1 < w {
            out[x + 1] = ((this_sum * 3 + next_sum + 7) >> 4) as u8;
        }
        last_sum = this_sum;
        this_sum = next_sum;
    }
    let x = (comp_w - 1) * 2;
    if x < w {
        out[x] = ((this_sum * 3 + last_sum + 8) >> 4) as u8;
    }
    if x + 1 < w {
        out[x + 1] = ((this_sum * 4 + 7) >> 4) as u8;
    }
}

/// Half-pixel-centered bilinear upsampling for arbitrary integer ratios `(rx, ry)` (`1..=4`).
fn upsample_integer_general_fancy(
    cur: &[u8],
    near: &[u8],
    comp_w: usize,
    w: usize,
    rx: usize,
    ry: usize,
    y: usize,
    out: &mut [u8],
) {
    let den_y = (2 * ry) as u32;
    let w_near = if ry <= 1 {
        0u32
    } else {
        let phase = (y % ry) as u32;
        (2 * phase + 1).abs_diff(ry as u32)
    };
    let w_cur = den_y - w_near;

    let v_sample = |ix: usize| -> u32 {
        u32::from(cur[ix]) * w_cur + u32::from(near[ix]) * w_near
    };

    let last_x = comp_w - 1;
    let den_x = (2 * rx) as i64;
    let denom = u64::from(den_y) * (den_x as u64);
    let half = denom / 2;
    for x in 0..w {
        let num = (2 * x as i64 + 1) - (rx as i64);
        let (x0, x1, fx) = if num <= 0 {
            (0usize, 0usize, 0u64)
        } else {
            let i0 = (num / den_x) as usize;
            let frac = (num % den_x) as u64;
            (i0.min(last_x), (i0 + 1).min(last_x), frac)
        };
        let wx0 = (den_x as u64) - fx;
        let acc = u64::from(v_sample(x0)) * wx0 + u64::from(v_sample(x1)) * fx;
        out[x] = ((acc + half) / denom) as u8;
    }
}

/// Computes the vertical source row pair `(y0, y1)` in `0..comp_h` and fractional blend weight
/// `fy` in `0..(2 * max_v)` for general-ratio resampling of output row `y`.
#[inline]
pub(crate) fn general_vertical_tap(
    y: usize,
    v_samp: usize,
    max_v: usize,
    comp_h: usize,
    filter: UpsampleFilter,
) -> (usize, usize, u64) {
    let last_y = comp_h - 1;
    if filter == UpsampleFilter::Nearest {
        let sy = (y * v_samp / max_v).min(last_y);
        return (sy, sy, 0);
    }
    let den_y = (2 * max_v) as i64;
    let num_y = (2 * y as i64 + 1) * (v_samp as i64) - (max_v as i64);
    if num_y <= 0 {
        (0, 0, 0)
    } else {
        let i0 = (num_y / den_y) as usize;
        (i0.min(last_y), (i0 + 1).min(last_y), (num_y % den_y) as u64)
    }
}

/// Samples one output row from two component rows `(r0, r1)` (`comp_w` active samples each,
/// selected by [`general_vertical_tap`]) with arbitrary non-dividing sampling factors relative to
/// `(max_h, max_v)`.
pub(crate) fn sample_general_row(
    r0: &[u8],
    r1: &[u8],
    fy: u64,
    comp_w: usize,
    h_samp: usize,
    max_h: usize,
    max_v: usize,
    w: usize,
    filter: UpsampleFilter,
    out: &mut [u8],
) {
    let last_x = comp_w - 1;
    if filter == UpsampleFilter::Nearest {
        for x in 0..w {
            out[x] = r0[(x * h_samp / max_h).min(last_x)];
        }
        return;
    }

    let den_x = (2 * max_h) as i64;
    let den_y = (2 * max_v) as u64;
    let wy0 = den_y - fy;
    let denom = (den_x as u64) * den_y;
    let half = denom / 2;

    for x in 0..w {
        let num_x = (2 * x as i64 + 1) * (h_samp as i64) - (max_h as i64);
        let (x0, x1, fx) = if num_x <= 0 {
            (0usize, 0usize, 0u64)
        } else {
            let i0 = (num_x / den_x) as usize;
            (i0.min(last_x), (i0 + 1).min(last_x), (num_x % den_x) as u64)
        };
        let wx0 = (den_x as u64) - fx;
        let top = u64::from(r0[x0]) * wx0 + u64::from(r0[x1]) * fx;
        let bot = u64::from(r1[x0]) * wx0 + u64::from(r1[x1]) * fx;
        out[x] = ((top * wy0 + bot * fy + half) / denom) as u8;
    }
}
