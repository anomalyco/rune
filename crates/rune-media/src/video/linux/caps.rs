//! GStreamer `video/x-raw` caps/format negotiation, colorimetry parsing, plane layout resolution,
//! and CPU frame unpacking into [`ByteFrame`].
//!
//! Pure Rust (zero `unsafe`) so format negotiation and frame packing tests run on every platform.

use crate::native_surface::{ByteFrame, ColorGamut, ColorInfo, Format, Matrix, Transfer};

/// Caps string requested on the video `appsink`.
///
/// Prefers `NV12` (zero CPU colour conversion for H.264/HEVC/VP9/AV1; Rune samples NV12 directly
/// on the GPU) and accepts `BGRA` / `RGBA` for RGB or alpha-bearing streams.
pub(super) const VIDEO_APPSINK_CAPS: &str = "video/x-raw,format=(string){NV12,BGRA,RGBA}";

/// Maximum accepted frame side when unpacking untrusted decoder caps, guarding against huge
/// allocations from malformed streams.
const MAX_VIDEO_DIM: u32 = 16_384;

/// Negotiated `video/x-raw` pixel format accepted by our `appsink`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GstPixelFormat {
    Nv12,
    Bgra,
    Rgba,
}

impl GstPixelFormat {
    /// Parses a GStreamer `video/x-raw` `format` string.
    pub(super) fn parse(name: &str) -> Option<Self> {
        match name {
            "NV12" => Some(Self::Nv12),
            "BGRA" => Some(Self::Bgra),
            "RGBA" => Some(Self::Rgba),
            _ => None,
        }
    }
}

/// Parsed video stream caps negotiated on the `appsink` pad.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct NegotiatedCaps {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) format: GstPixelFormat,
    pub(super) full_range: bool,
    pub(super) color: ColorInfo,
    pub(super) frame_duration: Option<f64>,
}

/// Parses a GStreamer `framerate` fraction (`num/den`) into nominal frame duration in seconds.
pub(super) fn parse_framerate(num: i32, den: i32) -> Option<f64> {
    if num <= 0 || den <= 0 {
        return None;
    }
    let dur = f64::from(den) / f64::from(num);
    (dur.is_finite() && dur > 0.0).then_some(dur)
}

/// Parses a GStreamer `colorimetry` caps string (either a named preset like `"bt709"` / `"bt601"`
/// / `"sRGB"` or a numeric `"<range>:<matrix>:<transfer>:<primaries>"` tuple) into `(full_range,
/// ColorInfo)`.
pub(super) fn parse_colorimetry(
    colorimetry: Option<&str>,
    format: GstPixelFormat,
) -> (bool, ColorInfo) {
    let default_yuv = (
        false,
        ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb },
    );
    let default_rgb = (true, ColorInfo::default());
    let fallback = match format {
        GstPixelFormat::Nv12 => default_yuv,
        GstPixelFormat::Bgra | GstPixelFormat::Rgba => default_rgb,
    };
    let Some(raw) = colorimetry.map(str::trim).filter(|s| !s.is_empty()) else {
        return fallback;
    };
    match raw {
        "bt601" => (
            false,
            ColorInfo { matrix: Matrix::Bt601, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb },
        ),
        "bt709" | "smpte240m" => (
            false,
            ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Bt709, gamut: ColorGamut::Srgb },
        ),
        "bt2020" | "bt2020-10" => (
            false,
            ColorInfo {
                matrix: Matrix::Bt2020,
                transfer: Transfer::Bt709,
                gamut: ColorGamut::Bt2020,
            },
        ),
        "sRGB" | "srgb" => (
            true,
            ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Srgb, gamut: ColorGamut::Srgb },
        ),
        _ => {
            let mut parts = raw.split(':');
            let (Some(r), Some(m), Some(t), Some(p), None) =
                (parts.next(), parts.next(), parts.next(), parts.next(), parts.next())
            else {
                return fallback;
            };
            let full_range = match r.parse::<u32>() {
                Ok(1) => true,  // GST_VIDEO_COLOR_RANGE_0_255
                Ok(2) => false, // GST_VIDEO_COLOR_RANGE_16_235
                _ => fallback.0,
            };
            let matrix = match m.parse::<u32>() {
                Ok(2 | 4) => Matrix::Bt601, // FCC / BT601
                Ok(1 | 3) => Matrix::Bt709, // RGB / BT709
                Ok(6) => Matrix::Bt2020,    // BT2020
                _ => fallback.1.matrix,
            };
            let transfer = match t.parse::<u32>() {
                Ok(1) => Transfer::Linear,               // GAMMA10
                Ok(5 | 11 | 13 | 15) => Transfer::Bt709, // BT709 / BT2020_12 / BT2020_10 / BT601
                Ok(6) => Transfer::Srgb,                 // SRGB
                Ok(14) => Transfer::Pq,                  // SMPTE2084
                Ok(16) => Transfer::Hlg,                 // ARIB_STD_B67
                _ => fallback.1.transfer,
            };
            let gamut = match p.parse::<u32>() {
                Ok(1) => ColorGamut::Srgb,            // BT709
                Ok(7) => ColorGamut::Bt2020,          // BT2020
                Ok(10..=12) => ColorGamut::DisplayP3, // SMPTE ST 428 / RP 431 / EG 432
                _ => fallback.1.gamut,
            };
            (full_range, ColorInfo { matrix, transfer, gamut })
        }
    }
}

