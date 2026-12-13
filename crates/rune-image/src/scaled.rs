//! Memory-bounded scaled decoding for large rasters:
//! - Row-streamed linear-light area resampling for non-interlaced PNGs (avoids allocating a
//!   full-size source RGBA buffer, so 50–200 MP PNGs decode within the default 256 MiB cap).
//! - DCT-scaled JPEG decoding (1/2, 1/4, 1/8) via `jpeg-decoder` when downscaling, cutting both
//!   working memory and decode time on large photos and panoramas.
//! - Web preflight resize-target computation so `createImageBitmap` can decode directly to the
//!   target box on `wasm32`.

#[cfg(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg")))]
use std::io::Cursor;

#[cfg(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg")))]
use crate::icc;
#[cfg(any(
    test,
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
use crate::mips::{ColSpan, byte, col_spans, srgb_decode_f64, srgb_encode_f64};
#[cfg(any(
    test,
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
use crate::MAX_SIDE;
use crate::mips::scaled_dimensions;
#[cfg(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg")))]
use crate::ColorGamut;
use crate::{ImageError, ImageLimits};

/// The pixel-budget refusal every scaled decode path shares, outlined off the row loops.
#[cfg(any(
    test,
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
#[cold]
#[inline(never)]
fn over_budget() -> ImageError {
    ImageError("image exceeds pixel budget".into())
}

/// Outcome of a codec-specific bounded scaled decode attempt.
#[cfg(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg")))]
pub(crate) enum ScaledDecodeOutcome {
    /// Decoded and downscaled to straight-alpha RGBA8 with its preserved [`ColorGamut`], or failed
    /// with a definitive error (such as exceeding `ImageLimits` or corrupt codec data).
    Decoded(Result<(u32, u32, Vec<u8>, ColorGamut), ImageError>),
    /// Caller dropped the image handle mid-decode.
    Cancelled,
    /// Codec-specific fast path does not apply (e.g. interlaced PNG, 1:1 JPEG, CMYK/Lossless);
    /// fall back to the general decoder path.
    Fallback,
}

/// Separable row-by-row linear-light area resampler.
///
/// Consumes source rows sequentially (`0..src_h`) and emits straight-alpha sRGB RGBA8 output rows
/// (`0..dst_h`), holding only `O(dst_w)` scratch accumulators plus the final `(dst_w × dst_h × 4)`
/// output buffer. Produces the same linear-premultiplied area average as `mips::downsample_area`.
#[cfg(any(
    test,
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
pub(crate) struct RowDownsampler {
    src_w: u32,
    src_h: u32,
    dst_w: u32,
    dst_h: u32,
    opaque: bool,
    spans: Vec<ColSpan>,
    horiz: Vec<[f64; 4]>,
    row_sum: Vec<[f64; 4]>,
    out: Vec<u8>,
    rows_fed: u32,
    cur_y: u32,
}

#[cfg(any(
    test,
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
impl RowDownsampler {
    pub(crate) fn new(
        src_w: u32,
        src_h: u32,
        dst_w: u32,
        dst_h: u32,
        opaque: bool,
    ) -> Result<Self, ImageError> {
        if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0
            || dst_w > MAX_SIDE || dst_h > MAX_SIDE
        {
            return Err(ImageError("image dimensions are invalid for scaling".into()));
        }
        let out_bytes = (dst_w as usize)
            .checked_mul(dst_h as usize)
            .and_then(|n| n.checked_mul(4))
            .ok_or_else(|| ImageError("scaled output buffer size overflow".into()))?;
        let mut out = Vec::new();
        out.try_reserve_exact(out_bytes)
            .map_err(|_| over_budget())?;
        let nw = dst_w as usize;
        Ok(Self {
            src_w,
            src_h,
            dst_w,
            dst_h,
            opaque,
            spans: col_spans(src_w, dst_w),
            horiz: vec![[0.0; 4]; nw],
            row_sum: vec![[0.0; 4]; nw],
            out,
            rows_fed: 0,
            cur_y: 0,
        })
    }

