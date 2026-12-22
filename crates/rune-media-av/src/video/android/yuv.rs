//! Pure-Rust `YUV_420_888` and `RGBA_8888` validation and colour-space conversion for Android
//! `MediaCodec` / `ImageReader` video frames.
//!
//! Enforces strict frame-dimension and buffer-bounds limits before allocating output pixels so
//! corrupt or malicious media headers cannot trigger OOM allocations or out-of-bounds reads.

use crate::frame::plane_pool::{FramePoolKey, PlaneBufferPool, PooledByteFrame};
use crate::native_surface::{
    ByteFrame, ColorGamut, ColorInfo, Format, Matrix, PlaneRecycler, Transfer,
};
use std::sync::Arc;

/// Maximum accepted frame width or height in pixels, matching `native_surface` GPU limits.
pub(crate) const MAX_VIDEO_DIM: u32 = 16_384;

/// Maximum accepted total pixel count per frame (32 megapixels, e.g. 8192x4096), guarding
/// against pathological `16384x16384` (1 GiB RGBA) headers on mobile memory budgets.
pub(crate) const MAX_FRAME_PIXELS: u64 = 33_554_432;

/// Hard ceiling on packed 32-bit RGBA/BGRA output frame size in bytes (128 MiB).
pub(crate) const MAX_FRAME_BYTES: usize = (MAX_FRAME_PIXELS as usize) * 4;

/// Borrowed `YUV_420_888` plane slices and strides as reported by Android's `Image.Plane[0..3]`.
///
/// Covers planar I420 (`u_pixel_stride == 1 && v_pixel_stride == 1`), semi-planar NV12/NV21
/// (`pixel_stride == 2` over interleaved UV/VU buffers), and arbitrary vendor padding strides.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Yuv420Planes<'a> {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) y: &'a [u8],
    pub(crate) y_row_stride: usize,
    pub(crate) u: &'a [u8],
    pub(crate) u_row_stride: usize,
    pub(crate) u_pixel_stride: usize,
    pub(crate) v: &'a [u8],
    pub(crate) v_row_stride: usize,
    pub(crate) v_pixel_stride: usize,
    pub(crate) full_range: bool,
    pub(crate) matrix: Matrix,
}

/// Validates frame dimensions against zero, per-axis, pixel-count, and byte-size caps.
pub fn validate_frame_dimensions(width: u32, height: u32) -> Result<(usize, usize), String> {
    if width == 0 || height == 0 {
        return Err("decoded video frame has zero dimensions".into());
    }
    if width > MAX_VIDEO_DIM || height > MAX_VIDEO_DIM {
        return Err(frame_dim_limit_error(width, height));
    }
    let pixels = u64::from(width) * u64::from(height);
    if pixels > MAX_FRAME_PIXELS {
        return Err(frame_pixels_limit_error(width, height, pixels));
    }
    let w = usize::try_from(width).map_err(|_| frame_dim_limit_error(width, height))?;
    let h = usize::try_from(height).map_err(|_| frame_dim_limit_error(width, height))?;
    w.checked_mul(h)
        .and_then(|n| n.checked_mul(4))
        .filter(|&b| b > 0 && b <= MAX_FRAME_BYTES)
        .ok_or_else(|| frame_dim_limit_error(width, height))?;
    Ok((w, h))
}

/// Validates that a strided plane buffer covers every `(row, col)` sample in `0..rows` x `0..cols`.
pub fn check_plane_bounds(
    plane_name: &'static str,
    buf_len: usize,
    cols: usize,
    rows: usize,
    row_stride: usize,
    pixel_stride: usize,
) -> Result<(), String> {
    if cols == 0 || rows == 0 {
        return Ok(());
    }
    if pixel_stride == 0 {
        return Err(plane_stride_error(plane_name, "pixel stride is zero"));
    }
    let min_row_span = (cols - 1)
        .checked_mul(pixel_stride)
        .and_then(|s| s.checked_add(1))
        .ok_or_else(|| plane_stride_error(plane_name, "row span overflow"))?;
    if row_stride < min_row_span {
        return Err(plane_row_stride_too_small(plane_name, row_stride, min_row_span));
    }
    let needed = (rows - 1)
        .checked_mul(row_stride)
        .and_then(|s| s.checked_add(min_row_span))
        .ok_or_else(|| plane_stride_error(plane_name, "plane size overflow"))?;
    if needed > buf_len {
        return Err(plane_buffer_too_small(plane_name, needed, buf_len));
    }
    Ok(())
}

