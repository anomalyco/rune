//! Memory-bounded scaled decoding for large rasters:
//! - Row-streamed linear-light area resampling for non-interlaced PNGs (avoids allocating a
//!   full-size source RGBA buffer, so 50–200 MP PNGs decode within the default 256 MiB cap).
//! - Row-streamed RGB8 JPEG decoding via `rune-jpeg` directly into `RowDownsampler` when
//!   downscaling, avoiding a full-size source buffer while applying APP2 ICC per row before
//!   linear-light resampling and EXIF orientation on the small output.
//! - Web preflight resize-target computation so `createImageBitmap` can decode directly to the
//!   target box on `wasm32`.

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

    /// Feeds one opaque sRGB RGB8 source row (`src_w * 3` bytes), skipping horizontal work when
    /// the row carries zero weight in every output span while still advancing and flushing rows.
    pub(crate) fn push_rgb_row(&mut self, row: &[u8]) -> Result<(), ImageError> {
        if self.rows_fed >= self.src_h || row.len() != self.src_w as usize * 3 {
            return Err(ImageError("RGB row length or count mismatch".into()));
        }
        if self.next_row_has_weight() {
            let pixels = row.as_chunks::<3>().0;
            match &mut self.accum {
                RowAccum::Opaque { horiz, .. } => {
                    horiz_opaque_rgb(pixels, &self.x_weights, horiz);
                }
                RowAccum::Rgba { horiz, .. } => {
                    self.x_weights.horiz_rgb_into_rgba(pixels, horiz);
                }
            }
        }
        self.accumulate_row();
        Ok(())
    }

    /// Feeds one straight-alpha sRGB RGBA8 source row (`src_w * 4` bytes), skipping horizontal work
    /// when the row carries zero weight in every output span while still advancing and flushing.
    pub(crate) fn push_rgba_row(&mut self, row: &[u8]) -> Result<(), ImageError> {
        if self.rows_fed >= self.src_h || row.len() != self.src_w as usize * 4 {
            return Err(ImageError("RGBA row length or count mismatch".into()));
        }
        if self.next_row_has_weight() {
            let pixels = row.as_chunks::<4>().0;
            match &mut self.accum {
                RowAccum::Opaque { horiz, .. } => {
                    horiz_opaque_rgba(pixels, &self.x_weights, horiz);
                }
                RowAccum::Rgba { horiz, .. } => {
                    horiz_rgba(pixels, &self.x_weights, horiz);
                }
            }
        }
        self.accumulate_row();
        Ok(())
    }

    /// Returns `true` if the next source row (`self.rows_fed`) has a non-zero weight in at least
    /// one output row visited by [`Self::accumulate_row`].
    #[cfg_attr(not(any(feature = "png", all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "jpeg", feature = "exr")))), allow(dead_code))]
    #[inline]
    fn next_row_has_weight(&self) -> bool {
        let (sy, next_fed) = (self.rows_fed, self.rows_fed + 1);
        let mut y = self.cur_y;
        while y < self.dst_h {
            let span = self.y_weights.span(y as usize);
            if sy < span.start {
                break;
            }
            let end = span.start + span.len;
            if sy < end && self.y_weights.weights(span)[(sy - span.start) as usize] > 0 {
                return true;
            }
            if next_fed >= end || next_fed == self.src_h {
                y += 1;
            } else {
                break;
            }
        }
        false
    }

    /// Feeds one validated opaque packed indexed scanline (`bit_depth` in `{1, 2, 4, 8}`,
    /// MSB-first) using a pre-linearized sRGB palette, skipping horizontal work on zero-weight rows.
    #[cfg(feature = "png")]
    pub(crate) fn push_indexed_row(
        &mut self,
        row: &[u8],
        bit_depth: u8,
        lin_pal: &[[u16; 3]; 256],
    ) -> Result<(), ImageError> {
        let expected = (self.src_w as usize).div_ceil(8 / usize::from(bit_depth));
        if self.rows_fed >= self.src_h || row.len() != expected {
            return Err(ImageError("indexed row length or count mismatch".into()));
        }
        if self.next_row_has_weight() {
            match &mut self.accum {
                RowAccum::Opaque { horiz, .. } => {
                    self.x_weights.horiz_opaque_indexed(row, bit_depth, lin_pal, horiz);
                }
                RowAccum::Rgba { .. } => {
                    return Err(ImageError("indexed fast path requires opaque downsampler".into()));
                }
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

    #[cfg(test)]
    #[allow(dead_code)]
    pub(crate) fn set_y_weights_for_test(&mut self, y_weights: AxisWeights) {
        self.y_weights = y_weights;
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
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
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

/// Checks that all `width` active MSB-first palette indices in `row` are `< palette_len`,
/// ignoring trailing padding bits when `width` is not byte-aligned.
#[cfg(feature = "png")]
#[inline]
fn indexed_row_valid(bit_depth: u8, palette_len: usize, width: usize, row: &[u8]) -> bool {
    if palette_len >= (1usize << bit_depth) {
        return true;
    }
    let lim = palette_len as u8;
    match bit_depth {
        1 => {
            let (full, rem) = (width >> 3, width & 7);
            row[..full].iter().all(|&b| b == 0) && (rem == 0 || (row[full] >> (8 - rem)) == 0)
        }
        2 => {
            let (full, rem) = (width >> 2, width & 3);
            row[..full].iter().all(|&b| {
                (b >> 6) < lim && ((b >> 4) & 3) < lim && ((b >> 2) & 3) < lim && (b & 3) < lim
            }) && (0..rem).all(|k| ((row[full] >> (6 - 2 * k)) & 3) < lim)
        }
        4 => {
            let (full, rem) = (width >> 1, width & 1);
            row[..full].iter().all(|&b| (b >> 4) < lim && (b & 15) < lim)
                && (rem == 0 || (row[full] >> 4) < lim)
        }
        8 => row[..width].iter().all(|&idx| idx < lim),
        _ => false,
    }
}

/// Row-streamed non-interlaced PNG decode directly into [`RowDownsampler`], deferring ICC
/// conversion onto the smaller downscaled target buffer.
///
/// 16-bit PNG samples are rounded to 8 bits via `(v + 128) / 257` (nearest-integer PNG spec
/// scaling, matching still PNG decode) rather than truncated to the high byte.
#[cfg(feature = "png")]
pub(crate) fn decode_png_scaled(
    bytes: &[u8],
    budget: ImageLimits,
    resize: ResizeTarget,
    alive: &dyn Fn() -> bool,
) -> ResizedDecodeOutcome {
    use rune_codecs::png::{BitDepth, ColorType, InterlaceMethod, PngStreamReader, read_header};
    use rune_codecs::{AlphaMode, CodecError, DecodeLimits};

    if !alive() {
        return ResizedDecodeOutcome::Cancelled;
    }
    let header = match read_header(bytes) {
        Ok(h) => h,
        Err(e) => return ResizedDecodeOutcome::Decoded(Err(ImageError(e.to_string()))),
    };
    let (dw, dh) = (header.width, header.height);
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
    if header.interlace == InterlaceMethod::Adam7 || (target_w, target_h) == (dw, dh) {
        return ResizedDecodeOutcome::Fallback;
    }

    let max_alloc = budget.max_source_alloc();
    let map_err = |e: CodecError| match e {
        CodecError::DimensionsExceeded { .. }
        | CodecError::PixelsExceeded { .. }
        | CodecError::MemoryLimitExceeded { .. }
        | CodecError::OutOfMemory => over_budget(),
        other => ImageError(other.to_string()),
    };
    let png_limits = DecodeLimits::new(
        budget.max_source_side(),
        budget.max_source_side(),
        budget.max_source_pixels(),
        usize::try_from(max_alloc.saturating_add(1)).unwrap_or(usize::MAX),
    );
    let mut reader = match PngStreamReader::new(bytes, png_limits) {
        Ok(r) => r,
        Err(e) => return ResizedDecodeOutcome::Decoded(Err(map_err(e))),
    };
    let opaque = reader.info().is_opaque();
    let bpp = if opaque { 3usize } else { 4usize };
    let Some(row_bytes) = (dw as usize).checked_mul(bpp) else {
        return ResizedDecodeOutcome::Decoded(Err(over_budget()));
    };
    if (row_bytes as u64) > max_alloc {
        return ResizedDecodeOutcome::Decoded(Err(over_budget()));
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
    // Classify ICC before resampling: untagged, sRGB, and Display P3 profiles keep pixels
    // untouched (`None` transform); `Convert` profiles (such as Linear RGB or Adobe RGB) convert
    // to sRGB before linear-light downsampling so the resampler never applies sRGB decoding to a
    // non-sRGB transfer curve.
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
    let orientation = if pre_orientation != crate::decode::orient::Orientation::NoTransforms {
        pre_orientation
    } else {
        reader
            .info()
            .exif
            .as_deref()
            .and_then(crate::decode::orient::Orientation::from_exif_chunk)
            .unwrap_or(crate::decode::orient::Orientation::NoTransforms)
    };

    let mut downsampler = match RowDownsampler::new(dw, dh, target_w, target_h, opaque) {
        Ok(d) => d,
        Err(e) => return ResizedDecodeOutcome::Decoded(Err(e)),
    };
    let indexed_fast = if opaque && rgb_icc.is_none() {
        let info = reader.info();
        let bits = match info.bit_depth {
            BitDepth::One | BitDepth::Two | BitDepth::Four | BitDepth::Eight
                if info.color_type == ColorType::Indexed && !info.interlaced() =>
            {
                Some(info.bit_depth.bits())
            }
            _ => None,
        };
        bits.zip(info.palette.as_deref().filter(|p| !p.is_empty() && p.len() <= 256))
            .map(|(b, pal)| (b, AxisWeights::linearize_palette(pal), pal.len()))
    } else {
        None
    };

    if let Some((bits, lin_pal, palette_len)) = indexed_fast {
        let width = dw as usize;
        for row_idx in 0..dh {
            if row_idx % 64 == 0 && !alive() {
                return ResizedDecodeOutcome::Cancelled;
            }
            let raw = match reader.next_row_raw() {
                Ok(Some(row)) => row,
                Ok(None) => {
                    return ResizedDecodeOutcome::Decoded(Err(ImageError(
                        "PNG ended before all rows were decoded".into(),
                    )));
                }
                Err(e) => return ResizedDecodeOutcome::Decoded(Err(map_err(e))),
            };
            if !indexed_row_valid(bits, palette_len, width, raw) {
                return ResizedDecodeOutcome::Decoded(Err(map_err(CodecError::InvalidPalette)));
            }
            if let Err(e) = downsampler.push_indexed_row(raw, bits, &lin_pal) {
                return ResizedDecodeOutcome::Decoded(Err(e));
            }
        }
    } else {
        let mut row_buf = Vec::new();
        if row_buf.try_reserve_exact(row_bytes).is_err() {
            return ResizedDecodeOutcome::Decoded(Err(over_budget()));
        }
        row_buf.resize(row_bytes, 0);

        for row_idx in 0..dh {
            if row_idx % 64 == 0 && !alive() {
                return ResizedDecodeOutcome::Cancelled;
            }
            let read_res = if opaque {
                reader.next_row_rgb8(&mut row_buf)
            } else {
                reader.next_row_rgba8(AlphaMode::Straight, &mut row_buf)
            };
            match read_res {
                Ok(true) => {}
                Ok(false) => {
                    return ResizedDecodeOutcome::Decoded(Err(ImageError(
                        "PNG ended before all rows were decoded".into(),
                    )));
                }
                Err(e) => return ResizedDecodeOutcome::Decoded(Err(map_err(e))),
            }
            let push_res = if opaque {
                if let Some(t) = &rgb_icc {
                    t.apply_rgb(&mut row_buf);
                }
                downsampler.push_rgb_row(&row_buf)
            } else {
                if let Some(t) = &rgba_icc {
                    t.apply_rgba(&mut row_buf);
                }
                downsampler.push_rgba_row(&row_buf)
            };
            if let Err(e) = push_res {
                return ResizedDecodeOutcome::Decoded(Err(e));
            }
        }
    }

    if !alive() {
        return ResizedDecodeOutcome::Cancelled;
    }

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

/// Row-streamed RGB8 scaled JPEG decode via `rune-jpeg`, resampling directly into RGBA8 at
/// `(target_w, target_h)`, applying APP2 ICC per row before resampling, applying EXIF orientation
/// on the small output buffer, and polling `alive` every 64 rows.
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
/// `SurfaceFit::Fill` / `SurfaceFit::Stretch`, fitting inside the target box on
/// `SurfaceFit::Fit`, and capping at the default preflight raster size on `SurfaceFit::ScaleDown`.
fn svg_target_px(
    bytes: &[u8],
    target: crate::mips::ResizeTarget,
    limits: ImageLimits,
    fonts: &crate::cache::SvgFontSnapshot,
) -> u32 {
    if !target.preserve_intrinsic {
        return target.max_px();
    }
    let Ok((iw, ih)) = crate::cache::svg_fonts::preflight_dimensions(bytes, limits, fonts) else {
        return target.max_px();
    };
    if iw == 0 || ih == 0 {
        return target.max_px();
    }
    let (iwf, ihf) = (f64::from(iw), f64::from(ih));
    let (twf, thf) = (f64::from(target.width), f64::from(target.height));
    let scale = match target.fit {
        crate::place::SurfaceFit::Fit => (twf / iwf).min(thf / ihf),
        crate::place::SurfaceFit::ScaleDown => (twf / iwf).min(thf / ihf).min(1.0),
        crate::place::SurfaceFit::Fill | crate::place::SurfaceFit::Stretch => {
            (twf / iwf).max(thf / ihf)
        }
    };
    (iwf.max(ihf) * scale).round().clamp(1.0, f64::from(crate::MAX_SIDE)) as u32
}

/// Rasterizes an SVG/SVGZ for `target` (`Fit`/`Fill`/`Stretch`/`ScaleDown`), preserving document
/// `intrinsic_size` and stretching to exact `[target.width, target.height]` for
/// `SurfaceFit::Stretch`.
pub(crate) fn decode_svg_resized_alive(
    bytes: &[u8],
    target: crate::mips::ResizeTarget,
    limits: ImageLimits,
    fonts: &crate::cache::SvgFontSnapshot,
    alive: &dyn Fn() -> bool,
) -> Option<Result<crate::Decoded, ImageError>> {
    let svg_px = svg_target_px(bytes, target, limits, fonts);
    let (mut w, mut h, intrinsic, mut rgba) =
        match crate::cache::svg_fonts::rgba_with_size_and_limits(bytes, svg_px, limits, fonts) {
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
    crate::mips::mip_chain_from_owned_alive(
        w,
        h,
        rgba,
        Some(intrinsic),
        crate::ColorGamut::Srgb,
        limits.mips(),
        alive,
    )
}