/// Plane byte offset and row stride inside a mapped `GstBuffer`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct PlaneLayout {
    pub(super) offset: usize,
    pub(super) stride: usize,
}

/// Computes GStreamer's default contiguous plane layouts when a `GstBuffer` carries no
/// `GstVideoMeta`.
pub(super) fn default_plane_layouts(
    caps: &NegotiatedCaps,
    buf_len: usize,
) -> Result<([PlaneLayout; 2], usize), String> {
    let w = caps.width as usize;
    let h = caps.height as usize;
    match caps.format {
        GstPixelFormat::Bgra | GstPixelFormat::Rgba => {
            let stride = w.checked_mul(4).ok_or_else(|| "video stride overflow".to_owned())?;
            Ok(([PlaneLayout { offset: 0, stride }, PlaneLayout::default()], 1))
        }
        GstPixelFormat::Nv12 => {
            let uv_h = h.div_ceil(2);
            // GStreamer aligns default NV12 rows to 4 bytes and rounds Y height up to even.
            let aligned_stride = (w + 3) & !3;
            let aligned_y_h = (h + 1) & !1;
            let aligned_uv_off = aligned_stride
                .checked_mul(aligned_y_h)
                .ok_or_else(|| "NV12 plane offset overflow".to_owned())?;
            let aligned_total = aligned_uv_off
                .checked_add(
                    aligned_stride
                        .checked_mul(uv_h)
                        .ok_or_else(|| "NV12 chroma size overflow".to_owned())?,
                )
                .ok_or_else(|| "NV12 buffer size overflow".to_owned())?;
            if buf_len >= aligned_total {
                Ok((
                    [
                        PlaneLayout { offset: 0, stride: aligned_stride },
                        PlaneLayout { offset: aligned_uv_off, stride: aligned_stride },
                    ],
                    2,
                ))
            } else {
                // Fall back to tightly packed rows (no 4-byte padding).
                let tight_uv_off =
                    w.checked_mul(h).ok_or_else(|| "NV12 tight offset overflow".to_owned())?;
                Ok((
                    [
                        PlaneLayout { offset: 0, stride: w },
                        PlaneLayout { offset: tight_uv_off, stride: w },
                    ],
                    2,
                ))
            }
        }
    }
}

