//! Bounded raster image decoding to upright, center-cropped (`object-fit: cover`) square
//! straight-alpha sRGB RGBA8 pixels.

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::io::Cursor;

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
use crate::animated;
use crate::avif;
use crate::decode;
use crate::heif;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::icc;
use crate::jxl;
use crate::ktx2;
use crate::mips;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
use crate::scaled;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
use crate::MAX_SIDE;
use crate::{ColorGamut, ImageError, ImageLimits};

/// The pixel-budget refusal shared by cover validation and pre-scaling paths.
#[cold]
#[inline(never)]
fn over_budget() -> ImageError {
    ImageError("image exceeds pixel budget".into())
}

/// Decodes a raster image to an upright, center-cropped (`object-fit: cover`) `px × px` square
/// of straight-alpha clamped sRGB RGBA8 pixels (`px * px * 4` bytes), bounded by `limits`.
///
/// Mirrors [`crate::svg_rgba_cover`] for raster formats (PNG, APNG, JPEG, GIF, WebP, BMP, ICO,
/// ICNS, and enabled AVIF/JXL/EXR/HEIF codecs):
/// - Applies container orientation metadata (EXIF, PNG `eXIf`, WebP `EXIF`, AVIF `irot`/`imir`,
///   JXL/HEIF transforms) before center-cropping to the largest upright square.
/// - Composites only frame 0 of animated GIF, animated WebP, and APNG inputs without decoding
///   later frames or building a mip chain.
/// - Normalizes embedded RGB ICC profiles and preserved wide gamuts (`DisplayP3`, `Bt2020`) to
///   clamped sRGB.
/// - Preserves straight-alpha precision: exact `s == px` crops return without premultiplication
///   round-trips, `s > px` downsamples in linear-premultiplied light, and `s < px` upsamples
///   with linear-premultiplied bilinear filtering (zeroing RGB where interpolated alpha is 0).
/// - Rejects `px == 0`, outputs or sources exceeding `limits`, empty input, SVG/SVGZ documents
///   (use [`crate::svg_rgba_cover`]), and KTX2 block-compressed textures before allocating pixels.
pub fn raster_rgba_cover(
    bytes: &[u8],
    px: u32,
    limits: ImageLimits,
) -> Result<Vec<u8>, ImageError> {
    if px == 0 {
        return Err(ImageError("invalid raster cover size".into()));
    }
    if !limits.fits(px, px, 4) {
        return Err(over_budget());
    }
    if bytes.is_empty() {
        return Err(ImageError("empty image input".into()));
    }
    if decode::is_svg(bytes) {
        return Err(ImageError(
            "SVG images are not raster images; use `svg_rgba_cover`".into(),
        ));
    }
    if ktx2::is_ktx2(bytes) {
        return Err(ImageError(
            "KTX2 block-compressed textures are not supported by `raster_rgba_cover`".into(),
        ));
    }

    let limits = limits.with_first_frame_only(true).with_mips(false);
    let (w, h, rgba, gamut) = if avif::is_avif(bytes) {
        let (w, h, rgba) = avif::rgba_with_limits(bytes, limits.for_source_decode())?;
        (w, h, rgba, ColorGamut::Srgb)
    } else if jxl::is_jxl(bytes) {
        let (w, h, rgba) = jxl::rgba_with_limits(bytes, limits.for_source_decode())?;
        (w, h, rgba, ColorGamut::Srgb)
    } else if heif::is_heif(bytes) {
        heif::rgba_with_limits(bytes, limits.for_source_decode()).map_err(ImageError::from)?
    } else {
        decode_other_raster(bytes, px, limits)?
    };

    finish_cover(w, h, rgba, gamut, px, limits)
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
fn decode_other_raster(
    bytes: &[u8],
    px: u32,
    limits: ImageLimits,
) -> Result<decode::DecodedRgba, ImageError> {
    let bytes = if bytes.starts_with(b"icns") {
        decode::icns_png_with_limits(bytes, limits.for_source_decode())?
    } else {
        bytes
    };

    match animated::decode_first_frame_rgba(bytes, limits) {
        animated::AnimatedFirstFrame::Done(res) => return res,
        animated::AnimatedFirstFrame::NotAnimated => {}
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    if bytes.starts_with(&[0xff, 0xd8]) {
        match decode_jpeg_for_cover(bytes, px, limits) {
            scaled::ScaledDecodeOutcome::Decoded(res) => return res,
            scaled::ScaledDecodeOutcome::Cancelled => unreachable!(),
            scaled::ScaledDecodeOutcome::Fallback => {}
        }
    }

    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        match decode_png_for_cover(bytes, px, limits) {
            scaled::ScaledDecodeOutcome::Decoded(res) => return res,
            scaled::ScaledDecodeOutcome::Cancelled => unreachable!(),
            scaled::ScaledDecodeOutcome::Fallback => {}
        }
    }

    decode::decode_still_raster_image_crate(bytes, limits.for_source_decode(), None)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "png")))]