/// Maps Android `MediaFormat` color-standard / range / transfer integers into `(full_range,
/// ColorInfo)`.
///
/// Constants match `android.media.MediaFormat`:
/// - `COLOR_STANDARD_BT709 = 1`, `BT601_PAL = 2`, `BT601_NTSC = 4`, `BT2020 = 6`
/// - `COLOR_RANGE_FULL = 1`, `COLOR_RANGE_LIMITED = 2`
/// - `COLOR_TRANSFER_LINEAR = 1`, `SDR_VIDEO = 3`, `ST2084 = 6`, `HLG = 7`
pub fn color_info_from_media_format(
    color_standard: i32,
    color_range: i32,
    color_transfer: i32,
) -> (bool, ColorInfo) {
    let full_range = color_range == 1;
    let (matrix, gamut) = match color_standard {
        2 | 4 => (Matrix::Bt601, ColorGamut::Srgb),
        6 => (Matrix::Bt2020, ColorGamut::Bt2020),
        _ => (Matrix::Bt709, ColorGamut::Srgb),
    };
    let transfer = match color_transfer {
        1 => Transfer::Linear,
        6 => Transfer::Pq,
        7 => Transfer::Hlg,
        _ => Transfer::Bt709,
    };
    (full_range, ColorInfo { matrix, transfer, gamut })
}

/// Precomputed signed Q16.16 fixed-point Y'CbCr-to-RGB matrix coefficients.
///
/// Peak intermediate magnitude across all 6 `(Matrix, full_range)` entries is
/// `239 * 76_309 + 127 * 140_363 + 32_768 = 36_096_720`, well below `i32::MAX`.
#[derive(Clone, Copy)]
struct YuvCoeffs {
    y_offset: i32,
    y_scale: i32,
    r_cr: i32,
    g_cb: i32,
    g_cr: i32,
    b_cb: i32,
}

impl YuvCoeffs {
    const fn new(matrix: Matrix, full_range: bool) -> Self {
        match (matrix, full_range) {
            (Matrix::Bt601, false) => Self {
                y_offset: 16,
                y_scale: 76_309,
                r_cr: 104_597,
                g_cb: -25_675,
                g_cr: -53_279,
                b_cb: 132_201,
            },
            (Matrix::Bt601, true) => Self {
                y_offset: 0,
                y_scale: 65_536,
                r_cr: 91_881,
                g_cb: -22_553,
                g_cr: -46_802,
                b_cb: 116_130,
            },
            (Matrix::Bt709, false) => Self {
                y_offset: 16,
                y_scale: 76_309,
                r_cr: 117_489,
                g_cb: -13_975,
                g_cr: -34_925,
                b_cb: 138_438,
            },
            (Matrix::Bt709, true) => Self {
                y_offset: 0,
                y_scale: 65_536,
                r_cr: 103_206,
                g_cb: -12_276,
                g_cr: -30_679,
                b_cb: 121_609,
            },
            (Matrix::Bt2020, false) => Self {
                y_offset: 16,
                y_scale: 76_309,
                r_cr: 110_014,
                g_cb: -12_277,
                g_cr: -42_626,
                b_cb: 140_363,
            },
            (Matrix::Bt2020, true) => Self {
                y_offset: 0,
                y_scale: 65_536,
                r_cr: 96_639,
                g_cb: -10_784,
                g_cr: -37_444,
                b_cb: 123_299,
            },
        }
    }

    #[inline]
    fn chroma_terms(self, u_raw: u8, v_raw: u8) -> (i32, i32, i32) {
        let cb = i32::from(u_raw) - 128;
        let cr = i32::from(v_raw) - 128;
        (
            self.r_cr * cr + 32_768,
            self.g_cb * cb + self.g_cr * cr + 32_768,
            self.b_cb * cb + 32_768,
        )
    }

    #[inline]
    fn pixel<const BGRA: bool>(self, y_raw: u8, r_c: i32, g_c: i32, b_c: i32) -> [u8; 4] {
        let y = (i32::from(y_raw) - self.y_offset) * self.y_scale;
        let r = ((y + r_c) >> 16).clamp(0, 255) as u8;
        let g = ((y + g_c) >> 16).clamp(0, 255) as u8;
        let b = ((y + b_c) >> 16).clamp(0, 255) as u8;
        if BGRA { [b, g, r, 255] } else { [r, g, b, 255] }
    }