    /// Feeds one opaque sRGB RGB8 source row (`src_w * 3` bytes).
    pub(crate) fn push_rgb_row(&mut self, row: &[u8]) -> Result<(), ImageError> {
        if self.rows_fed >= self.src_h || row.len() != self.src_w as usize * 3 {
            return Err(ImageError("RGB row length or count mismatch".into()));
        }
        let pixels = row.as_chunks::<3>().0;
        for (span, acc) in self.spans.iter().zip(&mut self.horiz) {
            let mut sum = [0.0f64; 4];
            for sx in span.sx_start..span.sx_end {
                let wx = (f64::from(sx + 1).min(span.x1) - f64::from(sx).max(span.x0)).max(0.0);
                let p = &pixels[sx as usize];
                sum[0] += srgb_decode_f64(p[0]) * wx;
                sum[1] += srgb_decode_f64(p[1]) * wx;
                sum[2] += srgb_decode_f64(p[2]) * wx;
                sum[3] += wx;
            }
            *acc = sum;
        }
        self.accumulate_row();
        Ok(())
    }

    /// Feeds one straight-alpha sRGB RGBA8 source row (`src_w * 4` bytes).
    pub(crate) fn push_rgba_row(&mut self, row: &[u8]) -> Result<(), ImageError> {
        if self.rows_fed >= self.src_h || row.len() != self.src_w as usize * 4 {
            return Err(ImageError("RGBA row length or count mismatch".into()));
        }
        let pixels = row.as_chunks::<4>().0;
        for (span, acc) in self.spans.iter().zip(&mut self.horiz) {
            let mut sum = [0.0f64; 4];
            for sx in span.sx_start..span.sx_end {
                let wx = (f64::from(sx + 1).min(span.x1) - f64::from(sx).max(span.x0)).max(0.0);
                let p = &pixels[sx as usize];
                let aw = (f64::from(p[3]) / 255.0) * wx;
                sum[0] += srgb_decode_f64(p[0]) * aw;
                sum[1] += srgb_decode_f64(p[1]) * aw;
                sum[2] += srgb_decode_f64(p[2]) * aw;
                sum[3] += aw;
            }
            *acc = sum;
        }
        self.accumulate_row();
        Ok(())
    }

    fn accumulate_row(&mut self) {
        let sy = self.rows_fed;
        self.rows_fed += 1;
        let sy0 = f64::from(sy);
        let sy1 = f64::from(sy + 1);
        let hf = f64::from(self.src_h);
        let nhf = f64::from(self.dst_h);
        while self.cur_y < self.dst_h {
            let y0 = (f64::from(self.cur_y) * hf / nhf).min(hf);
            let y1 = if self.cur_y + 1 == self.dst_h {
                hf
            } else {
                (f64::from(self.cur_y + 1) * hf / nhf).min(hf)
            };
            if y0 >= sy1 {
                break;
            }
            let wy = (sy1.min(y1) - sy0.max(y0)).max(0.0);
            if wy > 0.0 {
                for (dst, h) in self.row_sum.iter_mut().zip(&self.horiz) {
                    dst[0] += h[0] * wy;
                    dst[1] += h[1] * wy;
                    dst[2] += h[2] * wy;
                    dst[3] += h[3] * wy;
                }
            }
            if y1 <= sy1 || self.rows_fed == self.src_h {
                self.emit_row(y0, y1);
                self.row_sum.fill([0.0; 4]);
                self.cur_y += 1;
            } else {
                break;
            }
        }
    }

    fn emit_row(&mut self, y0: f64, y1: f64) {
        let y_span = (y1 - y0).max(f64::EPSILON);
        for (span, sum) in self.spans.iter().zip(&self.row_sum) {
            if self.opaque {
                let inv_w = if sum[3] > 0.0 { 1.0 / sum[3] } else { 0.0 };
                self.out.extend_from_slice(&[
                    srgb_encode_f64(sum[0] * inv_w, 255),
                    srgb_encode_f64(sum[1] * inv_w, 255),
                    srgb_encode_f64(sum[2] * inv_w, 255),
                    255,
                ]);
            } else {
                let area = (span.x1 - span.x0).max(f64::EPSILON) * y_span;
                let a = byte((sum[3] / area) as f32);
                if a == 0 || sum[3] <= 0.0 {
                    self.out.extend_from_slice(&[0, 0, 0, 0]);
                } else {
                    let inv_a = 1.0 / sum[3];
                    self.out.extend_from_slice(&[
                        srgb_encode_f64(sum[0] * inv_a, 255),
                        srgb_encode_f64(sum[1] * inv_a, 255),
                        srgb_encode_f64(sum[2] * inv_a, 255),
                        a,
                    ]);
                }
            }
        }
    }