fn decode_other_raster(
    _bytes: &[u8],
    _px: u32,
    _limits: ImageLimits,
) -> Result<decode::DecodedRgba, ImageError> {
    Err(ImageError(
        "Rust raster decoding is disabled on wasm32 without the `png` feature".into(),
    ))
}

/// DCT pre-scaled JPEG decode preserving at least `px` pixels on the shorter side before EXIF
/// orientation and center-cropping.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn decode_jpeg_for_cover(
    bytes: &[u8],
    px: u32,
    limits: ImageLimits,
) -> scaled::ScaledDecodeOutcome {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    if decoder.read_info().is_err() {
        return scaled::ScaledDecodeOutcome::Fallback;
    }
    let Some(info) = decoder.info() else {
        return scaled::ScaledDecodeOutcome::Fallback;
    };
    let (src_w, src_h) = (u32::from(info.width), u32::from(info.height));
    if !limits.source_fits_dimensions(src_w, src_h) {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    if info.coding_process == jpeg_decoder::CodingProcess::Lossless
        || !matches!(
            info.pixel_format,
            jpeg_decoder::PixelFormat::RGB24 | jpeg_decoder::PixelFormat::L8
        )
    {
        return scaled::ScaledDecodeOutcome::Fallback;
    }
    let short = src_w.min(src_h);
    let Some(scale_eighths) = [1u32, 2, 4]
        .into_iter()
        .find(|&s| scaled::dct_scaled_side(short, s) >= px)
    else {
        return scaled::ScaledDecodeOutcome::Fallback;
    };

    let req_w = scaled::dct_scaled_side(src_w, scale_eighths).min(u32::from(u16::MAX)) as u16;
    let req_h = scaled::dct_scaled_side(src_h, scale_eighths).min(u32::from(u16::MAX)) as u16;
    let (dw, dh) = match decoder.scale(req_w, req_h) {
        Ok(dims) => (u32::from(dims.0), u32::from(dims.1)),
        Err(_) => return scaled::ScaledDecodeOutcome::Fallback,
    };
    if dw.min(dh) < px {
        return scaled::ScaledDecodeOutcome::Fallback;
    }

    let bpp = info.pixel_format.pixel_bytes() as u64;
    let Some(dct_bytes) = u64::from(dw).checked_mul(u64::from(dh)).and_then(|n| n.checked_mul(bpp))
    else {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    };
    let Some(rgba_bytes) = u64::from(dw).checked_mul(u64::from(dh)).and_then(|n| n.checked_mul(4))
    else {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    };
    let max_alloc = limits.max_source_alloc();
    if dct_bytes > max_alloc || rgba_bytes > max_alloc {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    if info.coding_process == jpeg_decoder::CodingProcess::DctProgressive {
        let coeff_bytes = u64::from(src_w)
            .checked_mul(u64::from(src_h))
            .and_then(|n| n.checked_mul(bpp))
            .and_then(|n| n.checked_mul(2));
        if coeff_bytes.is_none_or(|b| b > max_alloc) {
            return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
        }
    }

    let mut raw = match decoder.decode() {
        Ok(raw) => raw,
        Err(e) => return scaled::ScaledDecodeOutcome::Decoded(Err(ImageError(e.to_string()))),
    };
    let orientation = decoder
        .exif_data()
        .and_then(image::metadata::Orientation::from_exif_chunk)
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let icc = decoder.icc_profile();

    let expected_raw = (dw as usize)
        .checked_mul(dh as usize)
        .and_then(|n| n.checked_mul(bpp as usize));
    if expected_raw != Some(raw.len()) {
        return scaled::ScaledDecodeOutcome::Decoded(Err(ImageError(
            "JPEG decoded buffer length mismatch".into(),
        )));
    }
    let Ok(rgba_len) = usize::try_from(rgba_bytes) else {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    };
    let (rgba, gamut) = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => {
            let gamut = icc::apply_rgb(icc.as_deref(), None, &mut raw);
            let mut rgba = Vec::new();
            if rgba.try_reserve_exact(rgba_len).is_err() {
                return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
            }
            for p in raw.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[p[0], p[1], p[2], 255]);
            }
            (rgba, gamut)
        }
        jpeg_decoder::PixelFormat::L8 => {
            let Some(rgb_len) = (dw as usize).checked_mul(dh as usize).and_then(|n| n.checked_mul(3))
            else {
                return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
            };
            let mut rgb = Vec::new();
            if rgb.try_reserve_exact(rgb_len).is_err() {
                return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
            }
            for &g in &raw {
                rgb.extend_from_slice(&[g, g, g]);
            }
            drop(raw);
            let gamut = icc::apply_rgb(icc.as_deref(), None, &mut rgb);
            let mut rgba = Vec::new();
            if rgba.try_reserve_exact(rgba_len).is_err() {
                return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
            }
            for p in rgb.as_chunks::<3>().0 {
                rgba.extend_from_slice(&[p[0], p[1], p[2], 255]);
            }
            (rgba, gamut)
        }
        jpeg_decoder::PixelFormat::L16 | jpeg_decoder::PixelFormat::CMYK32 => unreachable!(),
    };

    match scaled::apply_orientation_rgba(dw, dh, rgba, orientation) {
        Ok((ow, oh, rgba)) => scaled::ScaledDecodeOutcome::Decoded(Ok((ow, oh, rgba, gamut))),
        Err(e) => scaled::ScaledDecodeOutcome::Decoded(Err(e)),
    }
}

