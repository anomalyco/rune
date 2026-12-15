//! Memory-bounded scaled decoding for large rasters:
//! - Row-streamed linear-light area resampling for non-interlaced PNGs (avoids allocating a
//!   full-size source RGBA buffer, so 50–200 MP PNGs decode within the default 256 MiB cap).
//! - Direct RGB8 JPEG decoding via `zune-jpeg` when downscaling, avoiding a full-size RGBA8
//!   intermediate buffer while applying APP2 ICC and EXIF orientation on the small output.
//! - Web preflight resize-target computation so `createImageBitmap` can decode directly to the
//!   target box on `wasm32`.

#[cfg(feature = "png")]
use std::io::Cursor;

#[cfg(feature = "png")]
use crate::icc;
#[cfg(any(
    test,
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
use crate::mips::{
    AxisWeights, accum_vert_opaque, accum_vert_rgba, emit_opaque_row, emit_rgba_row,
    horiz_opaque_rgb, horiz_opaque_rgba, horiz_rgba,
};
#[cfg(any(
    test,
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
use crate::MAX_SIDE;
#[cfg(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg")))]
use crate::mips::ResizeTarget;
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

/// Outcome of a codec-specific bounded scaled decode attempt (used by `cover.rs`).
#[cfg(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg")))]
#[allow(dead_code)]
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

/// Outcome of a codec-specific resized/scaled decode attempt carrying [`crate::decode::StillRaster`].
#[cfg(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg")))]
pub(crate) enum ResizedDecodeOutcome {
    Decoded(Result<crate::decode::StillRaster, ImageError>),
    Cancelled,
    Fallback,
}

#[cfg(any(
    test,
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
enum RowAccum {
    Opaque {
        horiz: Vec<[u32; 3]>,
        vert: Vec<[u64; 3]>,
    },
    Rgba {
        horiz: Vec<[u32; 4]>,
        vert: Vec<[u64; 4]>,
    },
}