/// Unpacks a mapped GStreamer video buffer into a tightly packed [`ByteFrame`] ready for
/// [`NativeSurface::push_bytes`](crate::native_surface::NativeSurface::push_bytes).
///
/// Validates all dimensions, strides, and plane bounds strictly against `data.len()`.
pub(super) fn unpack_video_frame(
    caps: &NegotiatedCaps,
    data: &[u8],
    planes: &[PlaneLayout],
) -> Result<ByteFrame, String> {
    if caps.width == 0 || caps.height == 0 {
        return Err("decoded video frame has zero dimensions".into());
    }
    if caps.width > MAX_VIDEO_DIM || caps.height > MAX_VIDEO_DIM {
        return Err(frame_too_large(caps.width, caps.height));
    }
    let w = caps.width as usize;
    let h = caps.height as usize;

    match caps.format {
        GstPixelFormat::Bgra => {
            let p0 = planes.first().ok_or_else(|| "missing BGRA plane layout".to_owned())?;
            let row_bytes = w.checked_mul(4).ok_or_else(|| "BGRA row overflow".to_owned())?;
            let out = copy_plane_rows(data, p0, row_bytes, h)?;
            Ok(ByteFrame {
                width: caps.width,
                height: caps.height,
                format: Format::Bgra,
                color: caps.color,
                planes: [out, Vec::new()],
            })
        }
        GstPixelFormat::Rgba => {
            let p0 = planes.first().ok_or_else(|| "missing RGBA plane layout".to_owned())?;
            let row_bytes = w.checked_mul(4).ok_or_else(|| "RGBA row overflow".to_owned())?;
            let total =
                row_bytes.checked_mul(h).ok_or_else(|| "RGBA frame size overflow".to_owned())?;
            check_plane_bounds(data.len(), p0, row_bytes, h)?;
            let mut out = vec![0u8; total];
            for y in 0..h {
                let src = &data[p0.offset + y * p0.stride..p0.offset + y * p0.stride + row_bytes];
                let dst = &mut out[y * row_bytes..(y + 1) * row_bytes];
                for (s, d) in src.chunks_exact(4).zip(dst.chunks_exact_mut(4)) {
                    d[0] = s[2]; // B
                    d[1] = s[1]; // G
                    d[2] = s[0]; // R
                    d[3] = s[3]; // A
                }
            }
            Ok(ByteFrame {
                width: caps.width,
                height: caps.height,
                format: Format::Bgra,
                color: caps.color,
                planes: [out, Vec::new()],
            })
        }
        GstPixelFormat::Nv12 => {
            let p0 = planes.first().ok_or_else(|| "missing NV12 Y plane layout".to_owned())?;
            let p1 = planes.get(1).ok_or_else(|| "missing NV12 UV plane layout".to_owned())?;
            if (caps.width & 1) == 0 && (caps.height & 1) == 0 {
                let y_plane = copy_plane_rows(data, p0, w, h)?;
                let uv_plane = copy_plane_rows(data, p1, w, h / 2)?;
                let format = if caps.full_range { Format::Nv12Full } else { Format::Nv12Video };
                Ok(ByteFrame {
                    width: caps.width,
                    height: caps.height,
                    format,
                    color: caps.color,
                    planes: [y_plane, uv_plane],
                })
            } else {
                // `NativeSurface` requires even dimensions for biplanar NV12; convert odd-sized
                // frames to packed BGRA so playback still succeeds with exact dimensions.
                let uv_w = w.div_ceil(2) * 2;
                let uv_h = h.div_ceil(2);
                check_plane_bounds(data.len(), p0, w, h)?;
                check_plane_bounds(data.len(), p1, uv_w, uv_h)?;
                let bgra = odd_nv12_to_bgra(data, p0, p1, w, h, caps.full_range, caps.color.matrix);
                Ok(ByteFrame {
                    width: caps.width,
                    height: caps.height,
                    format: Format::Bgra,
                    color: ColorInfo {
                        matrix: Matrix::Bt709,
                        transfer: caps.color.transfer,
                        gamut: caps.color.gamut,
                    },
                    planes: [bgra, Vec::new()],
                })
            }
        }
    }
}

fn check_plane_bounds(
    buf_len: usize,
    plane: &PlaneLayout,
    row_bytes: usize,
    rows: usize,
) -> Result<(), String> {
    if rows == 0 {
        return Ok(());
    }
    if plane.stride < row_bytes {
        return Err(stride_too_small(plane.stride, row_bytes));
    }
    let last_row = (rows - 1)
        .checked_mul(plane.stride)
        .and_then(|s| s.checked_add(row_bytes))
        .and_then(|s| s.checked_add(plane.offset))
        .ok_or_else(|| "video plane bounds overflow".to_owned())?;
    if last_row > buf_len {
        return Err(buffer_too_small(last_row, buf_len));
    }
    Ok(())
}