/// Row-streamed pre-scaled decode for large non-interlaced 8-bit PNGs, keeping the shorter side at
/// least `px` pixels while staying within `limits.max_source_*` and applying post-IDAT `eXIf`.
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
fn decode_png_for_cover(
    bytes: &[u8],
    px: u32,
    limits: ImageLimits,
) -> scaled::ScaledDecodeOutcome {
    if bytes.len() < 24 || &bytes[12..16] != b"IHDR" {
        return scaled::ScaledDecodeOutcome::Fallback;
    }
    let dw = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
    let dh = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
    if dw == 0 || dh == 0 {
        return scaled::ScaledDecodeOutcome::Fallback;
    }
    if !limits.source_fits_dimensions(dw, dh) {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    let short = dw.min(dh);
    let long = dw.max(dh);
    if short <= px {
        return scaled::ScaledDecodeOutcome::Fallback;
    }
    if limits.source_fits_alloc(dw, dh, 4) && short < px.saturating_mul(2) {
        return scaled::ScaledDecodeOutcome::Fallback;
    }
    let cover_max_px = (u64::from(long) * u64::from(px)).div_ceil(u64::from(short));
    if cover_max_px > u64::from(MAX_SIDE) {
        return scaled::ScaledDecodeOutcome::Fallback;
    }
    let cover_max_px = cover_max_px as u32;
    let (nw, nh) = mips::scaled_dimensions(dw, dh, cover_max_px);
    if (nw, nh) == (dw, dh) || nw.min(nh) < px {
        return scaled::ScaledDecodeOutcome::Fallback;
    }
    scaled::decode_png_scaled(bytes, limits.for_source_decode(), cover_max_px, &|| true)
}

/// Center-crops upright `(w, h)` straight-alpha RGBA8 pixels to `s × s`, converts wide gamuts to
/// clamped sRGB in place, and resamples `s × s -> px × px` in linear-premultiplied light.
fn finish_cover(
    w: u32,
    h: u32,
    rgba: Vec<u8>,
    gamut: ColorGamut,
    px: u32,
    limits: ImageLimits,
) -> Result<Vec<u8>, ImageError> {
    let (s, mut crop) = center_crop_square(w, h, rgba)?;
    match gamut {
        ColorGamut::Srgb => {}
        ColorGamut::DisplayP3 => mips::convert_straight_p3_to_srgb(&mut crop),
        ColorGamut::Bt2020 => mips::convert_straight_bt2020_to_srgb(&mut crop),
    }
    if s == px {
        Ok(crop)
    } else if s > px {
        let (_w, _h, out) =
            mips::downsample_rgba_to_with_max_source(s, s, crop, px, px, limits.max_source_side())?;
        Ok(out)
    } else {
        upsample_rgba_bilinear(s, &crop, px)
    }
}

/// Center-crops straight-alpha RGBA8 `(w, h)` to `s × s` where `s = w.min(h)`. Zero-copy when
/// already square.
fn center_crop_square(w: u32, h: u32, rgba: Vec<u8>) -> Result<(u32, Vec<u8>), ImageError> {
    let expected = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4));
    if w == 0 || h == 0 || expected != Some(rgba.len()) {
        return Err(ImageError("RGBA image dimensions or byte length are invalid".into()));
    }
    if w == h {
        return Ok((w, rgba));
    }
    let s = w.min(h);
    let x0 = ((w - s) / 2) as usize;
    let y0 = ((h - s) / 2) as usize;
    let row_bytes = (s as usize) * 4;
    let src_stride = (w as usize) * 4;
    let out_bytes = row_bytes
        .checked_mul(s as usize)
        .ok_or_else(|| ImageError("cropped image buffer size overflow".into()))?;
    let mut out = Vec::new();
    out.try_reserve_exact(out_bytes).map_err(|_| over_budget())?;
    for y in 0..s as usize {
        let start = (y0 + y) * src_stride + x0 * 4;
        out.extend_from_slice(&rgba[start..start + row_bytes]);
    }
    Ok((s, out))
}