    #[inline]
    fn write_pair<const BGRA: bool>(
        self,
        y0: u8,
        y1: u8,
        u_raw: u8,
        v_raw: u8,
        dst_pair: &mut [u8],
    ) {
        let (r_c, g_c, b_c) = self.chroma_terms(u_raw, v_raw);
        dst_pair[..4].copy_from_slice(&self.pixel::<BGRA>(y0, r_c, g_c, b_c));
        dst_pair[4..8].copy_from_slice(&self.pixel::<BGRA>(y1, r_c, g_c, b_c));
    }
}

fn validate_yuv420_planes(planes: &Yuv420Planes<'_>) -> Result<(usize, usize), String> {
    let (w, h) = validate_frame_dimensions(planes.width, planes.height)?;
    let uv_w = w.div_ceil(2);
    let uv_h = h.div_ceil(2);
    check_plane_bounds("Y", planes.y.len(), w, h, planes.y_row_stride, 1)?;
    check_plane_bounds(
        "U",
        planes.u.len(),
        uv_w,
        uv_h,
        planes.u_row_stride,
        planes.u_pixel_stride,
    )?;
    check_plane_bounds(
        "V",
        planes.v.len(),
        uv_w,
        uv_h,
        planes.v_row_stride,
        planes.v_pixel_stride,
    )?;
    Ok((w, h))
}

fn alloc_frame_out(len: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    out.try_reserve_exact(len).map_err(|_| frame_alloc_error())?;
    out.resize(len, 0);
    Ok(out)
}

fn acquire_pooled_out(
    width: u32,
    height: u32,
    len: usize,
    pool: &PlaneBufferPool,
) -> Result<([Vec<u8>; 2], Arc<dyn PlaneRecycler>), String> {
    let key = FramePoolKey { width, height, format: Format::Bgra };
    let (mut planes, recycler) =
        pool.try_acquire(key, [len, 0]).map_err(|_| frame_alloc_error())?;
    debug_assert!(planes[0].capacity() >= len);
    // Recycled buffers retain their prior length, so `resize` is a no-op on steady-state reuse
    // and initializes freshly allocated buffers once before the full-frame overwrite.
    planes[0].resize(len, 0);
    Ok((planes, recycler))
}

#[inline]
fn yuv_bgra_byte_frame(
    width: u32,
    height: u32,
    color: ColorInfo,
    planes: [Vec<u8>; 2],
) -> ByteFrame {
    ByteFrame::new(
        width,
        height,
        Format::Bgra,
        ColorInfo { matrix: Matrix::Bt709, transfer: color.transfer, gamut: color.gamut },
        planes,
    )
}