// Per-frame error messages, formatted out of line so the unpack and bounds checks stay small.

#[cold]
#[inline(never)]
fn frame_too_large(width: u32, height: u32) -> String {
    format!("decoded video frame {width}x{height} exceeds limit")
}

#[cold]
#[inline(never)]
fn stride_too_small(stride: usize, row_bytes: usize) -> String {
    format!("video plane stride ({stride}) is smaller than row width ({row_bytes})")
}

#[cold]
#[inline(never)]
fn buffer_too_small(need: usize, mapped: usize) -> String {
    format!("video buffer too small: need {need} bytes, mapped {mapped} bytes")
}

fn copy_plane_rows(
    data: &[u8],
    plane: &PlaneLayout,
    row_bytes: usize,
    rows: usize,
) -> Result<Vec<u8>, String> {
    check_plane_bounds(data.len(), plane, row_bytes, rows)?;
    let total = row_bytes.checked_mul(rows).ok_or_else(|| "video plane size overflow".to_owned())?;
    if plane.stride == row_bytes {
        return Ok(data[plane.offset..plane.offset + total].to_vec());
    }
    let mut out = vec![0u8; total];
    for y in 0..rows {
        let src_start = plane.offset + y * plane.stride;
        let dst_start = y * row_bytes;
        out[dst_start..dst_start + row_bytes]
            .copy_from_slice(&data[src_start..src_start + row_bytes]);
    }
    Ok(out)
}

/// Converts an odd-dimension NV12 frame into packed BGRA, preserving the stream's transfer curve
/// and color gamut.
fn odd_nv12_to_bgra(
    data: &[u8],
    y_plane: &PlaneLayout,
    uv_plane: &PlaneLayout,
    w: usize,
    h: usize,
    full_range: bool,
    matrix: Matrix,
) -> Vec<u8> {
    let (kr, kb) = match matrix {
        Matrix::Bt601 => (0.299_f32, 0.114_f32),
        Matrix::Bt709 => (0.2126_f32, 0.0722_f32),
        Matrix::Bt2020 => (0.2627_f32, 0.0593_f32),
    };
    let kg = 1.0 - kr - kb;
    let r_v = 2.0 * (1.0 - kr);
    let b_u = 2.0 * (1.0 - kb);
    let g_u = -2.0 * kb * (1.0 - kb) / kg;
    let g_v = -2.0 * kr * (1.0 - kr) / kg;

    let mut out = vec![0u8; w * h * 4];
    for row in 0..h {
        let y_row = y_plane.offset + row * y_plane.stride;
        let uv_row = uv_plane.offset + (row / 2) * uv_plane.stride;
        for col in 0..w {
            let y_raw = f32::from(data[y_row + col]);
            let uv_idx = uv_row + (col / 2) * 2;
            let cb_raw = f32::from(data[uv_idx]);
            let cr_raw = f32::from(data[uv_idx + 1]);
            let (y, cb, cr) = if full_range {
                (y_raw / 255.0, (cb_raw - 128.0) / 255.0, (cr_raw - 128.0) / 255.0)
            } else {
                ((y_raw - 16.0) / 219.0, (cb_raw - 128.0) / 224.0, (cr_raw - 128.0) / 224.0)
            };
            let r = (y + r_v * cr).clamp(0.0, 1.0);
            let g = (y + g_u * cb + g_v * cr).clamp(0.0, 1.0);
            let b = (y + b_u * cb).clamp(0.0, 1.0);
            let dst = (row * w + col) * 4;
            out[dst] = (b * 255.0).round() as u8;
            out[dst + 1] = (g * 255.0).round() as u8;
            out[dst + 2] = (r * 255.0).round() as u8;
            out[dst + 3] = 255;
        }
    }
    out
}