    pub(crate) fn finish(self) -> Result<(u32, u32, Vec<u8>), ImageError> {
        let expected = self.dst_w as usize * self.dst_h as usize * 4;
        if self.rows_fed != self.src_h || self.cur_y != self.dst_h || self.out.len() != expected {
            return Err(ImageError("incomplete image rows during scaled decode".into()));
        }
        Ok((self.dst_w, self.dst_h, self.out))
    }
}

/// Scans a PNG datastream's chunks (pre- or post-`IDAT`, bounded to 4096 chunks) for an `eXIf`
/// chunk and returns its EXIF orientation, or `NoTransforms` when absent or malformed.
#[cfg(any(
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
pub(crate) fn png_exif_orientation(bytes: &[u8]) -> crate::image_crate::metadata::Orientation {
    use crate::image_crate::metadata::Orientation;
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Orientation::NoTransforms;
    }
    let mut pos = 8usize;
    for _ in 0..4_096 {
        let Some(header) = bytes.get(pos..pos + 12) else { break };
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let kind = &header[4..8];
        let Some(data_end) = (pos + 8).checked_add(len) else { break };
        let Some(next) = data_end.checked_add(4) else { break };
        if next > bytes.len() {
            break;
        }
        if kind == b"eXIf" {
            return Orientation::from_exif_chunk(&bytes[pos + 8..data_end])
                .unwrap_or(Orientation::NoTransforms);
        }
        if kind == b"IEND" {
            break;
        }
        pos = next;
    }
    Orientation::NoTransforms
}

/// Scans a RIFF WebP container (bounded to 4096 chunks) for an `EXIF` chunk and returns its EXIF
/// orientation, or `NoTransforms` when absent or malformed.
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
pub(crate) fn webp_exif_orientation(bytes: &[u8]) -> crate::image_crate::metadata::Orientation {
    use crate::image_crate::metadata::Orientation;
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return Orientation::NoTransforms;
    }
    let mut pos = 12usize;
    for _ in 0..4_096 {
        let Some((fourcc, payload, next)) = crate::header::read_riff_chunk(bytes, pos) else {
            break;
        };
        if &fourcc == b"EXIF" {
            let tiff = payload.strip_prefix(b"Exif\0\0").unwrap_or(payload);
            return Orientation::from_exif_chunk(tiff).unwrap_or(Orientation::NoTransforms);
        }
        pos = next;
    }
    Orientation::NoTransforms
}

/// Applies an EXIF [`crate::image_crate::metadata::Orientation`] to a straight-alpha RGBA8 buffer.
#[cfg(any(
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
pub(crate) fn apply_orientation_rgba(
    w: u32,
    h: u32,
    rgba: Vec<u8>,
    orientation: crate::image_crate::metadata::Orientation,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    use crate::image_crate as image;
    if orientation == image::metadata::Orientation::NoTransforms {
        return Ok((w, h, rgba));
    }
    let img = image::RgbaImage::from_raw(w, h, rgba)
        .ok_or_else(|| ImageError("RGBA image dimensions or byte length are invalid".into()))?;
    let mut dyn_img = image::DynamicImage::ImageRgba8(img);
    dyn_img.apply_orientation(orientation);
    let out = dyn_img.into_rgba8();
    Ok((out.width(), out.height(), out.into_raw()))
}