/// Separable row-by-row 15-bit fixed-point linear-light area resampler.
///
/// Consumes source rows sequentially (`0..src_h`) and emits straight-alpha sRGB RGBA8 output rows
/// (`0..dst_h`), holding only `O(dst_w)` scratch accumulators plus the final `(dst_w × dst_h × 4)`
/// output buffer. Shares the exact fixed-point kernels used by `mips::area`.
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
    x_weights: AxisWeights,
    y_weights: AxisWeights,
    accum: RowAccum,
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
        let accum = if opaque {
            RowAccum::Opaque { horiz: vec![[0; 3]; nw], vert: vec![[0; 3]; nw] }
        } else {
            RowAccum::Rgba { horiz: vec![[0; 4]; nw], vert: vec![[0; 4]; nw] }
        };
        Ok(Self {
            src_w,
            src_h,
            dst_w,
            dst_h,
            x_weights: AxisWeights::try_new(src_w, dst_w)?,
            y_weights: AxisWeights::try_new(src_h, dst_h)?,
            accum,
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
        match &mut self.accum {
            RowAccum::Opaque { horiz, .. } => {
                horiz_opaque_rgb(pixels, &self.x_weights, horiz);
            }
            RowAccum::Rgba { horiz, .. } => {
                let mut tmp = Vec::with_capacity(pixels.len());
                for p in pixels {
                    tmp.push([p[0], p[1], p[2], 255]);
                }
                horiz_rgba(&tmp, &self.x_weights, horiz);
            }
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
        match &mut self.accum {
            RowAccum::Opaque { horiz, .. } => {
                horiz_opaque_rgba(pixels, &self.x_weights, horiz);
            }
            RowAccum::Rgba { horiz, .. } => {
                horiz_rgba(pixels, &self.x_weights, horiz);
            }
        }
        self.accumulate_row();
        Ok(())
    }

    fn accumulate_row(&mut self) {
        let sy = self.rows_fed;
        self.rows_fed += 1;
        while self.cur_y < self.dst_h {
            let span = self.y_weights.span(self.cur_y as usize);
            if sy < span.start {
                break;
            }
            let end = span.start + span.len;
            if sy < end {
                let wy = self.y_weights.weights(span)[(sy - span.start) as usize];
                if wy > 0 {
                    match &mut self.accum {
                        RowAccum::Opaque { horiz, vert } => accum_vert_opaque(horiz, wy, vert),
                        RowAccum::Rgba { horiz, vert } => accum_vert_rgba(horiz, wy, vert),
                    }
                }
            }
            if sy + 1 >= end || self.rows_fed == self.src_h {
                match &mut self.accum {
                    RowAccum::Opaque { vert, .. } => {
                        emit_opaque_row(vert, &mut self.out);
                        vert.fill([0; 3]);
                    }
                    RowAccum::Rgba { vert, .. } => {
                        emit_rgba_row(vert, &mut self.out);
                        vert.fill([0; 4]);
                    }
                }
                self.cur_y += 1;
            } else {
                break;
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

/// Scans a PNG datastream's chunks (pre- or post-`IDAT`) for an `eXIf` chunk until `IEND`.
///
/// Each chunk advances `pos` by at least 12 bytes, so the loop is strictly bounded by
/// `bytes.len()` and never misses late `eXIf` chunks in still PNG or APNG files. Returns
/// `Some(orientation)` when `eXIf` is found or `IEND` is reached cleanly, or `None` on
/// malformed or truncated chunk framing.
#[cfg(any(
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
pub(crate) fn png_exif_orientation_checked(
    bytes: &[u8],
) -> Option<crate::decode::orient::Orientation> {
    use crate::decode::orient::Orientation;
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return None;
    }
    let mut pos = 8usize;
    while let Some(header) = bytes.get(pos..pos + 12) {
        let len = u32::from_be_bytes([header[0], header[1], header[2], header[3]]) as usize;
        let kind = &header[4..8];
        let data_end = (pos + 8).checked_add(len)?;
        let next = data_end.checked_add(4)?;
        if next > bytes.len() {
            return None;
        }
        if kind == b"eXIf" {
            return Some(
                Orientation::from_exif_chunk(&bytes[pos + 8..data_end])
                    .unwrap_or(Orientation::NoTransforms),
            );
        }
        if kind == b"IEND" {
            return Some(Orientation::NoTransforms);
        }
        pos = next;
    }
    None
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
pub(crate) fn png_exif_orientation(bytes: &[u8]) -> crate::decode::orient::Orientation {
    png_exif_orientation_checked(bytes).unwrap_or(crate::decode::orient::Orientation::NoTransforms)
}

/// Scans a RIFF WebP container (bounded to 4096 chunks) for an `EXIF` chunk and returns its EXIF
/// orientation, or `NoTransforms` when absent or malformed.
#[cfg(all(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "svg-raster"), feature = "webp"))]
pub(crate) fn webp_exif_orientation(bytes: &[u8]) -> crate::decode::orient::Orientation {
    use crate::decode::orient::Orientation;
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

/// Applies an EXIF [`crate::decode::orient::Orientation`] to a straight-alpha RGBA8 buffer.
#[cfg(any(
    test,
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
    orientation: crate::decode::orient::Orientation,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    orientation.apply_rgba(w, h, rgba)
}

/// Row-streamed non-interlaced PNG decode directly into [`RowDownsampler`], deferring ICC
/// conversion onto the smaller downscaled target buffer.
#[cfg(feature = "png")]
pub(crate) fn decode_png_scaled(
    bytes: &[u8],
    budget: ImageLimits,
    resize: ResizeTarget,
    alive: &dyn Fn() -> bool,
) -> ResizedDecodeOutcome {
    if !alive() {
        return ResizedDecodeOutcome::Cancelled;
    }
    let png_limit = usize::try_from(budget.max_source_alloc()).unwrap_or(usize::MAX);
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: png_limit });
    decoder.set_ignore_text_chunk(true);
    decoder.set_transformations(png::Transformations::normalize_to_color8());

    let (dw, dh, interlaced) = match decoder.read_header_info() {
        Ok(info) => (info.width, info.height, info.interlaced),
        Err(e) => return ResizedDecodeOutcome::Decoded(Err(ImageError(e.to_string()))),
    };
    if !budget.source_fits_dimensions(dw, dh) {
        return ResizedDecodeOutcome::Decoded(Err(over_budget()));
    }
    let Some(pre_orientation) = png_exif_orientation_checked(bytes) else {
        return ResizedDecodeOutcome::Fallback;
    };
    let sensor_target = resize.for_sensor_orientation(crate::decode::swaps_axes(pre_orientation));
    let (target_w, target_h) = sensor_target.dimensions(dw, dh);
    if !budget.fits(target_w, target_h, 4) {
        return ResizedDecodeOutcome::Decoded(Err(over_budget()));
    }
    if interlaced || (target_w, target_h) == (dw, dh) {
        return ResizedDecodeOutcome::Fallback;
    }

    let mut reader = match decoder.read_info() {
        Ok(r) => r,
        Err(e) => return ResizedDecodeOutcome::Decoded(Err(ImageError(e.to_string()))),
    };
    let (color_type, bit_depth) = reader.output_color_type();
    if bit_depth != png::BitDepth::Eight {
        return ResizedDecodeOutcome::Fallback;
    }
    let Some(row_bytes) = reader.output_line_size(dw) else {
        return ResizedDecodeOutcome::Decoded(Err(over_budget()));
    };
    if (row_bytes as u64) > budget.max_source_alloc() {
        return ResizedDecodeOutcome::Decoded(Err(over_budget()));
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
    // Classify ICC before resampling: untagged, sRGB, and Display P3 profiles keep pixels
    // untouched (`None` transform); `Convert` profiles (such as Linear RGB or Adobe RGB) convert
    // to sRGB before linear-light downsampling so the resampler never applies sRGB decoding to a
    // non-sRGB transfer curve.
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
        Err(e) => return ResizedDecodeOutcome::Decoded(Err(e)),
    };
    let mut row_buf = Vec::new();
    if row_buf.try_reserve_exact(row_bytes).is_err() {
        return ResizedDecodeOutcome::Decoded(Err(over_budget()));
    }
    row_buf.resize(row_bytes, 0);

    let scratch_len = match color_type {
        png::ColorType::Grayscale => (dw as usize).checked_mul(3),
        png::ColorType::GrayscaleAlpha => (dw as usize).checked_mul(4),
        png::ColorType::Rgb | png::ColorType::Rgba => Some(0),
        png::ColorType::Indexed => return ResizedDecodeOutcome::Fallback,
    };
    let Some(scratch_len) = scratch_len else {
        return ResizedDecodeOutcome::Decoded(Err(over_budget()));
    };
    if (scratch_len as u64) > budget.max_source_alloc() {
        return ResizedDecodeOutcome::Decoded(Err(over_budget()));
    }
    let mut scratch = Vec::new();
    if scratch_len > 0 {
        if scratch.try_reserve_exact(scratch_len).is_err() {
            return ResizedDecodeOutcome::Decoded(Err(over_budget()));
        }
        scratch.resize(scratch_len, 0);
    }

    for row_idx in 0..dh {
        if row_idx % 64 == 0 && !alive() {
            return ResizedDecodeOutcome::Cancelled;
        }
        match reader.read_row(&mut row_buf) {
            Ok(Some(_)) => {}
            Ok(None) => {
                return ResizedDecodeOutcome::Decoded(Err(ImageError(
                    "PNG ended before all rows were decoded".into(),
                )));
            }
            Err(e) => return ResizedDecodeOutcome::Decoded(Err(ImageError(e.to_string()))),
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
            return ResizedDecodeOutcome::Decoded(Err(e));
        }
    }

    if !alive() {
        return ResizedDecodeOutcome::Cancelled;
    }
    // Drain trailing chunks (e.g. post-IDAT `eXIf`), ignoring harmless EOF after IEND.
    reader.finish().ok();
    let orientation = if pre_orientation != crate::decode::orient::Orientation::NoTransforms {
        pre_orientation
    } else {
        reader
            .info()
            .exif_metadata
            .as_deref()
            .and_then(crate::decode::orient::Orientation::from_exif_chunk)
            .unwrap_or(crate::decode::orient::Orientation::NoTransforms)
    };

    let (w, h, rgba) = match downsampler.finish() {
        Ok(v) => v,
        Err(e) => return ResizedDecodeOutcome::Decoded(Err(e)),
    };
    let (w, h, rgba) = match apply_orientation_rgba(w, h, rgba, orientation) {
        Ok(v) => v,
        Err(e) => return ResizedDecodeOutcome::Decoded(Err(e)),
    };
    if !budget.fits(w, h, 4) {
        return ResizedDecodeOutcome::Decoded(Err(over_budget()));
    }
    let intrinsic = crate::decode::oriented_intrinsic(dw, dh, orientation, Some(resize));
    ResizedDecodeOutcome::Decoded(Ok(crate::decode::StillRaster {
        width: w,
        height: h,
        rgba,
        gamut,
        intrinsic,
    }))
}

/// Direct RGB8 scaled JPEG decode via `zune-jpeg`, resampling directly to RGBA8 at `(target_w,
/// target_h)`, applying APP2 ICC and EXIF orientation on the small output buffer, and polling
/// `alive` mid-decode.
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg"))]
pub(crate) fn decode_jpeg_scaled(
    bytes: &[u8],
    budget: ImageLimits,
    resize: ResizeTarget,
    alive: &dyn Fn() -> bool,
) -> ResizedDecodeOutcome {
    match crate::decode::decode_still_raster_alive(bytes, budget, Some(resize), alive) {
        Some(res) => ResizedDecodeOutcome::Decoded(res),
        None => ResizedDecodeOutcome::Cancelled,
    }
}

/// Computes the exact upright `createImageBitmap` resize target `(resize_w, resize_h)` for web
/// scaled loads when the container header gives unambiguous upright dimensions, and verifies that
/// the scaled output fits `limits.fits(nw, nh, 4)` before browser decoding starts.
///
/// Returns `Ok(Some((nw, nh)))` when `createImageBitmap` can safely resize directly to `(nw, nh)`,
/// `Ok(None)` when the image needs no downscaling or orientation is container-dependent (in which
/// case JS falls back to decoding within `max_source_side` and scaling on canvas), or `Err` when
/// the scaled output violates `limits`.
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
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

/// Computes the SVG rasterization longest-side target for `resize`, covering both axes on
/// `SurfaceFit::Fill` / `SurfaceFit::Stretch` and fitting inside the target box on
/// `SurfaceFit::Fit`.
fn svg_target_px(bytes: &[u8], target: crate::mips::ResizeTarget, limits: ImageLimits) -> u32 {
    if !target.preserve_intrinsic {
        return target.max_px();
    }
    let Ok((iw, ih)) = crate::svg::svg_preflight_dimensions(bytes, limits) else {
        return target.max_px();
    };
    if iw == 0 || ih == 0 {
        return target.max_px();
    }
    let (iwf, ihf) = (f64::from(iw), f64::from(ih));
    let (twf, thf) = (f64::from(target.width), f64::from(target.height));
    let scale = match target.fit {
        crate::place::SurfaceFit::Fit => (twf / iwf).min(thf / ihf),
        crate::place::SurfaceFit::Fill | crate::place::SurfaceFit::Stretch => {
            (twf / iwf).max(thf / ihf)
        }
    };
    (iwf.max(ihf) * scale).round().clamp(1.0, f64::from(crate::MAX_SIDE)) as u32
}

/// Rasterizes an SVG/SVGZ for `target` (`Fit`/`Fill`/`Stretch`), preserving document
/// `intrinsic_size` and stretching to exact `[target.width, target.height]` for
/// `SurfaceFit::Stretch`.
pub(crate) fn decode_svg_resized_alive(
    bytes: &[u8],
    target: crate::mips::ResizeTarget,
    limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> Option<Result<crate::Decoded, ImageError>> {
    let svg_px = svg_target_px(bytes, target, limits);
    let (mut w, mut h, intrinsic, mut rgba) =
        match crate::svg::svg_rgba_with_size_and_limits(bytes, svg_px, limits) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
    if !alive() {
        return None;
    }
    if target.preserve_intrinsic && target.fit == crate::place::SurfaceFit::Stretch {
        let (tw, th) = (target.width, target.height);
        if !limits.fits(tw, th, 4) {
            return Some(Err(ImageError("image exceeds pixel budget".into())));
        }
        if (w, h) != (tw, th) {
            let max_src = limits.max_source_side().max(w).max(h);
            let (rw, rh, stretched) = match crate::mips::downsample_rgba_to_with_max_source_alive(
                w, h, rgba, tw, th, max_src, alive,
            )? {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            w = rw;
            h = rh;
            rgba = stretched;
        }
    }
    crate::mips::mip_chain_with_options_alive(
        w,
        h,
        &rgba,
        Some(intrinsic),
        crate::ColorGamut::Srgb,
        limits.mips(),
        alive,
    )
}
