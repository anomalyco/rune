#![forbid(unsafe_code)]
//! Bounded raster image decoding to upright, uncropped (`object-fit: contain`) straight-alpha
//! clamped sRGB RGBA8 pixels without an [`crate::ImageCache`].

#[cfg(feature = "png")]
use std::io::Cursor;

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg"))]
use zune_core::bytestream::ZCursor;
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg"))]
use zune_core::colorspace::ColorSpace;
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg"))]
use zune_core::options::DecoderOptions;

#[cfg(any(
    feature = "png",
    all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp"))
))]
use crate::animated;
use crate::avif;
use crate::decode;
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg"))]
use crate::decode::orient::Orientation;
use crate::heif;
#[cfg(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg")))]
use crate::icc;
use crate::jxl;
use crate::ktx2;
use crate::mips;
#[cfg(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg")))]
use crate::scaled;
use crate::{ColorGamut, ImageError, ImageLimits};

/// The pixel-budget refusal shared by contain validation and pre-scaling paths.
#[cold]
#[inline(never)]
fn over_budget() -> ImageError {
    ImageError("image exceeds pixel budget".into())
}

/// Computes aspect-preserving target dimensions fitting upright `(w, h)` inside
/// `(max_w, max_h)` without upscaling, using overflow-free `u64` cross-multiplication and
/// clamping each side to `1..=max.min(src)`.
fn contain_dimensions(w: u32, h: u32, max_w: u32, max_h: u32) -> (u32, u32) {
    if w == 0 || h == 0 || max_w == 0 || max_h == 0 || (w <= max_w && h <= max_h) {
        return (w, h);
    }
    if u64::from(max_w) * u64::from(h) <= u64::from(max_h) * u64::from(w) {
        let out_h = ((f64::from(h) * f64::from(max_w)) / f64::from(w))
            .round()
            .clamp(1.0, f64::from(max_h.min(h))) as u32;
        (max_w, out_h)
    } else {
        let out_w = ((f64::from(w) * f64::from(max_h)) / f64::from(h))
            .round()
            .clamp(1.0, f64::from(max_w.min(w))) as u32;
        (out_w, max_h)
    }
}

#[cfg(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg")))]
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

/// Decodes a raster image to an upright, uncropped (`object-fit: contain`) straight-alpha
/// clamped sRGB RGBA8 buffer `(width, height, rgba)` fitting within `max_width × max_height`
/// without upscaling, bounded by `limits` and requiring no [`crate::ImageCache`].
///
/// Mirrors [`crate::raster_rgba_cover`] for aspect-preserving thumbnails, vision/LLM inputs,
/// preview export, and clipboard/file helpers across all supported raster formats (PNG, APNG,
/// JPEG, GIF, WebP, BMP, ICO, ICNS, and enabled AVIF/JXL/EXR/HEIF codecs):
/// - Applies container orientation metadata (EXIF, PNG `eXIf`, WebP `EXIF`, AVIF `irot`/`imir`,
///   JXL/HEIF transforms) before fitting inside `max_width × max_height`.
/// - Never upscales when the upright source already fits within `max_width × max_height`.
/// - Composites only frame 0 of animated GIF, animated WebP, and APNG inputs without decoding
///   later frames or building a mip chain.
/// - Normalizes embedded RGB ICC profiles and preserved wide gamuts (`DisplayP3`, `Bt2020`) to
///   clamped sRGB before linear-light downsampling so streamed and unstreamed paths match.
/// - Preserves straight-alpha precision: 1:1 non-downscaled images return without premultiplied
///   round-trips, while downscaled images resample in linear-premultiplied light (zeroing RGB
///   where output alpha rounds to 0).
/// - Validates the resolved upright fitted output against `limits` (so large bounding boxes such
///   as `u32::MAX` succeed whenever the fitted output fits `limits`) and enforces `limits`'s
///   source budgets independently.
/// - Rejects zero `max_width`/`max_height`, zero-pixel `limits`, empty input, SVG/SVGZ documents
///   (use [`crate::svg_rgba_with_options`]), and KTX2 block-compressed textures before allocating
///   pixels.
pub fn raster_rgba_contain(
    bytes: &[u8],
    max_width: u32,
    max_height: u32,
    limits: ImageLimits,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    if max_width == 0 || max_height == 0 {
        return Err(ImageError("invalid raster contain size".into()));
    }
    if !limits.fits(1, 1, 4) {
        return Err(over_budget());
    }
    if bytes.is_empty() {
        return Err(ImageError("empty image input".into()));
    }
    if decode::is_svg(bytes) {
        return Err(ImageError(
            "SVG images are not raster images; use `svg_rgba_with_options`".into(),
        ));
    }
    if ktx2::is_ktx2(bytes) {
        return Err(ImageError(
            "KTX2 block-compressed textures are not supported by `raster_rgba_contain`".into(),
        ));
    }

    let limits = limits.with_first_frame_only(true).with_mips(false);
    let (w, h, rgba, gamut) = if avif::is_avif(bytes) {
        #[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
        {
            let (cw, ch) = avif::dimensions_with_limits(bytes, limits.for_source_decode())?;
            let [up_w, up_h] = avif::upright_size(bytes, cw, ch).unwrap_or([cw, ch]);
            let (out_w, out_h) = contain_dimensions(up_w, up_h, max_width, max_height);
            if !limits.fits(out_w, out_h, 4) {
                return Err(over_budget());
            }
        }
        let (w, h, rgba) = avif::rgba_with_limits(bytes, limits.for_source_decode())?;
        (w, h, rgba, ColorGamut::Srgb)
    } else if jxl::is_jxl(bytes) {
        let (w, h, rgba) = jxl::rgba_with_limits(bytes, limits.for_source_decode())?;
        (w, h, rgba, ColorGamut::Srgb)
    } else if heif::is_heif(bytes) {
        #[cfg(all(feature = "heif", any(unix, windows)))]
        {
            let (cw, ch) = heif::dimensions_with_limits(bytes, limits.for_source_decode())?;
            if let Some([up_w, up_h]) = heif::upright_size(bytes, cw, ch) {
                let (out_w, out_h) = contain_dimensions(up_w, up_h, max_width, max_height);
                if !limits.fits(out_w, out_h, 4) {
                    return Err(over_budget());
                }
            }
        }
        heif::rgba_with_limits(bytes, limits.for_source_decode()).map_err(ImageError::from)?
    } else {
        decode_other_raster(bytes, max_width, max_height, limits)?
    };

    finish_contain(w, h, rgba, gamut, max_width, max_height, limits)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(unused_variables)]
