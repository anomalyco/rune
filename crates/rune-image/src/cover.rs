#![forbid(unsafe_code)]
//! Bounded raster image decoding to upright, center-cropped (`object-fit: cover`) square
//! straight-alpha sRGB RGBA8 pixels.

#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp"))
))]
use crate::animated;
use crate::avif;
use crate::decode;
use crate::header::{bmff, jxl_probe};
use crate::heif;
#[cfg(feature = "png")]
use crate::icc;
use crate::jxl;
use crate::ktx2;
use crate::mips;
#[cfg(feature = "png")]
use crate::scaled;
use crate::{ColorGamut, ImageError, ImageLimits};

/// The pixel-budget refusal shared by cover validation and pre-scaling paths.
#[cold]
#[inline(never)]
fn over_budget() -> ImageError {
    ImageError("image exceeds pixel budget".into())
}

#[cfg(feature = "png")]
#[inline]
fn convert_rgb_gamut_to_srgb_in_place(gamut: ColorGamut, rgb: &mut [u8]) {
    match gamut {
        ColorGamut::Srgb => {}
        ColorGamut::DisplayP3 => mips::convert_rgb_p3_to_srgb(rgb),
        ColorGamut::Bt2020 => mips::convert_rgb_bt2020_to_srgb(rgb),
    }
}

#[inline]
fn convert_rgba_gamut_to_srgb_in_place(gamut: ColorGamut, rgba: &mut [u8]) {
    match gamut {
        ColorGamut::Srgb => {}
        ColorGamut::DisplayP3 => mips::convert_straight_p3_to_srgb(rgba),
        ColorGamut::Bt2020 => mips::convert_straight_bt2020_to_srgb(rgba),
    }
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
    let (w, h, rgba, gamut) = if bmff::is_avif(bytes) {
        let (w, h, rgba) = avif::rgba_with_limits(bytes, limits.for_source_decode())?;
        (w, h, rgba, ColorGamut::Srgb)
    } else if jxl_probe::is_jxl(bytes) {
        let (w, h, rgba) = jxl::rgba_with_limits(bytes, limits.for_source_decode())?;
        (w, h, rgba, ColorGamut::Srgb)
    } else if bmff::is_heif(bytes) {
        let target = mips::ResizeTarget {
            width: px,
            height: px,
            fit: crate::place::SurfaceFit::Fill,
            preserve_intrinsic: false,
        };
        let still = heif::rgba_for_resize(bytes, limits.for_source_decode(), Some(target))
            .map_err(ImageError::from)?;
        (still.width, still.height, still.rgba, still.gamut)
    } else {
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if crate::header::webm_probe::is_webm(bytes) {
            let (w, h, rgba, gamut) = crate::webm::rgba_with_limits(bytes, limits.for_source_decode())?;
            return finish_cover(w, h, rgba, gamut, px, limits);
        }
        decode_other_raster(bytes, px, limits)?
    };

    finish_cover(w, h, rgba, gamut, px, limits)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(unused_variables)]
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

    if let Some(err) = decode::disabled_codec_error(bytes) {
        return Err(err);
    }

    #[cfg(any(feature = "gif", feature = "webp", feature = "png"))]
    match animated::decode_first_frame_rgba(bytes, limits) {
        animated::AnimatedFirstFrame::Done(res) => return res,
        animated::AnimatedFirstFrame::NotAnimated => {}
    }

    #[cfg(feature = "png")]
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        match decode_png_for_cover(bytes, px, limits) {
            scaled::ScaledDecodeOutcome::Decoded(res) => return res,
            scaled::ScaledDecodeOutcome::Cancelled => unreachable!(),
            scaled::ScaledDecodeOutcome::Fallback => {}
        }
    }

    #[cfg(any(
        feature = "png",
        feature = "jpeg",
        feature = "gif",
        feature = "webp",
        feature = "bmp",
        feature = "ico",
        feature = "exr"
    ))]
    {
        decode::decode_still_raster(bytes, limits.for_source_decode(), None)
    }
    #[cfg(not(any(
        feature = "png",
        feature = "jpeg",
        feature = "gif",
        feature = "webp",
        feature = "bmp",
        feature = "ico",
        feature = "exr"
    )))]
    {
        Err(ImageError(
            "unsupported image format (no raster image codecs enabled)".into(),
        ))
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "png"))]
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

    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        match decode_png_for_cover(bytes, px, limits) {
            scaled::ScaledDecodeOutcome::Decoded(res) => return res,
            scaled::ScaledDecodeOutcome::Cancelled => unreachable!(),
            scaled::ScaledDecodeOutcome::Fallback => {}
        }
    }

    decode::decode_still_raster(bytes, limits.for_source_decode(), None)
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

