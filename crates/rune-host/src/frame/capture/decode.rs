//! Pixel-format decoding and crop-rectangle math for frame readback ([`super`]).

use super::CaptureError;

/// Resolves an optional points `rect` (`[x, y, width, height]`) to whole device pixels
/// `[x, y, width, height]` clamped to `size`.
#[doc(hidden)] pub fn crop_rect(
    rect: Option<[f32; 4]>,
    scale: f32,
    size: (u32, u32),
) -> Result<[u32; 4], CaptureError> {
    if size.0 == 0 || size.1 == 0 {
        return Err(CaptureError::EmptyRect);
    }
    let Some([x, y, w, h]) = rect else {
        return Ok([0, 0, size.0, size.1]);
    };
    if !x.is_finite()
        || !y.is_finite()
        || !w.is_finite()
        || !h.is_finite()
        || !scale.is_finite()
        || scale <= 0.0
        || w <= 0.0
        || h <= 0.0
    {
        return Err(CaptureError::EmptyRect);
    }
    let max_w = size.0 as f32;
    let max_h = size.1 as f32;
    let x0 = (x * scale).floor().clamp(0.0, max_w) as u32;
    let y0 = (y * scale).floor().clamp(0.0, max_h) as u32;
    let x1 = ((x + w) * scale).ceil().clamp(0.0, max_w) as u32;
    let y1 = ((y + h) * scale).ceil().clamp(0.0, max_h) as u32;
    if x1 <= x0 || y1 <= y0 {
        return Err(CaptureError::EmptyRect);
    }
    Ok([x0, y0, x1 - x0, y1 - y0])
}

/// Zero bias of Apple's 10-bit extended-range XR10 channel encoding (`BGR10_XR` / `BGR10_XR_sRGB`).
#[doc(hidden)] pub const XR10_BIAS: f32 = 384.0;

/// Scale denominator of Apple's 10-bit extended-range XR10 channel encoding:
/// `encoded = (raw - 384) / 510`, covering `[-0.752941, 1.25098]` (up to `1.252941` at `1023`).
#[doc(hidden)] pub const XR10_SCALE: f32 = 510.0;

/// Decodes one 10-bit XR10 channel (`0..=1023`) to its extended-sRGB gamma-encoded float value.
#[inline]
#[doc(hidden)] pub fn decode_xr10_channel(raw_10bit: u32) -> f32 {
    ((raw_10bit & 0x3ff) as f32 - XR10_BIAS) / XR10_SCALE
}

/// Encodes an extended-sRGB float value into a 10-bit XR10 code (`0..=1023`), for unit tests.
#[cfg(any(test, feature = "test-hooks"))]
#[inline]
#[doc(hidden)] pub fn encode_xr10_channel(encoded: f32) -> u32 {
    (encoded * XR10_SCALE + XR10_BIAS).round().clamp(0.0, 1023.0) as u32
}

/// Bytes per pixel for formats Rune can decode during frame capture.
#[doc(hidden)] pub fn bytes_per_pixel(format: rune_gpu::TextureFormat) -> Option<u32> {
    match format {
        rune_gpu::TextureFormat::Rgba8Unorm
        | rune_gpu::TextureFormat::Rgba8UnormSrgb
        | rune_gpu::TextureFormat::Bgra8Unorm
        | rune_gpu::TextureFormat::Bgra8UnormSrgb
        | rune_gpu::TextureFormat::Rgb10a2Unorm => Some(4),
        rune_gpu::TextureFormat::Rgba16Float => Some(8),
        _ => None,
    }
}

