//! Pure-Rust `YUV_420_888` and `RGBA_8888` validation and colour-space conversion for Android
//! `MediaCodec` / `ImageReader` video frames.
//!
//! Enforces strict frame-dimension and buffer-bounds limits before allocating output pixels so
//! corrupt or malicious media headers cannot trigger OOM allocations or out-of-bounds reads.

use crate::native_surface::{ByteFrame, ColorGamut, ColorInfo, Format, Matrix, Transfer};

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

#[derive(Clone, Copy)]
struct YuvCoeffs {
    r_v: f32,
    g_u: f32,
    g_v: f32,
    b_u: f32,
}

impl YuvCoeffs {
    fn for_matrix(matrix: Matrix) -> Self {
        let (kr, kb) = match matrix {
            Matrix::Bt601 => (0.299_f32, 0.114_f32),
            Matrix::Bt709 => (0.2126_f32, 0.0722_f32),
            Matrix::Bt2020 => (0.2627_f32, 0.0593_f32),
        };
        let kg = 1.0 - kr - kb;
        Self {
            r_v: 2.0 * (1.0 - kr),
            b_u: 2.0 * (1.0 - kb),
            g_u: -2.0 * kb * (1.0 - kb) / kg,
            g_v: -2.0 * kr * (1.0 - kr) / kg,
        }
    }

    #[inline]
    fn to_rgb_u8(self, y_raw: u8, u_raw: u8, v_raw: u8, full_range: bool) -> [u8; 3] {
        let yf = f32::from(y_raw);
        let uf = f32::from(u_raw) - 128.0;
        let vf = f32::from(v_raw) - 128.0;
        let (y, cb, cr) = if full_range {
            (yf / 255.0, uf / 255.0, vf / 255.0)
        } else {
            ((yf - 16.0) / 219.0, uf / 224.0, vf / 224.0)
        };
        let r = (y + self.r_v * cr).clamp(0.0, 1.0);
        let g = (y + self.g_u * cb + self.g_v * cr).clamp(0.0, 1.0);
        let b = (y + self.b_u * cb).clamp(0.0, 1.0);
        [
            (r * 255.0).round() as u8,
            (g * 255.0).round() as u8,
            (b * 255.0).round() as u8,
        ]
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

struct PixelBatch {
    buf: [[u8; 4]; 64],
    len: usize,
}

impl PixelBatch {
    #[inline]
    fn new() -> Self {
        Self { buf: [[0; 4]; 64], len: 0 }
    }

    #[inline]
    fn push(&mut self, out: &mut Vec<u8>, px: [u8; 4]) {
        self.buf[self.len] = px;
        self.len += 1;
        if self.len == self.buf.len() {
            out.extend_from_slice(self.buf.as_flattened());
            self.len = 0;
        }
    }

    #[inline]
    fn flush(&mut self, out: &mut Vec<u8>) {
        if self.len > 0 {
            out.extend_from_slice(self.buf[..self.len].as_flattened());
            self.len = 0;
        }
    }
}

fn alloc_frame_out(len: usize) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    out.try_reserve_exact(len).map_err(|_| "decoded video frame allocation failed".to_owned())?;
    Ok(out)
}

fn convert_yuv420_888<const BGRA: bool>(planes: &Yuv420Planes<'_>) -> Result<Vec<u8>, String> {
    let (w, h) = validate_yuv420_planes(planes)?;
    let coeffs = YuvCoeffs::for_matrix(planes.matrix);
    let full = planes.full_range;
    let len = w * h * 4;
    let mut out = alloc_frame_out(len)?;
    let mut batch = PixelBatch::new();

    if planes.u_pixel_stride == 1 && planes.v_pixel_stride == 1 {
        // Planar I420 fast path: contiguous chroma samples per row.
        let uv_cols = w.div_ceil(2);
        for row in 0..h {
            let y_base = row * planes.y_row_stride;
            let u_base = (row / 2) * planes.u_row_stride;
            let v_base = (row / 2) * planes.v_row_stride;
            let y_row = &planes.y[y_base..y_base + w];
            let u_row = &planes.u[u_base..u_base + uv_cols];
            let v_row = &planes.v[v_base..v_base + uv_cols];

            for (col, &y_val) in y_row.iter().enumerate() {
                let c = col / 2;
                let [r, g, b] = coeffs.to_rgb_u8(y_val, u_row[c], v_row[c], full);
                batch.push(&mut out, if BGRA { [b, g, r, 255] } else { [r, g, b, 255] });
            }
        }
    } else {
        // Semi-planar NV12 / NV21 (`pixel_stride == 2`) and arbitrary strided vendor planes.
        let u_ps = planes.u_pixel_stride;
        let v_ps = planes.v_pixel_stride;
        for row in 0..h {
            let y_base = row * planes.y_row_stride;
            let u_base = (row / 2) * planes.u_row_stride;
            let v_base = (row / 2) * planes.v_row_stride;
            let y_row = &planes.y[y_base..y_base + w];

            for (col, &y_val) in y_row.iter().enumerate() {
                let c = col / 2;
                let u_val = planes.u[u_base + c * u_ps];
                let v_val = planes.v[v_base + c * v_ps];
                let [r, g, b] = coeffs.to_rgb_u8(y_val, u_val, v_val, full);
                batch.push(&mut out, if BGRA { [b, g, r, 255] } else { [r, g, b, 255] });
            }
        }
    }

    batch.flush(&mut out);
    debug_assert_eq!(out.len(), len);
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
    Ok(ByteFrame {
        width: planes.width,
        height: planes.height,
        format: Format::Bgra,
        color: ColorInfo { matrix: Matrix::Bt709, transfer: color.transfer, gamut: color.gamut },
        planes: [bgra, Vec::new()],
    })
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
    let (w, h) = validate_frame_dimensions(width, height)?;
    let row_bytes = w.checked_mul(4).ok_or_else(|| "RGBA row stride overflow".to_owned())?;
    if row_stride < row_bytes {
        return Err(plane_row_stride_too_small("RGBA", row_stride, row_bytes));
    }
    let needed = (h - 1)
        .checked_mul(row_stride)
        .and_then(|s| s.checked_add(row_bytes))
        .ok_or_else(|| "RGBA plane bounds overflow".to_owned())?;
    if needed > rgba.len() {
        return Err(plane_buffer_too_small("RGBA", needed, rgba.len()));
    }

    let len = row_bytes * h;
    let mut out = alloc_frame_out(len)?;
    let mut batch = PixelBatch::new();
    for row in 0..h {
        let src = &rgba[row * row_stride..row * row_stride + row_bytes];
        for s in src.chunks_exact(4) {
            batch.push(&mut out, [s[2], s[1], s[0], s[3]]);
        }
    }
    batch.flush(&mut out);
    debug_assert_eq!(out.len(), len);

    Ok(ByteFrame {
        width,
        height,
        format: Format::Bgra,
        color,
        planes: [out, Vec::new()],
    })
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