fn decode_other_raster(
    bytes: &[u8],
    max_width: u32,
    max_height: u32,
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

    #[cfg(feature = "jpeg")]
    if bytes.starts_with(&[0xff, 0xd8]) {
        match decode_jpeg_for_contain(bytes, max_width, max_height, limits) {
            scaled::ScaledDecodeOutcome::Decoded(res) => return res,
            scaled::ScaledDecodeOutcome::Cancelled => unreachable!(),
            scaled::ScaledDecodeOutcome::Fallback => {}
        }
    }

    #[cfg(feature = "png")]
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        match decode_png_for_contain(bytes, max_width, max_height, limits) {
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
    max_width: u32,
    max_height: u32,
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
        match decode_png_for_contain(bytes, max_width, max_height, limits) {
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
    _max_width: u32,
    _max_height: u32,
    _limits: ImageLimits,
) -> Result<decode::DecodedRgba, ImageError> {
    Err(ImageError(
        "Rust raster decoding is disabled on wasm32 without the `png` feature".into(),
    ))
}

/// Bounded 4,096-segment JPEG marker pre-scan up to `SOS` (`0xFFDA`), returning
/// `(is_progressive, exif_orientation)` or `None` if framing is malformed/truncated or the
/// 4,096-segment cap is reached before `SOS`/`EOI`.
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg"))]
fn jpeg_scan_markers(bytes: &[u8]) -> Option<(bool, Option<Orientation>)> {
    if !bytes.starts_with(&[0xff, 0xd8]) {
        return None;
    }
    let mut pos = 2usize;
    let mut is_progressive = false;
    let mut exif_orient = None;
    for _ in 0..4_096 {
        if bytes.get(pos) != Some(&0xff) {
            return None;
        }
        while bytes.get(pos) == Some(&0xff) {
            pos += 1;
        }
        let marker = *bytes.get(pos)?;
        pos += 1;
        match marker {
            0x00 => return None,
            0x01 | 0xd0..=0xd8 => continue,
            0xd9 | 0xda => return Some((is_progressive, exif_orient)),
            _ => {
                let seg_len = u16::from_be_bytes(bytes.get(pos..pos + 2)?.try_into().ok()?) as usize;
                if seg_len < 2 {
                    return None;
                }
                let seg_end = pos.checked_add(seg_len)?;
                if seg_end > bytes.len() {
                    return None;
                }
                if matches!(marker, 0xc2 | 0xc6 | 0xca | 0xce) {
                    is_progressive = true;
                } else if marker == 0xe1 && exif_orient.is_none() {
                    let payload = &bytes[pos + 2..seg_end];
                    if let Some(tiff) = payload.strip_prefix(b"Exif\0\0") {
                        exif_orient = Orientation::from_exif_chunk(tiff);
                    }
                }
                pos = seg_end;
            }
        }
    }
    None
}

/// Direct RGB8 JPEG pre-scaled decode via `zune-jpeg` (skipping a full-size RGBA8 intermediate),
/// enforcing bounded 4,096-segment marker pre-scan, progressive MCU-rounded `i16` coefficient
/// caps, orientation-before-fit validation, ICC + wide-gamut-to-sRGB normalization before
/// linear-light downsampling, and orientation on the small output buffer.
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg"))]
fn decode_jpeg_for_contain(
    bytes: &[u8],
    max_width: u32,
    max_height: u32,
    limits: ImageLimits,
) -> scaled::ScaledDecodeOutcome {
    let Some((is_progressive, scanned_orient)) = jpeg_scan_markers(bytes) else {
        return scaled::ScaledDecodeOutcome::Fallback;
    };
    let pre_orient = scanned_orient.unwrap_or(Orientation::NoTransforms);
    let pre_transposed = decode::swaps_axes(pre_orient);

    let source_side = limits.max_source_side();
    let max_alloc = limits.max_source_alloc();
    let opts = DecoderOptions::default()
        .set_strict_mode(false)
        .set_max_width(source_side as usize)
        .set_max_height(source_side as usize)
        .jpeg_set_out_colorspace(ColorSpace::RGB);
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(ZCursor::new(bytes), opts);
    if let Err(e) = decoder.decode_headers() {
        return scaled::ScaledDecodeOutcome::Decoded(Err(ImageError(e.to_string())));
    }

    let Some((w_usize, h_usize)) = decoder.dimensions() else {
        return scaled::ScaledDecodeOutcome::Decoded(Err(ImageError(
            "JPEG missing dimensions".into(),
        )));
    };
    let (Ok(src_w), Ok(src_h)) = (u32::try_from(w_usize), u32::try_from(h_usize)) else {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    };
    if !limits.source_fits_dimensions(src_w, src_h) {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }

    let orientation = decoder
        .exif()
        .and_then(|e| Orientation::from_exif_chunk(e))
        .unwrap_or(pre_orient);
    if decode::swaps_axes(orientation) != pre_transposed {
        return scaled::ScaledDecodeOutcome::Fallback;
    }

    let swaps = decode::swaps_axes(orientation);
    let (up_w, up_h) = if swaps { (src_h, src_w) } else { (src_w, src_h) };
    let (out_w, out_h) = contain_dimensions(up_w, up_h, max_width, max_height);
    if !limits.fits(out_w, out_h, 4) {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }

    if is_progressive {
        let mcu_w = u64::from(src_w).div_ceil(8).saturating_mul(8);
        let mcu_h = u64::from(src_h).div_ceil(8).saturating_mul(8);
        let components = decoder
            .input_colorspace()
            .map_or(3u64, |cs| (cs.num_components().max(1)) as u64);
        let Some(prog_bytes) = mcu_w
            .checked_mul(mcu_h)
            .and_then(|n| n.checked_mul(components))
            .and_then(|n| n.checked_mul(2))
        else {
            return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
        };
        if prog_bytes > max_alloc {
            return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
        }
    }

    if (out_w, out_h) == (up_w, up_h) {
        return scaled::ScaledDecodeOutcome::Fallback;
    }

    let Some(rgb_bytes) = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|n| n.checked_mul(3))
    else {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    };
    let Some(out_size) = decoder.output_buffer_size() else {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    };
    if out_size != rgb_bytes || (out_size as u64) > max_alloc {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }

    let icc_profile = decoder.icc_profile();
    let mut rgb = Vec::new();
    if rgb.try_reserve_exact(out_size).is_err() {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    rgb.resize(out_size, 0);
    if let Err(e) = decoder.decode_into(&mut rgb) {
        return scaled::ScaledDecodeOutcome::Decoded(Err(ImageError(e.to_string())));
    }

    let gamut = icc::apply_rgb(icc_profile.as_deref(), None, &mut rgb);
    convert_rgb_gamut_to_srgb_in_place(gamut, &mut rgb);

    let (sensor_dst_w, sensor_dst_h) = if swaps { (out_h, out_w) } else { (out_w, out_h) };
    let (sw, sh, rgba) = match mips::downsample_rgb_to_rgba_with_max_source_alive(
        src_w,
        src_h,
        &rgb,
        sensor_dst_w,
        sensor_dst_h,
        source_side,
        &|| true,
    )
    .expect("always alive")
    {
        Ok(v) => v,
        Err(e) => return scaled::ScaledDecodeOutcome::Decoded(Err(e)),
    };
    drop(rgb);

    let (ow, oh, rgba) = match scaled::apply_orientation_rgba(sw, sh, rgba, orientation) {
        Ok(v) => v,
        Err(e) => return scaled::ScaledDecodeOutcome::Decoded(Err(e)),
    };
    scaled::ScaledDecodeOutcome::Decoded(Ok((ow, oh, rgba, ColorGamut::Srgb)))
}

/// Row-streamed pre-scaled decode for non-interlaced 8-bit PNGs, validating orientation before
/// fitting, converting ICC and wide-gamut (`DisplayP3`/`Bt2020`) scanlines to clamped sRGB
/// before pushing into [`scaled::RowDownsampler`], and falling back safely when chunk framing is
/// malformed or exceeds the 4,096-chunk `eXIf` pre-scan cap.
#[cfg(feature = "png")]
fn decode_png_for_contain(
    bytes: &[u8],
    max_width: u32,
    max_height: u32,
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
    let Some(orientation) = scaled::png_exif_orientation_checked(bytes) else {
        return scaled::ScaledDecodeOutcome::Fallback;
    };
    let swaps = decode::swaps_axes(orientation);
    let (up_w, up_h) = if swaps { (dh, dw) } else { (dw, dh) };
    let (out_w, out_h) = contain_dimensions(up_w, up_h, max_width, max_height);
    if !limits.fits(out_w, out_h, 4) {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    if (out_w, out_h) == (up_w, up_h) {
        return scaled::ScaledDecodeOutcome::Fallback;
    }
    let (sensor_dst_w, sensor_dst_h) = if swaps { (out_h, out_w) } else { (out_w, out_h) };

    let max_alloc = limits.max_source_alloc();
    let png_limit = usize::try_from(max_alloc).unwrap_or(usize::MAX);
    let mut decoder =
        png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: png_limit });
    decoder.set_ignore_text_chunk(true);
    decoder.set_transformations(png::Transformations::normalize_to_color8());

    let interlaced = match decoder.read_header_info() {
        Ok(info) => info.interlaced,
        Err(e) => return scaled::ScaledDecodeOutcome::Decoded(Err(ImageError(e.to_string()))),
    };
    if interlaced {
        return scaled::ScaledDecodeOutcome::Fallback;
    }

    let mut reader = match decoder.read_info() {
        Ok(r) => r,
        Err(e) => return scaled::ScaledDecodeOutcome::Decoded(Err(ImageError(e.to_string()))),
    };
    let (color_type, bit_depth) = reader.output_color_type();
    if bit_depth != png::BitDepth::Eight || color_type == png::ColorType::Indexed {
        return scaled::ScaledDecodeOutcome::Fallback;
    }
    let Some(row_bytes) = reader.output_line_size(dw) else {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    };
    if (row_bytes as u64) > max_alloc {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }

    let opaque = matches!(color_type, png::ColorType::Rgb | png::ColorType::Grayscale);
    let cicp = reader
        .info()
        .coding_independent_code_points
        .and_then(|c| {
            icc::cicp_gamut(
                c.color_primaries,
                c.transfer_function,
                c.matrix_coefficients,
                c.is_video_full_range_image,
            )
        })
        .or_else(|| icc::png_cicp_gamut(bytes));
    let (gamut, rgb_icc, rgba_icc) = if opaque {
        match icc::classify_rgb(reader.info().icc_profile.as_deref(), cicp) {
            icc::RgbColorAction::Keep(gamut) => (gamut, None, None),
            icc::RgbColorAction::Convert(t) => (ColorGamut::Srgb, Some(t), None),
        }
    } else {
        match icc::classify_rgba(reader.info().icc_profile.as_deref(), cicp) {
            icc::RgbaColorAction::Keep(gamut) => (gamut, None, None),
            icc::RgbaColorAction::Convert(t) => (ColorGamut::Srgb, None, Some(t)),
        }
    };

    let mut downsampler = match scaled::RowDownsampler::new(dw, dh, sensor_dst_w, sensor_dst_h, opaque) {
        Ok(d) => d,
        Err(e) => return scaled::ScaledDecodeOutcome::Decoded(Err(e)),
    };
    let mut row_buf = Vec::new();
    if row_buf.try_reserve_exact(row_bytes).is_err() {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    row_buf.resize(row_bytes, 0);

    let scratch_len = match color_type {
        png::ColorType::Grayscale => (dw as usize).checked_mul(3),
        png::ColorType::GrayscaleAlpha => (dw as usize).checked_mul(4),
        png::ColorType::Rgb | png::ColorType::Rgba => Some(0),
        png::ColorType::Indexed => unreachable!(),
    };
    let Some(scratch_len) = scratch_len else {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    };
    if (scratch_len as u64) > max_alloc {
        return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    let mut scratch = Vec::new();
    if scratch_len > 0 {
        if scratch.try_reserve_exact(scratch_len).is_err() {
            return scaled::ScaledDecodeOutcome::Decoded(Err(over_budget()));
        }
        scratch.resize(scratch_len, 0);
    }

    for _ in 0..dh {
        match reader.read_row(&mut row_buf) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return scaled::ScaledDecodeOutcome::Decoded(Err(ImageError(
                    "PNG ended before all rows were decoded".into(),
                )));
            }
            Err(e) => return scaled::ScaledDecodeOutcome::Decoded(Err(ImageError(e.to_string()))),
        }
        let push_res = match color_type {
            png::ColorType::Rgb => {
                if let Some(t) = &rgb_icc {
                    t.apply_rgb(&mut row_buf);
                } else {
                    convert_rgb_gamut_to_srgb_in_place(gamut, &mut row_buf);
                }
                downsampler.push_rgb_row(&row_buf)
            }
            png::ColorType::Rgba => {
                if let Some(t) = &rgba_icc {
                    t.apply_rgba(&mut row_buf);
                } else {
                    convert_rgba_gamut_to_srgb_in_place(gamut, &mut row_buf);
                }
                downsampler.push_rgba_row(&row_buf)
            }
            png::ColorType::Grayscale => {
                for (&g, dst) in row_buf.iter().zip(scratch.as_chunks_mut::<3>().0) {
                    *dst = [g, g, g];
                }
                if let Some(t) = &rgb_icc {
                    t.apply_rgb(&mut scratch);
                } else {
                    convert_rgb_gamut_to_srgb_in_place(gamut, &mut scratch);
                }
                downsampler.push_rgb_row(&scratch)
            }
            png::ColorType::GrayscaleAlpha => {
                for (&[g, a], dst) in row_buf
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .zip(scratch.as_chunks_mut::<4>().0)
                {
                    *dst = [g, g, g, a];
                }
                if let Some(t) = &rgba_icc {
                    t.apply_rgba(&mut scratch);
                } else {
                    convert_rgba_gamut_to_srgb_in_place(gamut, &mut scratch);
                }
                downsampler.push_rgba_row(&scratch)
            }
            png::ColorType::Indexed => unreachable!(),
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

/// Validates upright `(w, h)` straight-alpha RGBA8 pixels, enforces `limits` on the fitted
/// `(out_w, out_h)` box, converts preserved wide gamuts to clamped sRGB in place, and returns
/// zero-copy when `(out_w, out_h) == (w, h)` or downsamples in linear-premultiplied light.
fn finish_contain(
    w: u32,
    h: u32,
    mut rgba: Vec<u8>,
    gamut: ColorGamut,
    max_width: u32,
    max_height: u32,
    limits: ImageLimits,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let expected = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4));
    if w == 0 || h == 0 || expected != Some(rgba.len()) {
        return Err(ImageError(
            "RGBA image dimensions or byte length are invalid".into(),
        ));
    }
    let (out_w, out_h) = contain_dimensions(w, h, max_width, max_height);
    if !limits.fits(out_w, out_h, 4) {
        return Err(over_budget());
    }
    convert_rgba_gamut_to_srgb_in_place(gamut, &mut rgba);
    if (out_w, out_h) == (w, h) {
        Ok((w, h, rgba))
    } else {
        mips::downsample_rgba_to_with_max_source(
            w,
            h,
            rgba,
            out_w,
            out_h,
            limits.max_source_side(),
        )
    }
}

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png", feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "icc"))]
#[path = "contain_tests.rs"]
mod tests;