fn row_slice(
    src: &[u8],
    row_bytes: usize,
    ry: u32,
    row: usize,
    x_off: usize,
    src_row_span: usize,
) -> Result<&[u8], CaptureError> {
    let start = (ry as usize)
        .checked_add(row)
        .and_then(|r| r.checked_mul(row_bytes))
        .and_then(|o| o.checked_add(x_off))
        .ok_or_else(|| CaptureError::Failed("capture row offset overflow".into()))?;
    start
        .checked_add(src_row_span)
        .and_then(|end| src.get(start..end))
        .ok_or_else(|| CaptureError::Failed("mapped readback buffer shorter than expected".into()))
}

fn checked_region_layout(
    region: [u32; 4],
    format: rune_gpu::TextureFormat,
) -> Result<(usize, usize, usize), CaptureError> {
    let bpp = bytes_per_pixel(format).ok_or(CaptureError::UnsupportedFormat)? as usize;
    let [rx, _, rw, rh] = region;
    if rw == 0 || rh == 0 {
        return Err(CaptureError::EmptyRect);
    }
    let pixel_count = (rw as usize)
        .checked_mul(rh as usize)
        .ok_or_else(|| CaptureError::Failed("capture buffer size overflow".into()))?;
    let src_row_span = (rw as usize)
        .checked_mul(bpp)
        .ok_or_else(|| CaptureError::Failed("capture row size overflow".into()))?;
    let x_off = (rx as usize)
        .checked_mul(bpp)
        .ok_or_else(|| CaptureError::Failed("capture offset overflow".into()))?;
    Ok((pixel_count, src_row_span, x_off))
}

fn checked_region_layout_bpp(
    region: [u32; 4],
    bpp: usize,
) -> Result<(usize, usize, usize), CaptureError> {
    let [rx, _, rw, rh] = region;
    if rw == 0 || rh == 0 {
        return Err(CaptureError::EmptyRect);
    }
    let pixel_count = (rw as usize)
        .checked_mul(rh as usize)
        .ok_or_else(|| CaptureError::Failed("capture buffer size overflow".into()))?;
    let src_row_span = (rw as usize)
        .checked_mul(bpp)
        .ok_or_else(|| CaptureError::Failed("capture row size overflow".into()))?;
    let x_off = (rx as usize)
        .checked_mul(bpp)
        .ok_or_else(|| CaptureError::Failed("capture offset overflow".into()))?;
    Ok((pixel_count, src_row_span, x_off))
}

/// Decodes `region` from an opaque 4-byte Metal `BGR10_XR` / `BGR10_XR_sRGB` readback buffer
/// (packed little-endian `B[0..10] | G[10..20] | R[20..30]`, extended-sRGB encoded) to tightly
/// packed straight sRGB RGBA8 bytes with opaque alpha (`255`).
#[doc(hidden)] pub fn decode_region_bgr10_xr_to_straight_rgba(
    src: &[u8],
    row_bytes: usize,
    region: [u32; 4],
) -> Result<Vec<u8>, CaptureError> {
    let (pixel_count, src_row_span, x_off) = checked_region_layout_bpp(region, 4)?;
    let [_, ry, _, rh] = region;
    let out_len = pixel_count
        .checked_mul(4)
        .filter(|&b| b <= isize::MAX as usize)
        .ok_or_else(|| CaptureError::Failed("capture buffer size overflow".into()))?;
    let mut out = Vec::with_capacity(out_len);
    for row in 0..rh as usize {
        let slice = row_slice(src, row_bytes, ry, row, x_off, src_row_span)?;
        for px in slice.as_chunks::<4>().0 {
            let v = u32::from_le_bytes(*px);
            let to_u8 = |ch: u32| (decode_xr10_channel(ch).clamp(0.0, 1.0) * 255.0).round() as u8;
            out.extend_from_slice(&[to_u8(v >> 20), to_u8(v >> 10), to_u8(v), 255]);
        }
    }
    Ok(out)
}