fn write_yuv420_888_into<const BGRA: bool>(
    planes: &Yuv420Planes<'_>,
    w: usize,
    h: usize,
    out: &mut [u8],
) {
    let coeffs = YuvCoeffs::new(planes.matrix, planes.full_range);
    let row_bytes = w * 4;
    debug_assert_eq!(out.len(), row_bytes * h);
    let pairs = w / 2;
    let odd = w & 1 == 1;
    let uv_cols = pairs + usize::from(odd);

    if planes.u_pixel_stride == 1 && planes.v_pixel_stride == 1 {
        // Planar I420 fast path: contiguous chroma samples per row, shared across 2-pixel pairs.
        for (row, dst_row) in out.chunks_exact_mut(row_bytes).enumerate() {
            let y_base = row * planes.y_row_stride;
            let u_base = (row / 2) * planes.u_row_stride;
            let v_base = (row / 2) * planes.v_row_stride;
            let y_row = &planes.y[y_base..y_base + w];
            let u_row = &planes.u[u_base..u_base + uv_cols];
            let v_row = &planes.v[v_base..v_base + uv_cols];
            let mut dst_pairs = dst_row.chunks_exact_mut(8);
            for ((y_pair, dst_pair), (&u_val, &v_val)) in y_row
                .chunks_exact(2)
                .zip(&mut dst_pairs)
                .zip(u_row[..pairs].iter().zip(&v_row[..pairs]))
            {
                coeffs.write_pair::<BGRA>(y_pair[0], y_pair[1], u_val, v_val, dst_pair);
            }
            if odd {
                let (r_c, g_c, b_c) = coeffs.chroma_terms(u_row[pairs], v_row[pairs]);
                dst_pairs
                    .into_remainder()
                    .copy_from_slice(&coeffs.pixel::<BGRA>(y_row[w - 1], r_c, g_c, b_c));
            }
        }
    } else if planes.u_pixel_stride == 2 && planes.v_pixel_stride == 2 {
        // Semi-planar NV12 / NV21 fast path (`pixel_stride == 2`).
        let uv_span = (uv_cols - 1) * 2 + 1;
        for (row, dst_row) in out.chunks_exact_mut(row_bytes).enumerate() {
            let y_base = row * planes.y_row_stride;
            let u_base = (row / 2) * planes.u_row_stride;
            let v_base = (row / 2) * planes.v_row_stride;
            let y_row = &planes.y[y_base..y_base + w];
            let u_row = &planes.u[u_base..u_base + uv_span];
            let v_row = &planes.v[v_base..v_base + uv_span];
            let mut dst_pairs = dst_row.chunks_exact_mut(8);
            for (c, (y_pair, dst_pair)) in y_row.chunks_exact(2).zip(&mut dst_pairs).enumerate() {
                let off = c * 2;
                coeffs.write_pair::<BGRA>(y_pair[0], y_pair[1], u_row[off], v_row[off], dst_pair);
            }
            if odd {
                let off = pairs * 2;
                let (r_c, g_c, b_c) = coeffs.chroma_terms(u_row[off], v_row[off]);
                dst_pairs
                    .into_remainder()
                    .copy_from_slice(&coeffs.pixel::<BGRA>(y_row[w - 1], r_c, g_c, b_c));
            }
        }
    } else {
        // Arbitrary strided vendor planes.
        let u_ps = planes.u_pixel_stride;
        let v_ps = planes.v_pixel_stride;
        let u_span = (uv_cols - 1) * u_ps + 1;
        let v_span = (uv_cols - 1) * v_ps + 1;
        for (row, dst_row) in out.chunks_exact_mut(row_bytes).enumerate() {
            let y_base = row * planes.y_row_stride;
            let u_base = (row / 2) * planes.u_row_stride;
            let v_base = (row / 2) * planes.v_row_stride;
            let y_row = &planes.y[y_base..y_base + w];
            let u_row = &planes.u[u_base..u_base + u_span];
            let v_row = &planes.v[v_base..v_base + v_span];
            let mut dst_pairs = dst_row.chunks_exact_mut(8);
            for (c, (y_pair, dst_pair)) in y_row.chunks_exact(2).zip(&mut dst_pairs).enumerate() {
                coeffs.write_pair::<BGRA>(
                    y_pair[0],
                    y_pair[1],
                    u_row[c * u_ps],
                    v_row[c * v_ps],
                    dst_pair,
                );
            }
            if odd {
                let (r_c, g_c, b_c) =
                    coeffs.chroma_terms(u_row[pairs * u_ps], v_row[pairs * v_ps]);
                dst_pairs
                    .into_remainder()
                    .copy_from_slice(&coeffs.pixel::<BGRA>(y_row[w - 1], r_c, g_c, b_c));
            }
        }
    }
}

fn convert_yuv420_888<const BGRA: bool>(planes: &Yuv420Planes<'_>) -> Result<Vec<u8>, String> {
    let (w, h) = validate_yuv420_planes(planes)?;
    let mut out = alloc_frame_out(w * h * 4)?;
    write_yuv420_888_into::<BGRA>(planes, w, h, &mut out);
    Ok(out)
}

/// Converts Android `ImageFormat.YUV_420_888` planes (planar I420 or semi-planar NV12/NV21 with
/// arbitrary row and pixel strides) into tightly packed `RGBA8` bytes.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn yuv420_888_to_rgba8(planes: &Yuv420Planes<'_>) -> Result<Vec<u8>, String> {
    convert_yuv420_888::<false>(planes)
}

/// Converts Android `ImageFormat.YUV_420_888` planes directly into a tightly packed
/// [`ByteFrame`] (`Format::Bgra`) ready for `NativeSurface::push_bytes_oriented`.
pub(crate) fn yuv420_888_to_bgra_frame(
    planes: &Yuv420Planes<'_>,
    color: ColorInfo,
) -> Result<ByteFrame, String> {
    let bgra = convert_yuv420_888::<true>(planes)?;
    Ok(yuv_bgra_byte_frame(planes.width, planes.height, color, [bgra, Vec::new()]))
}

/// Converts Android `ImageFormat.YUV_420_888` planes into a tightly packed pooled `Format::Bgra`
/// frame backed by `pool`.
pub(crate) fn yuv420_888_to_bgra_pooled(
    planes: &Yuv420Planes<'_>,
    color: ColorInfo,
    pool: &PlaneBufferPool,
) -> Result<PooledByteFrame, String> {
    let (w, h) = validate_yuv420_planes(planes)?;
    let (mut out, recycler) = acquire_pooled_out(planes.width, planes.height, w * h * 4, pool)?;
    write_yuv420_888_into::<true>(planes, w, h, &mut out[0]);
    Ok(PooledByteFrame::new(yuv_bgra_byte_frame(planes.width, planes.height, color, out), recycler))
}