/// Maps upright center-crop `(x0, y0, s, s)` back into sensor coordinates `(sx0, sy0)` so
/// row-streamed PNG decoding can crop and resample the exact centered square in a single pass
/// before applying `orientation` to the small `px × px` output.
#[cfg(feature = "png")]
fn sensor_center_crop_origin(
    dw: u32,
    dh: u32,
    orientation: crate::decode::orient::Orientation,
) -> (u32, u32) {
    use crate::decode::orient::Orientation;
    if dw == dh {
        return (0, 0);
    }
    if dw > dh {
        let extra = dw - dh;
        let flipped_x = matches!(
            orientation,
            Orientation::FlipHorizontal
                | Orientation::Rotate180
                | Orientation::Rotate270
                | Orientation::Rotate270FlipH
        );
        let sx0 = if flipped_x { extra.div_ceil(2) } else { extra / 2 };
        (sx0, 0)
    } else {
        let extra = dh - dw;
        let flipped_y = matches!(
            orientation,
            Orientation::Rotate180
                | Orientation::FlipVertical
                | Orientation::Rotate90
                | Orientation::Rotate270FlipH
        );
        let sy0 = if flipped_y { extra.div_ceil(2) } else { extra / 2 };
        (0, sy0)
    }
}

/// Row-streamed pre-scaled decode for large non-interlaced PNGs, cropping the exact centered
/// sensor square `(sx0, sy0, s, s)` directly into `RowDownsampler` (`s × s -> px × px`) while
/// staying within `limits.max_source_*`, converting ICC and wide-gamut (`DisplayP3`/`Bt2020`)
/// scanlines to clamped sRGB before downsampling, validating pre-/post-IDAT `eXIf` chunk framing,
/// and draining trailing scanlines through `dh` so the full `IDAT` stream and zlib trailer are
/// verified.
///
/// 16-bit PNG samples are rounded to 8 bits via `(v + 128) / 257` (nearest-integer PNG spec
/// scaling, matching still PNG decode) rather than truncated to the high byte.
#[cfg(feature = "png")]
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
    let s = dw.min(dh);
    if s <= px {
        return scaled::ScaledDecodeOutcome::Fallback;
    }
    let huge_shrink = dw.max(dh) >= 2048 && s >= px.saturating_mul(4);
    if limits.source_fits_alloc(dw, dh, 4) && !huge_shrink {
        return scaled::ScaledDecodeOutcome::Fallback;
    }

    use rune_codecs::png::{InterlaceMethod, PngStreamReader, read_header};
    use rune_codecs::{AlphaMode, CodecError, DecodeLimits};

    let header = match read_header(bytes) {
        Ok(h) => h,
        Err(e) => return scaled::ScaledDecodeOutcome::Decoded(Err(ImageError(e.to_string()))),
    };
    if header.interlace == InterlaceMethod::Adam7 {
        return scaled::ScaledDecodeOutcome::Fallback;
    }

    let max_alloc = limits.max_source_alloc();
    let map_err = |e: CodecError| match e {
        CodecError::DimensionsExceeded { .. }
        | CodecError::PixelsExceeded { .. }
        | CodecError::MemoryLimitExceeded { .. }
        | CodecError::OutOfMemory => over_budget(),
        other => ImageError(other.to_string()),
    };
    let png_limits = DecodeLimits::new(
        limits.max_source_side(),
        limits.max_source_side(),
        limits.max_source_pixels(),
        usize::try_from(max_alloc.saturating_add(1)).unwrap_or(usize::MAX),
    );
    let mut reader = match PngStreamReader::new(bytes, png_limits) {
        Ok(r) => r,
        Err(e) => return scaled::ScaledDecodeOutcome::Decoded(Err(map_err(e))),
    };
    let opaque = reader.info().is_opaque();
    let bpp = if opaque { 3usize } else { 4usize };
    let Some(row_bytes) = (dw as usize).checked_mul(bpp) else {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    };
    if (row_bytes as u64) > max_alloc {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }

    let cicp = reader
        .info()
        .cicp
        .and_then(|c| {
            icc::cicp_gamut(
                c.color_primaries,
                c.transfer_characteristics,
                c.matrix_coefficients,
                c.video_full_range,
            )
        })
        .or_else(|| icc::png_cicp_gamut(bytes));
    let (gamut, rgb_icc, rgba_icc) = if opaque {
        match icc::classify_rgb(reader.info().icc_profile(), cicp) {
            icc::RgbColorAction::Keep(gamut) => (gamut, None, None),
            icc::RgbColorAction::Convert(t) => (ColorGamut::Srgb, Some(t), None),
        }
    } else {
        match icc::classify_rgba(reader.info().icc_profile(), cicp) {
            icc::RgbaColorAction::Keep(gamut) => (gamut, None, None),
            icc::RgbaColorAction::Convert(t) => (ColorGamut::Srgb, None, Some(t)),
        }
    };

    let Some(orientation) = scaled::png_exif_orientation_checked(bytes) else {
        return scaled::ScaledDecodeOutcome::Fallback;
    };
    let (sx0, sy0) = sensor_center_crop_origin(dw, dh, orientation);

    let mut downsampler = match scaled::RowDownsampler::new(s, s, px, px, opaque) {
        Ok(d) => d,
        Err(e) => return scaled::ScaledDecodeOutcome::Decoded(Err(e)),
    };
    let mut row_buf = Vec::new();
    if row_buf.try_reserve_exact(row_bytes).is_err() {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    row_buf.resize(row_bytes, 0);

    let sx0_u = sx0 as usize;
    let s_u = s as usize;
    let sy1 = sy0 + s;
    for row_idx in 0..dh {
        let read_res = if opaque {
            reader.next_row_rgb8(&mut row_buf)
        } else {
            reader.next_row_rgba8(AlphaMode::Straight, &mut row_buf)
        };
        match read_res {
            Ok(true) => {}
            Ok(false) => {
                return scaled::ScaledDecodeOutcome::Decoded(Err(ImageError(
                    "PNG ended before all rows were decoded".into(),
                )));
            }
            Err(e) => return scaled::ScaledDecodeOutcome::Decoded(Err(map_err(e))),
        }
        if row_idx < sy0 || row_idx >= sy1 {
            continue;
        }
        let slice = &mut row_buf[sx0_u * bpp..(sx0_u + s_u) * bpp];
        let push_res = if opaque {
            if let Some(t) = &rgb_icc {
                t.apply_rgb(slice);
            } else {
                convert_rgb_gamut_to_srgb_in_place(gamut, slice);
            }
            downsampler.push_rgb_row(slice)
        } else {
            if let Some(t) = &rgba_icc {
                t.apply_rgba(slice);
            } else {
                convert_rgba_gamut_to_srgb_in_place(gamut, slice);
            }
            downsampler.push_rgba_row(slice)
        };
        if let Err(e) = push_res {
            return scaled::ScaledDecodeOutcome::Decoded(Err(e));
        }
    }

    let (w, h, rgba) = match downsampler.finish() {
        Ok(v) => v,
        Err(e) => return scaled::ScaledDecodeOutcome::Decoded(Err(e)),
    };
    let (w, h, rgba) = match scaled::apply_orientation_rgba(w, h, rgba, orientation) {
        Ok(v) => v,
        Err(e) => return scaled::ScaledDecodeOutcome::Decoded(Err(e)),
    };
    scaled::ScaledDecodeOutcome::Decoded(Ok((w, h, rgba, ColorGamut::Srgb)))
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
    convert_rgba_gamut_to_srgb_in_place(gamut, &mut crop);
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

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png", feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "icc"))]
#[path = "cover_tests.rs"]
mod tests;