/// Decodes `region` from an opaque 4-byte Metal `BGR10_XR` / `BGR10_XR_sRGB` readback buffer
/// (packed little-endian `B[0..10] | G[10..20] | R[20..30]`, extended-sRGB encoded) to tightly
/// packed unclamped linear extended-sRGB `[r, g, b, 1.0]` pixels via sign-preserving
/// [`crate::color::extended_srgb_decode`].
#[doc(hidden)] pub fn decode_region_bgr10_xr_to_straight_linear(
    src: &[u8],
    row_bytes: usize,
    region: [u32; 4],
) -> Result<Vec<[f32; 4]>, CaptureError> {
    let (pixel_count, src_row_span, x_off) = checked_region_layout_bpp(region, 4)?;
    let [_, ry, _, rh] = region;
    if pixel_count
        .checked_mul(std::mem::size_of::<[f32; 4]>())
        .is_none_or(|b| b > isize::MAX as usize)
    {
        return Err(CaptureError::Failed("capture buffer size overflow".into()));
    }
    let mut out = Vec::with_capacity(pixel_count);
    for row in 0..rh as usize {
        let slice = row_slice(src, row_bytes, ry, row, x_off, src_row_span)?;
        for px in slice.as_chunks::<4>().0 {
            let v = u32::from_le_bytes(*px);
            let b = crate::color::extended_srgb_decode(decode_xr10_channel(v));
            let g = crate::color::extended_srgb_decode(decode_xr10_channel(v >> 10));
            let r = crate::color::extended_srgb_decode(decode_xr10_channel(v >> 20));
            out.push([r, g, b, 1.0]);
        }
    }
    Ok(out)
}

/// Extracts `region` (`[x, y, w, h]` in pixels, relative to `src`) from a premultiplied frame
/// buffer with stride `row_bytes` and pixel `format`, converting to tightly packed straight sRGB
/// RGBA8 (assuming linear light for `Rgba16Float`).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn decode_region_to_straight_rgba(
    src: &[u8],
    row_bytes: usize,
    region: [u32; 4],
    format: rune_gpu::TextureFormat,
) -> Result<Vec<u8>, CaptureError> {
    decode_region_to_straight_rgba_with(src, row_bytes, region, format, false)
}

/// Like `decode_region_to_straight_rgba`, interpreting `Rgba16Float` channels as gamma-encoded
/// extended sRGB (`srgb_blend == true`) instead of linear extended sRGB (`srgb_blend == false`).
#[doc(hidden)] pub fn decode_region_to_straight_rgba_with(
    src: &[u8],
    row_bytes: usize,
    region: [u32; 4],
    format: rune_gpu::TextureFormat,
    srgb_blend: bool,
) -> Result<Vec<u8>, CaptureError> {
    let (pixel_count, src_row_span, x_off) = checked_region_layout(region, format)?;
    let [_, ry, _, rh] = region;
    let out_len = pixel_count
        .checked_mul(4)
        .filter(|&b| b <= isize::MAX as usize)
        .ok_or_else(|| CaptureError::Failed("capture buffer size overflow".into()))?;

    let mut out = Vec::with_capacity(out_len);
    match format {
        rune_gpu::TextureFormat::Rgba8Unorm
        | rune_gpu::TextureFormat::Rgba8UnormSrgb
        | rune_gpu::TextureFormat::Bgra8Unorm
        | rune_gpu::TextureFormat::Bgra8UnormSrgb => {
            let bgra = matches!(format, rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Bgra8UnormSrgb);
            let srgb_target = format.is_srgb();
            for row in 0..rh as usize {
                out.extend_from_slice(row_slice(src, row_bytes, ry, row, x_off, src_row_span)?);
            }
            crate::render::surface_alpha::premul_to_straight_rgba(&mut out, bgra, srgb_target);
        }
        rune_gpu::TextureFormat::Rgba16Float => {
            for row in 0..rh as usize {
                let slice = row_slice(src, row_bytes, ry, row, x_off, src_row_span)?;
                for px in slice.as_chunks::<8>().0 {
                    let r = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[0], px[1]]));
                    let g = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[2], px[3]]));
                    let b = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[4], px[5]]));
                    let a = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[6], px[7]])).clamp(0.0, 1.0);
                    if a <= 0.0 || !a.is_finite() {
                        out.extend_from_slice(&[0, 0, 0, 0]);
                    } else {
                        let to_u8 = |v: f32| {
                            let straight = (v / a).clamp(0.0, 1.0);
                            let encoded = if srgb_blend {
                                straight
                            } else {
                                crate::color::srgb_encode(straight)
                            };
                            (encoded * 255.0).round().clamp(0.0, 255.0) as u8
                        };
                        out.extend_from_slice(&[to_u8(r), to_u8(g), to_u8(b), (a * 255.0).round() as u8]);
                    }
                }
            }
        }
        rune_gpu::TextureFormat::Rgb10a2Unorm => {
            for row in 0..rh as usize {
                let slice = row_slice(src, row_bytes, ry, row, x_off, src_row_span)?;
                for px in slice.as_chunks::<4>().0 {
                    let v = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
                    let r = (v & 0x3ff) as f32 / 1023.0;
                    let g = ((v >> 10) & 0x3ff) as f32 / 1023.0;
                    let b = ((v >> 20) & 0x3ff) as f32 / 1023.0;
                    let a = ((v >> 30) & 0x3) as f32 / 3.0;
                    if a <= 0.0 {
                        out.extend_from_slice(&[0, 0, 0, 0]);
                    } else {
                        let to_u8 = |c: f32| ((c / a).clamp(0.0, 1.0) * 255.0).round() as u8;
                        out.extend_from_slice(&[to_u8(r), to_u8(g), to_u8(b), (a * 255.0).round() as u8]);
                    }
                }
            }
        }
        _ => return Err(CaptureError::UnsupportedFormat),
    }
    Ok(out)
}