/// Row-streamed non-interlaced PNG decode directly into [`RowDownsampler`].
#[cfg(feature = "png")]
pub(crate) fn decode_png_scaled(
    bytes: &[u8],
    budget: ImageLimits,
    max_px: u32,
    alive: &dyn Fn() -> bool,
) -> ScaledDecodeOutcome {
    let png_limit = usize::try_from(budget.max_source_alloc()).unwrap_or(usize::MAX);
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: png_limit });
    decoder.set_ignore_text_chunk(true);
    decoder.set_transformations(png::Transformations::normalize_to_color8());

    let (dw, dh, interlaced) = match decoder.read_header_info() {
        Ok(info) => (info.width, info.height, info.interlaced),
        Err(e) => return ScaledDecodeOutcome::Decoded(Err(ImageError(e.to_string()))),
    };
    if !budget.source_fits_dimensions(dw, dh) {
        return ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    let (target_w, target_h) = scaled_dimensions(dw, dh, max_px);
    if !budget.fits(target_w, target_h, 4) {
        return ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    if interlaced || (target_w, target_h) == (dw, dh) {
        return ScaledDecodeOutcome::Fallback;
    }

    let mut reader = match decoder.read_info() {
        Ok(r) => r,
        Err(e) => return ScaledDecodeOutcome::Decoded(Err(ImageError(e.to_string()))),
    };
    let (color_type, bit_depth) = reader.output_color_type();
    if bit_depth != png::BitDepth::Eight {
        return ScaledDecodeOutcome::Fallback;
    }
    let Some(row_bytes) = reader.output_line_size(dw) else {
        return ScaledDecodeOutcome::Decoded(Err(over_budget()));
    };
    if (row_bytes as u64) > budget.max_source_alloc() {
        return ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }

    let opaque = matches!(color_type, png::ColorType::Rgb | png::ColorType::Grayscale);
    let cicp = reader.info().coding_independent_code_points.and_then(|c| {
        icc::cicp_gamut(c.color_primaries, c.transfer_function, c.matrix_coefficients, c.is_video_full_range_image)
    });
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

    let mut downsampler = match RowDownsampler::new(dw, dh, target_w, target_h, opaque) {
        Ok(d) => d,
        Err(e) => return ScaledDecodeOutcome::Decoded(Err(e)),
    };
    let mut row_buf = Vec::new();
    if row_buf.try_reserve_exact(row_bytes).is_err() {
        return ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    row_buf.resize(row_bytes, 0);

    let scratch_len = match color_type {
        png::ColorType::Grayscale => (dw as usize).checked_mul(3),
        png::ColorType::GrayscaleAlpha => (dw as usize).checked_mul(4),
        png::ColorType::Rgb | png::ColorType::Rgba => Some(0),
        png::ColorType::Indexed => return ScaledDecodeOutcome::Fallback,
    };
    let Some(scratch_len) = scratch_len else {
        return ScaledDecodeOutcome::Decoded(Err(over_budget()));
    };
    if (scratch_len as u64) > budget.max_source_alloc() {
        return ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    let mut scratch = Vec::new();
    if scratch_len > 0 {
        if scratch.try_reserve_exact(scratch_len).is_err() {
            return ScaledDecodeOutcome::Decoded(Err(over_budget()));
        }
        scratch.resize(scratch_len, 0);
    }

    for row_idx in 0..dh {
        if row_idx.is_multiple_of(64) && !alive() {
            return ScaledDecodeOutcome::Cancelled;
        }
        match reader.read_row(&mut row_buf) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return ScaledDecodeOutcome::Decoded(Err(ImageError(
                    "PNG ended before all rows were decoded".into(),
                )));
            }
            Err(e) => return ScaledDecodeOutcome::Decoded(Err(ImageError(e.to_string()))),
        }
        let push_res = match color_type {
            png::ColorType::Rgb => {
                if let Some(t) = &rgb_icc {
                    t.apply_rgb(&mut row_buf);
                }
                downsampler.push_rgb_row(&row_buf)
            }
            png::ColorType::Rgba => {
                if let Some(t) = &rgba_icc {
                    t.apply_rgba(&mut row_buf);
                }
                downsampler.push_rgba_row(&row_buf)
            }
            png::ColorType::Grayscale => {
                for (&g, dst) in row_buf.iter().zip(scratch.as_chunks_mut::<3>().0) {
                    *dst = [g, g, g];
                }
                if let Some(t) = &rgb_icc {
                    t.apply_rgb(&mut scratch);
                }
                downsampler.push_rgb_row(&scratch)
            }
            png::ColorType::GrayscaleAlpha => {
                for (&[g, a], dst) in row_buf.as_chunks::<2>().0.iter().zip(scratch.as_chunks_mut::<4>().0) {
                    *dst = [g, g, g, a];
                }
                if let Some(t) = &rgba_icc {
                    t.apply_rgba(&mut scratch);
                }
                downsampler.push_rgba_row(&scratch)
            }
            png::ColorType::Indexed => unreachable!(),
        };
        if let Err(e) = push_res {
            return ScaledDecodeOutcome::Decoded(Err(e));
        }
    }

    if !alive() {
        return ScaledDecodeOutcome::Cancelled;
    }
    // Drain trailing chunks (e.g. post-IDAT `eXIf`), ignoring harmless EOF after IEND.
    reader.finish().ok();
    let orientation = reader
        .info()
        .exif_metadata
        .as_deref()
        .and_then(crate::image_crate::metadata::Orientation::from_exif_chunk)
        .unwrap_or(crate::image_crate::metadata::Orientation::NoTransforms);

    let (w, h, rgba) = match downsampler.finish() {
        Ok(v) => v,
        Err(e) => return ScaledDecodeOutcome::Decoded(Err(e)),
    };
    let (w, h, rgba) = match apply_orientation_rgba(w, h, rgba, orientation) {
        Ok(v) => v,
        Err(e) => return ScaledDecodeOutcome::Decoded(Err(e)),
    };
    if !budget.fits(w, h, 4) {
        return ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    ScaledDecodeOutcome::Decoded(Ok((w, h, rgba, gamut)))
}

#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg"))]
pub(crate) fn dct_scaled_side(full: u32, scale_eighths: u32) -> u32 {
    (full * scale_eighths).div_ceil(8)
}

/// DCT-scaled JPEG decode (1/8, 1/4, or 1/2) via `jpeg-decoder`, followed by linear-light
/// resampling to the exact target box and EXIF orientation on the small output.
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg"))]
pub(crate) fn decode_jpeg_scaled(
    bytes: &[u8],
    budget: ImageLimits,
    max_px: u32,
) -> ScaledDecodeOutcome {
    let mut decoder = jpeg_decoder::Decoder::new(Cursor::new(bytes));
    if decoder.read_info().is_err() {
        return ScaledDecodeOutcome::Fallback;
    }
    let Some(info) = decoder.info() else {
        return ScaledDecodeOutcome::Fallback;
    };
    let (src_w, src_h) = (u32::from(info.width), u32::from(info.height));
    if !budget.source_fits_dimensions(src_w, src_h) {
        return ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    let (target_w, target_h) = scaled_dimensions(src_w, src_h, max_px);
    if !budget.fits(target_w, target_h, 4) {
        return ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    if info.coding_process == jpeg_decoder::CodingProcess::Lossless
        || !matches!(info.pixel_format, jpeg_decoder::PixelFormat::RGB24 | jpeg_decoder::PixelFormat::L8)
    {
        return ScaledDecodeOutcome::Fallback;
    }
    let Some(scale_eighths) = [1u32, 2, 4].into_iter().find(|&s| {
        dct_scaled_side(src_w, s) >= target_w && dct_scaled_side(src_h, s) >= target_h
    }) else {
        return ScaledDecodeOutcome::Fallback;
    };

    let req_w = dct_scaled_side(src_w, scale_eighths).min(u32::from(u16::MAX)) as u16;
    let req_h = dct_scaled_side(src_h, scale_eighths).min(u32::from(u16::MAX)) as u16;
    let (dw, dh) = match decoder.scale(req_w, req_h) {
        Ok(dims) => (u32::from(dims.0), u32::from(dims.1)),
        Err(_) => return ScaledDecodeOutcome::Fallback,
    };
    if dw < target_w || dh < target_h {
        return ScaledDecodeOutcome::Fallback;
    }

    // Check working memory before `decode()`: DCT-scaled output buffer for sequential JPEGs, plus
    // full-frame DCT coefficient buffers for progressive JPEGs.
    let bpp = info.pixel_format.pixel_bytes() as u64;
    let Some(dct_bytes) = u64::from(dw).checked_mul(u64::from(dh)).and_then(|n| n.checked_mul(bpp)) else {
        return ScaledDecodeOutcome::Decoded(Err(over_budget()));
    };
    if dct_bytes > budget.max_source_alloc() {
        return ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    if info.coding_process == jpeg_decoder::CodingProcess::DctProgressive {
        let coeff_bytes = u64::from(src_w)
            .checked_mul(u64::from(src_h))
            .and_then(|n| n.checked_mul(bpp))
            .and_then(|n| n.checked_mul(2));
        if coeff_bytes.is_none_or(|b| b > budget.max_source_alloc()) {
            return ScaledDecodeOutcome::Decoded(Err(over_budget()));
        }
    }

    let mut raw = match decoder.decode() {
        Ok(raw) => raw,
        Err(e) => return ScaledDecodeOutcome::Decoded(Err(ImageError(e.to_string()))),
    };
    let orientation = decoder
        .exif_data()
        .and_then(crate::image_crate::metadata::Orientation::from_exif_chunk)
        .unwrap_or(crate::image_crate::metadata::Orientation::NoTransforms);
    let icc = decoder.icc_profile();

    let (w, h, rgba, gamut) = match info.pixel_format {
        jpeg_decoder::PixelFormat::RGB24 => {
            let gamut = icc::apply_rgb(icc.as_deref(), None, &mut raw);
            match crate::mips::downsample_rgb_to_rgba_with_max_source(
                dw,
                dh,
                &raw,
                target_w,
                target_h,
                budget.max_source_side(),
            ) {
                Ok((rw, rh, rgba)) => (rw, rh, rgba, gamut),
                Err(e) => return ScaledDecodeOutcome::Decoded(Err(e)),
            }
        }
        jpeg_decoder::PixelFormat::L8 => {
            let mut rgb = Vec::new();
            let Some(rgb_len) = (dw as usize).checked_mul(dh as usize).and_then(|n| n.checked_mul(3)) else {
                return ScaledDecodeOutcome::Decoded(Err(over_budget()));
            };
            if rgb.try_reserve_exact(rgb_len).is_err() {
                return ScaledDecodeOutcome::Decoded(Err(over_budget()));
            }
            for &g in &raw {
                rgb.extend_from_slice(&[g, g, g]);
            }
            drop(raw);
            let gamut = icc::apply_rgb(icc.as_deref(), None, &mut rgb);
            match crate::mips::downsample_rgb_to_rgba_with_max_source(
                dw,
                dh,
                &rgb,
                target_w,
                target_h,
                budget.max_source_side(),
            ) {
                Ok((rw, rh, rgba)) => (rw, rh, rgba, gamut),
                Err(e) => return ScaledDecodeOutcome::Decoded(Err(e)),
            }
        }
        jpeg_decoder::PixelFormat::L16 | jpeg_decoder::PixelFormat::CMYK32 => unreachable!(),
    };

    let (w, h, rgba) = match apply_orientation_rgba(w, h, rgba, orientation) {
        Ok(v) => v,
        Err(e) => return ScaledDecodeOutcome::Decoded(Err(e)),
    };
    if !budget.fits(w, h, 4) {
        return ScaledDecodeOutcome::Decoded(Err(over_budget()));
    }
    ScaledDecodeOutcome::Decoded(Ok((w, h, rgba, gamut)))
}

/// Computes the exact upright `createImageBitmap` resize target `(resize_w, resize_h)` for web
/// scaled loads when the container header gives unambiguous upright dimensions, and verifies that
/// the scaled output fits `limits.fits(nw, nh, 4)` before browser decoding starts.
///
/// Returns `Ok(Some((nw, nh)))` when `createImageBitmap` can safely resize directly to `(nw, nh)`,
/// `Ok(None)` when the image needs no downscaling or orientation is container-dependent (in which
/// case JS falls back to decoding within `max_source_side` and scaling on canvas), or `Err` when
/// the scaled output violates `limits`.
#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
pub(crate) fn web_resize_target(
    bytes: &[u8],
    max_px: u32,
    limits: ImageLimits,
) -> Result<Option<(u32, u32)>, ImageError> {
    let Some([w, h]) = crate::probe::web_upright_dimensions(bytes) else {
        return Ok(None);
    };
    let (nw, nh) = scaled_dimensions(w, h, max_px);
    if !limits.fits(nw, nh, 4) {
        return Err(ImageError(format!("{nw}×{nh} exceeds maximum decoded size")));
    }
    Ok(((nw, nh) != (w, h)).then_some((nw, nh)))
}