/// Bilinearly upsamples a straight-alpha sRGB `src_side × src_side` square to `dst_side × dst_side`
/// in linear-premultiplied light using pixel-center mapping, with an opaque fast path and zeroed
/// RGB whenever interpolated alpha rounds to 0.
fn upsample_rgba_bilinear(
    src_side: u32,
    src: &[u8],
    dst_side: u32,
) -> Result<Vec<u8>, ImageError> {
    let out_bytes = (dst_side as usize)
        .checked_mul(dst_side as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| ImageError("upsampled output buffer size overflow".into()))?;
    let mut out = Vec::new();
    out.try_reserve_exact(out_bytes).map_err(|_| over_budget())?;

    let s = src_side as usize;
    let sf = f64::from(src_side);
    let df = f64::from(dst_side);
    let max_c = f64::from(src_side - 1);
    let x_taps: Vec<(usize, usize, f64)> = (0..dst_side)
        .map(|x| {
            let gx = ((f64::from(x) + 0.5) * sf / df - 0.5).clamp(0.0, max_c);
            let x0 = gx.floor() as usize;
            let x1 = (x0 + 1).min(s - 1);
            (x0, x1, gx - x0 as f64)
        })
        .collect();

    let pixels = src.as_chunks::<4>().0;
    let dec = mips::srgb_decode_lut();

    for y in 0..dst_side {
        let gy = ((f64::from(y) + 0.5) * sf / df - 0.5).clamp(0.0, max_c);
        let y0 = gy.floor() as usize;
        let y1 = (y0 + 1).min(s - 1);
        let fy = gy - y0 as f64;
        let row0 = &pixels[y0 * s..(y0 + 1) * s];
        let row1 = &pixels[y1 * s..(y1 + 1) * s];

        for &(x0, x1, fx) in &x_taps {
            let p00 = row0[x0];
            let p10 = row0[x1];
            let p01 = row1[x0];
            let p11 = row1[x1];

            let w00 = (1.0 - fx) * (1.0 - fy);
            let w10 = fx * (1.0 - fy);
            let w01 = (1.0 - fx) * fy;
            let w11 = fx * fy;

            if p00[3] == 255 && p10[3] == 255 && p01[3] == 255 && p11[3] == 255 {
                let r = f64::from(dec[p00[0] as usize]) * w00
                    + f64::from(dec[p10[0] as usize]) * w10
                    + f64::from(dec[p01[0] as usize]) * w01
                    + f64::from(dec[p11[0] as usize]) * w11;
                let g = f64::from(dec[p00[1] as usize]) * w00
                    + f64::from(dec[p10[1] as usize]) * w10
                    + f64::from(dec[p01[1] as usize]) * w01
                    + f64::from(dec[p11[1] as usize]) * w11;
                let b = f64::from(dec[p00[2] as usize]) * w00
                    + f64::from(dec[p10[2] as usize]) * w10
                    + f64::from(dec[p01[2] as usize]) * w01
                    + f64::from(dec[p11[2] as usize]) * w11;
                out.extend_from_slice(&[
                    mips::srgb_encode_straight(r as f32),
                    mips::srgb_encode_straight(g as f32),
                    mips::srgb_encode_straight(b as f32),
                    255,
                ]);
            } else {
                let a00 = (f64::from(p00[3]) / 255.0) * w00;
                let a10 = (f64::from(p10[3]) / 255.0) * w10;
                let a01 = (f64::from(p01[3]) / 255.0) * w01;
                let a11 = (f64::from(p11[3]) / 255.0) * w11;
                let a_sum = a00 + a10 + a01 + a11;
                let a_byte = mips::byte(a_sum as f32);
                if a_byte == 0 || a_sum <= 0.0 {
                    out.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    let inv_a = 1.0 / a_sum;
                    let r = (f64::from(dec[p00[0] as usize]) * a00
                        + f64::from(dec[p10[0] as usize]) * a10
                        + f64::from(dec[p01[0] as usize]) * a01
                        + f64::from(dec[p11[0] as usize]) * a11)
                        * inv_a;
                    let g = (f64::from(dec[p00[1] as usize]) * a00
                        + f64::from(dec[p10[1] as usize]) * a10
                        + f64::from(dec[p01[1] as usize]) * a01
                        + f64::from(dec[p11[1] as usize]) * a11)
                        * inv_a;
                    let b = (f64::from(dec[p00[2] as usize]) * a00
                        + f64::from(dec[p10[2] as usize]) * a10
                        + f64::from(dec[p01[2] as usize]) * a01
                        + f64::from(dec[p11[2] as usize]) * a11)
                        * inv_a;
                    out.extend_from_slice(&[
                        mips::srgb_encode_straight(r as f32),
                        mips::srgb_encode_straight(g as f32),
                        mips::srgb_encode_straight(b as f32),
                        a_byte,
                    ]);
                }
            }
        }
    }

    Ok(out)
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[path = "cover_tests.rs"]
mod tests;