/// Extracts `region` (`[x, y, w, h]` in pixels, relative to `src`) from a premultiplied frame
/// buffer with stride `row_bytes` and pixel `format`, converting to tightly packed straight-alpha
/// linear extended-sRGB `[r, g, b, a]` pixels.
///
/// For `Rgba16Float`, RGB and alpha are unpremultiplied directly in `f32` without `[0.0, 1.0]`
/// clamping so wide-gamut (e.g. Display P3 channels `< 0.0` or `> 1.0`) and HDR values survive
/// intact; non-positive or non-finite alpha yields `[0.0; 4]`.
///
/// For SDR 8-bit and `Rgb10a2Unorm` formats, straight sRGB channels are decoded directly to linear
/// `f32` in `[0.0, 1.0]` without intermediate 8-bit quantization.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn decode_region_to_straight_linear(
    src: &[u8],
    row_bytes: usize,
    region: [u32; 4],
    format: rune_gpu::TextureFormat,
) -> Result<Vec<[f32; 4]>, CaptureError> {
    decode_region_to_straight_linear_with(src, row_bytes, region, format, false)
}

/// Like `decode_region_to_straight_linear`, decoding `Rgba16Float` pixels via sign-preserving
/// [`crate::color::extended_srgb_decode`] when `srgb_blend == true` (gamma-encoded `ExtendedSrgb`
/// surface) instead of treating them as already linear (`srgb_blend == false`).
#[doc(hidden)] pub fn decode_region_to_straight_linear_with(
    src: &[u8],
    row_bytes: usize,
    region: [u32; 4],
    format: rune_gpu::TextureFormat,
    srgb_blend: bool,
) -> Result<Vec<[f32; 4]>, CaptureError> {
    let (pixel_count, src_row_span, x_off) = checked_region_layout(region, format)?;
    let [_, ry, _, rh] = region;
    if pixel_count
        .checked_mul(std::mem::size_of::<[f32; 4]>())
        .is_none_or(|b| b > isize::MAX as usize)
    {
        return Err(CaptureError::Failed("capture buffer size overflow".into()));
    }

    let mut out = Vec::with_capacity(pixel_count);
    match format {
        rune_gpu::TextureFormat::Rgba8Unorm
        | rune_gpu::TextureFormat::Rgba8UnormSrgb
        | rune_gpu::TextureFormat::Bgra8Unorm
        | rune_gpu::TextureFormat::Bgra8UnormSrgb => {
            let bgra = matches!(format, rune_gpu::TextureFormat::Bgra8Unorm | rune_gpu::TextureFormat::Bgra8UnormSrgb);
            let srgb_target = format.is_srgb();
            for row in 0..rh as usize {
                let slice = row_slice(src, row_bytes, ry, row, x_off, src_row_span)?;
                for px in slice.as_chunks::<4>().0 {
                    let (r_b, g_b, b_b, a_b) =
                        if bgra { (px[2], px[1], px[0], px[3]) } else { (px[0], px[1], px[2], px[3]) };
                    if a_b == 0 {
                        out.push([0.0; 4]);
                    } else if srgb_target {
                        let a = f32::from(a_b) / 255.0;
                        let to_lin = |c: u8| {
                            let lin_premul = crate::color::srgb_decode(f32::from(c) / 255.0);
                            if a_b == 255 { lin_premul } else { (lin_premul / a).clamp(0.0, 1.0) }
                        };
                        out.push([to_lin(r_b), to_lin(g_b), to_lin(b_b), a]);
                    } else {
                        let a = f32::from(a_b) / 255.0;
                        let to_lin = |c: u8| {
                            let srgb = if a_b == 255 {
                                f32::from(c) / 255.0
                            } else {
                                (f32::from(c) / f32::from(a_b)).clamp(0.0, 1.0)
                            };
                            crate::color::srgb_decode(srgb)
                        };
                        out.push([to_lin(r_b), to_lin(g_b), to_lin(b_b), a]);
                    }
                }
            }
        }
        rune_gpu::TextureFormat::Rgba16Float => {
            for row in 0..rh as usize {
                let slice = row_slice(src, row_bytes, ry, row, x_off, src_row_span)?;
                for px in slice.as_chunks::<8>().0 {
                    let r = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[0], px[1]]));
                    let g = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[2], px[3]]));
                    let b = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[4], px[5]]));
                    let a = crate::render::f16_bits_to_f32(u16::from_le_bytes([px[6], px[7]]));
                    if a <= 0.0 || !a.is_finite() {
                        out.push([0.0; 4]);
                    } else {
                        let decode = |v: f32| {
                            let straight = if a == 1.0 { v } else { v / a };
                            if srgb_blend {
                                crate::color::extended_srgb_decode(straight)
                            } else {
                                straight
                            }
                        };
                        out.push([decode(r), decode(g), decode(b), a]);
                    }
                }
            }
        }
        rune_gpu::TextureFormat::Rgb10a2Unorm => {
            for row in 0..rh as usize {
                let slice = row_slice(src, row_bytes, ry, row, x_off, src_row_span)?;
                for px in slice.as_chunks::<4>().0 {
                    let v = u32::from_le_bytes([px[0], px[1], px[2], px[3]]);
                    let r = (v & 0x3ff) as f32 / 1023.0;
                    let g = ((v >> 10) & 0x3ff) as f32 / 1023.0;
                    let b = ((v >> 20) & 0x3ff) as f32 / 1023.0;
                    let a = ((v >> 30) & 0x3) as f32 / 3.0;
                    if a <= 0.0 {
                        out.push([0.0; 4]);
                    } else {
                        let to_lin = |c: f32| crate::color::srgb_decode((c / a).clamp(0.0, 1.0));
                        out.push([to_lin(r), to_lin(g), to_lin(b), a]);
                    }
                }
            }
        }
        _ => return Err(CaptureError::UnsupportedFormat),
    }
    Ok(out)
}