fn validate_rgba8_plane(
    width: u32,
    height: u32,
    rgba_len: usize,
    row_stride: usize,
) -> Result<(usize, usize), String> {
    let (w, h) = validate_frame_dimensions(width, height)?;
    let row_bytes = w.checked_mul(4).ok_or_else(|| "RGBA row stride overflow".to_owned())?;
    if row_stride < row_bytes {
        return Err(plane_row_stride_too_small("RGBA", row_stride, row_bytes));
    }
    let needed = (h - 1)
        .checked_mul(row_stride)
        .and_then(|s| s.checked_add(row_bytes))
        .ok_or_else(|| "RGBA plane bounds overflow".to_owned())?;
    if needed > rgba_len {
        return Err(plane_buffer_too_small("RGBA", needed, rgba_len));
    }
    Ok((row_bytes, row_bytes * h))
}

fn swizzle_rgba8_to_bgra(rgba: &[u8], row_stride: usize, row_bytes: usize, out: &mut [u8]) {
    for (row, dst_row) in out.chunks_exact_mut(row_bytes).enumerate() {
        let src_row = &rgba[row * row_stride..row * row_stride + row_bytes];
        for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
            d.copy_from_slice(&[s[2], s[1], s[0], s[3]]);
        }
    }
}

/// Validates and swizzles a strided `RGBA8` buffer into a tightly packed `Format::Bgra`
/// [`ByteFrame`].
pub(crate) fn rgba8_to_bgra_frame(
    width: u32,
    height: u32,
    rgba: &[u8],
    row_stride: usize,
    color: ColorInfo,
) -> Result<ByteFrame, String> {
    let (row_bytes, len) = validate_rgba8_plane(width, height, rgba.len(), row_stride)?;
    let mut out = alloc_frame_out(len)?;
    swizzle_rgba8_to_bgra(rgba, row_stride, row_bytes, &mut out);
    Ok(ByteFrame::new(width, height, Format::Bgra, color, [out, Vec::new()]))
}

/// Validates and swizzles a strided `RGBA8` buffer into a tightly packed pooled `Format::Bgra`
/// frame backed by `pool`.
pub(crate) fn rgba8_to_bgra_pooled(
    width: u32,
    height: u32,
    rgba: &[u8],
    row_stride: usize,
    color: ColorInfo,
    pool: &PlaneBufferPool,
) -> Result<PooledByteFrame, String> {
    let (row_bytes, len) = validate_rgba8_plane(width, height, rgba.len(), row_stride)?;
    let (mut out, recycler) = acquire_pooled_out(width, height, len, pool)?;
    swizzle_rgba8_to_bgra(rgba, row_stride, row_bytes, &mut out[0]);
    Ok(PooledByteFrame::new(ByteFrame::new(width, height, Format::Bgra, color, out), recycler))
}

#[cold]
#[inline(never)]
fn frame_alloc_error() -> String {
    "decoded video frame allocation failed".to_owned()
}

#[cold]
#[inline(never)]
fn frame_dim_limit_error(width: u32, height: u32) -> String {
    format!("decoded video frame {width}x{height} exceeds max side {MAX_VIDEO_DIM}")
}

#[cold]
#[inline(never)]
fn frame_pixels_limit_error(width: u32, height: u32, pixels: u64) -> String {
    format!("decoded video frame {width}x{height} ({pixels} px) exceeds limit {MAX_FRAME_PIXELS}")
}

#[cold]
#[inline(never)]
fn plane_stride_error(plane: &'static str, detail: &'static str) -> String {
    format!("invalid {plane} plane layout: {detail}")
}

#[cold]
#[inline(never)]
fn plane_row_stride_too_small(plane: &'static str, stride: usize, need: usize) -> String {
    format!("{plane} plane row stride ({stride}) is smaller than minimum row span ({need})")
}

#[cold]
#[inline(never)]
fn plane_buffer_too_small(plane: &'static str, need: usize, actual: usize) -> String {
    format!("{plane} plane buffer too small: need {need} bytes, got {actual} bytes")
}

#[cfg(test)]
#[path = "yuv_tests.rs"]
mod yuv_tests;