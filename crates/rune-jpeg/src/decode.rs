//! Top-level JPEG decode entrypoints (`decode_info`, `decode_rgba8`, `decode_rgb8`, `decode_raw`,
//! and caller-buffer `*_into` / `*_with_options` variants), combining a zero-scratch `1×1` stack
//! fast path, a rolling 2-strip MCU-row streaming baseline path, and a full coefficient-buffer
//! path for progressive and non-interleaved multi-scan streams.

use alloc::vec::Vec;

use crate::color::{OutputFormat, UpsampleFilter, convert_row};
use crate::error::{DecodeLimits, JpegError, try_alloc_vec, try_alloc_zeroed_i16};
use crate::huffman::{BitReader, HuffmanTable, lookup_table};
use crate::info::{
    ColorSpace, Encoding, FrameHeader, JpegInfo, MAX_COMPONENTS, ScanHeader, infer_color_space,
};
use crate::markers::{DecoderState, NextSection, consume_soi, parse_until_scan};
use crate::render::{
    RowSink, StripBuffers, check_strip_pool_bytes, idct_mcu_row_from_coeffs,
    render_coeffs_general, run_rolling_strips,
};
use crate::scale::{IdctScale, decode_and_idct_sequential};
use crate::scan::{RestartState, decode_scan_into_coeffs};

/// Decode options combining resource [`DecodeLimits`] and chroma [`UpsampleFilter`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DecodeOptions {
    /// Dimension, pixel, byte, and scan-count limits enforced before allocating.
    pub limits: DecodeLimits,
    /// Chroma upsampling filter used when components are subsampled.
    pub upsample: UpsampleFilter,
}

impl DecodeOptions {
    /// Creates [`DecodeOptions`] with `limits` and the default [`UpsampleFilter::Triangle`].
    #[inline]
    pub const fn new(limits: DecodeLimits) -> Self {
        Self { limits, upsample: UpsampleFilter::Triangle }
    }

    /// Returns a copy of `self` with [`Self::upsample`] set to `upsample`.
    #[inline]
    pub const fn with_upsample(mut self, upsample: UpsampleFilter) -> Self {
        self.upsample = upsample;
        self
    }
}

/// Decoded JPEG metadata paired with tightly packed output pixels (top-to-bottom scanline order).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodedJpeg {
    /// Parsed frame metadata and extracted `APPn` payloads.
    pub info: JpegInfo,
    /// Tightly packed pixels (`width * height * channels` bytes).
    pub pixels: Vec<u8>,
}

/// Parses JPEG headers and `APPn` metadata (JFIF, Exif, reassembled `APP2` ICC profile, and Adobe
/// transform) without decoding pixels, validating dimensions and metadata budgets against `limits`.
pub fn decode_info(bytes: &[u8], limits: DecodeLimits) -> Result<JpegInfo, JpegError> {
    let mut pos = consume_soi(bytes)?;
    let mut state = DecoderState::new(limits, true);
    match parse_until_scan(bytes, &mut pos, None, &mut state)? {
        NextSection::Scan { .. } | NextSection::Eoi => state.build_info(bytes),
    }
}

/// Decodes a JPEG stream into opaque packed `RGBA8` (`width * height * 4` bytes, `A = 255`).
pub fn decode_rgba8(bytes: &[u8], limits: DecodeLimits) -> Result<DecodedJpeg, JpegError> {
    decode_alloc(bytes, DecodeOptions::new(limits), OutputFormat::Rgba8, true)
}

/// Decodes a JPEG stream into opaque packed `RGBA8` using explicit [`DecodeOptions`].
pub fn decode_rgba8_with_options(
    bytes: &[u8],
    options: DecodeOptions,
) -> Result<DecodedJpeg, JpegError> {
    decode_alloc(bytes, options, OutputFormat::Rgba8, true)
}

/// Decodes a JPEG stream into opaque packed `RGBA8` (`width * height * 4` bytes, `A = 255`)
/// without pre-zeroing the output buffer or allocating `icc_profile`/`exif` metadata.
/// Call [`decode_info`] first (or [`decode_rgba8`]) when metadata is needed.
pub fn decode_rgba8_pixels(bytes: &[u8], limits: DecodeLimits) -> Result<Vec<u8>, JpegError> {
    decode_alloc(bytes, DecodeOptions::new(limits), OutputFormat::Rgba8, false)
        .map(|decoded| decoded.pixels)
}

/// Decodes a JPEG stream directly into a caller-supplied `RGBA8` buffer (`width * height * 4`
/// bytes). The returned [`JpegInfo`] omits `icc_profile` and `exif` allocations; call
/// [`decode_info`] first (or [`decode_rgba8`]) when metadata is needed.
pub fn decode_rgba8_into(
    bytes: &[u8],
    limits: DecodeLimits,
    dst: &mut [u8],
) -> Result<JpegInfo, JpegError> {
    decode_into(bytes, DecodeOptions::new(limits), OutputFormat::Rgba8, dst)
}

/// Decodes a JPEG stream directly into a caller-supplied `RGBA8` buffer using explicit
/// [`DecodeOptions`].
pub fn decode_rgba8_into_with_options(
    bytes: &[u8],
    options: DecodeOptions,
    dst: &mut [u8],
) -> Result<JpegInfo, JpegError> {
    decode_into(bytes, options, OutputFormat::Rgba8, dst)
}

/// Decodes a JPEG stream into packed `RGB8` (`width * height * 3` bytes).
pub fn decode_rgb8(bytes: &[u8], limits: DecodeLimits) -> Result<DecodedJpeg, JpegError> {
    decode_alloc(bytes, DecodeOptions::new(limits), OutputFormat::Rgb8, true)
}

/// Decodes a JPEG stream into packed `RGB8` using explicit [`DecodeOptions`].
pub fn decode_rgb8_with_options(
    bytes: &[u8],
    options: DecodeOptions,
) -> Result<DecodedJpeg, JpegError> {
    decode_alloc(bytes, options, OutputFormat::Rgb8, true)
}

/// Decodes a JPEG stream into sequential packed `RGB8` rows (`y = 0..height`), invoking `on_row`
/// with `width * 3` bytes per scanline without allocating a full-frame pixel buffer.
///
/// Stops decoding immediately and returns the callback's error if `on_row` returns `Err`.
/// Omits `icc_profile` and `exif` allocations; call [`decode_info`] first for metadata.
pub fn decode_rgb8_rows<F>(
    bytes: &[u8],
    limits: DecodeLimits,
    on_row: F,
) -> Result<JpegInfo, JpegError>
where
    F: FnMut(&[u8]) -> Result<(), JpegError>,
{
    decode_rows(bytes, DecodeOptions::new(limits), OutputFormat::Rgb8, on_row)
}

/// Decodes a JPEG stream directly into a caller-supplied `RGB8` buffer (`width * height * 3`
/// bytes). Omits `icc_profile` and `exif` allocations; call [`decode_info`] first for metadata.
pub fn decode_rgb8_into(
    bytes: &[u8],
    limits: DecodeLimits,
    dst: &mut [u8],
) -> Result<JpegInfo, JpegError> {
    decode_into(bytes, DecodeOptions::new(limits), OutputFormat::Rgb8, dst)
}

/// Decodes a JPEG stream directly into a caller-supplied `RGB8` buffer using explicit
/// [`DecodeOptions`].
pub fn decode_rgb8_into_with_options(
    bytes: &[u8],
    options: DecodeOptions,
    dst: &mut [u8],
) -> Result<JpegInfo, JpegError> {
    decode_into(bytes, options, OutputFormat::Rgb8, dst)
}

/// Decodes a JPEG stream into upsampled native samples (`Gray` 1 bpp, `Rgb` 3 bpp, `YCbCr` 3 bpp,
/// `Cmyk` 4 bpp Adobe inverted, `Ycck` 4 bpp converted to Adobe inverted CMYK).
pub fn decode_raw(bytes: &[u8], limits: DecodeLimits) -> Result<DecodedJpeg, JpegError> {
    decode_alloc(bytes, DecodeOptions::new(limits), OutputFormat::Raw, true)
}

/// Decodes a JPEG stream into upsampled native/CMYK samples using explicit [`DecodeOptions`].
pub fn decode_raw_with_options(
    bytes: &[u8],
    options: DecodeOptions,
) -> Result<DecodedJpeg, JpegError> {
    decode_alloc(bytes, options, OutputFormat::Raw, true)
}

/// Decodes a JPEG stream directly into a caller-supplied native/CMYK buffer. Omits `icc_profile`
/// and `exif` allocations; call [`decode_info`] first for metadata.
pub fn decode_raw_into(
    bytes: &[u8],
    limits: DecodeLimits,
    dst: &mut [u8],
) -> Result<JpegInfo, JpegError> {
    decode_into(bytes, DecodeOptions::new(limits), OutputFormat::Raw, dst)
}

/// Decodes a JPEG stream directly into a caller-supplied native/CMYK buffer using explicit
/// [`DecodeOptions`].
pub fn decode_raw_into_with_options(
    bytes: &[u8],
    options: DecodeOptions,
    dst: &mut [u8],
) -> Result<JpegInfo, JpegError> {
    decode_into(bytes, options, OutputFormat::Raw, dst)
}

fn prepare_decode(
    bytes: &[u8],
    limits: DecodeLimits,
    format: OutputFormat,
    collect_metadata: bool,
    requested_scale: IdctScale,
) -> Result<(DecoderState, ColorSpace, ScanHeader, usize, usize, IdctScale), JpegError> {
    let mut pos = consume_soi(bytes)?;
    let mut state = DecoderState::new(limits, collect_metadata);
    let (first_scan, data_start) = match parse_until_scan(bytes, &mut pos, None, &mut state)? {
        NextSection::Scan { header, data_start } => (header, data_start),
        NextSection::Eoi => {
            if state.frame.is_none() {
                return Err(JpegError::MissingFrameHeader);
            }
            return Err(JpegError::MissingScanData);
        }
    };
    if limits.max_scans == 0 {
        return Err(JpegError::TooManyScans { max: 0 });
    }
    let frame = state.frame.ok_or(JpegError::MissingFrameHeader)?;
    limits.check_dimensions(frame.width, frame.height)?;
    let scale = frame.effective_scale(requested_scale);
    let (out_w, out_h) = scale.dimensions(frame.width, frame.height);
    let color_space = infer_color_space(&frame, state.jfif.is_some(), state.adobe_transform);
    let out_len = limits.check_image_bytes(out_w, out_h, format.channels(color_space))?;
    Ok((state, color_space, first_scan, data_start, out_len, scale))
}

enum PixelDst<'a> {
    Alloc { out_len: usize, max_bytes: usize, slot: &'a mut Vec<u8> },
    Borrowed(&'a mut [u8]),
    Callback(&'a mut dyn FnMut(&[u8]) -> Result<(), JpegError>),
}

impl<'a> PixelDst<'a> {
    fn into_sink(self) -> Result<RowSink<'a>, JpegError> {
        match self {
            Self::Alloc { out_len, max_bytes, slot } => {
                *slot = try_alloc_vec(out_len, max_bytes)?;
                Ok(RowSink::Append(slot))
            }
            Self::Borrowed(dst) => Ok(RowSink::Slice(dst)),
            Self::Callback(cb) => Ok(RowSink::Callback(cb)),
        }
    }
}

fn decode_alloc(
    bytes: &[u8],
    options: DecodeOptions,
    format: OutputFormat,
    collect_metadata: bool,
) -> Result<DecodedJpeg, JpegError> {
    decode_alloc_scaled(bytes, options, format, collect_metadata, IdctScale::Full)
}

pub(crate) fn decode_alloc_scaled(
    bytes: &[u8],
    options: DecodeOptions,
    format: OutputFormat,
    collect_metadata: bool,
    requested_scale: IdctScale,
) -> Result<DecodedJpeg, JpegError> {
    let (mut state, color_space, first_scan, data_start, out_len, scale) =
        prepare_decode(bytes, options.limits, format, collect_metadata, requested_scale)?;
    let mut pixels = Vec::new();
    let target =
        PixelDst::Alloc { out_len, max_bytes: options.limits.max_bytes, slot: &mut pixels };
    decode_body(
        bytes, &mut state, first_scan, data_start, color_space, format, options, scale, target,
    )?;
    debug_assert_eq!(pixels.len(), out_len);
    let mut info = state.build_info(bytes)?;
    // Keep the color space used to convert `pixels` if trailing APP0/APP14 appeared after SOS.
    info.color_space = color_space;
    (info.width, info.height) = scale.dimensions(info.width, info.height);
    Ok(DecodedJpeg { info, pixels })
}

fn decode_rows<F>(
    bytes: &[u8],
    options: DecodeOptions,
    format: OutputFormat,
    on_row: F,
) -> Result<JpegInfo, JpegError>
where
    F: FnMut(&[u8]) -> Result<(), JpegError>,
{
    decode_rows_scaled(bytes, options, format, IdctScale::Full, on_row)
}

pub(crate) fn decode_rows_scaled<F>(
    bytes: &[u8],
    options: DecodeOptions,
    format: OutputFormat,
    requested_scale: IdctScale,
    mut on_row: F,
) -> Result<JpegInfo, JpegError>
where
    F: FnMut(&[u8]) -> Result<(), JpegError>,
{
    let (mut state, color_space, first_scan, data_start, _, scale) =
        prepare_decode(bytes, options.limits, format, false, requested_scale)?;
    decode_body(
        bytes,
        &mut state,
        first_scan,
        data_start,
        color_space,
        format,
        options,
        scale,
        PixelDst::Callback(&mut on_row),
    )?;
    let mut info = state.build_info(bytes)?;
    info.color_space = color_space;
    (info.width, info.height) = scale.dimensions(info.width, info.height);
    Ok(info)
}

fn decode_into(
    bytes: &[u8],
    options: DecodeOptions,
    format: OutputFormat,
    dst: &mut [u8],
) -> Result<JpegInfo, JpegError> {
    let (mut state, color_space, first_scan, data_start, out_len, scale) =
        prepare_decode(bytes, options.limits, format, false, IdctScale::Full)?;
    if dst.len() != out_len {
        return Err(JpegError::InvalidBufferLength { expected: out_len, actual: dst.len() });
    }
    decode_body(
        bytes,
        &mut state,
        first_scan,
        data_start,
        color_space,
        format,
        options,
        scale,
        PixelDst::Borrowed(dst),
    )?;
    // `collect_metadata` is `false` and `state.frame` is already validated, so `build_info`
    // performs no allocations and cannot fail after `dst` is written.
    let mut info = state.build_info(bytes)?;
    info.color_space = color_space;
    Ok(info)
}

#[allow(clippy::too_many_arguments)]
fn decode_body(
    bytes: &[u8],
    state: &mut DecoderState,
    first_scan: ScanHeader,
    data_start: usize,
    color_space: ColorSpace,
    format: OutputFormat,
    options: DecodeOptions,
    scale: IdctScale,
    target: PixelDst<'_>,
) -> Result<(), JpegError> {
    let frame = state.frame.ok_or(JpegError::MissingFrameHeader)?;
    let single_scan_seq = frame.encoding != Encoding::Progressive
        && first_scan.num_components == frame.num_components
        && first_scan.ss == 0
        && first_scan.se == 63
        && first_scan.ah == 0
        && first_scan.al == 0;

    // ITU-T T.81 §A.2.2: single-component scans are always non-interleaved (1-block MCUs),
    // regardless of the component's sampling factors.
    if single_scan_seq && (frame.num_components == 1 || (frame.max_h == 1 && frame.max_v == 1)) {
        let quants = collect_quants(&frame, &state.quant)?;
        check_min_scan_bytes(bytes, data_start, &frame, &first_scan)?;
        let dst = target.into_sink()?;
        let (next_marker, pos) = decode_sequential_1x1(
            bytes, data_start, &frame, &first_scan, &quants, state, color_space, format, scale, dst,
        )?;
        return expect_eoi(bytes, pos, next_marker, state, options.limits.max_scans);
    }

    let scaled_frame = frame.scaled(scale);
    let bs = scale.block_size();
    if single_scan_seq && frame.has_uniform_divisors() {
        let quants = collect_quants(&frame, &state.quant)?;
        check_strip_pool_bytes(&scaled_frame, bs, options.upsample, options.limits)?;
        check_min_scan_bytes(bytes, data_start, &frame, &first_scan)?;
        let dst = target.into_sink()?;
        let mut br = BitReader::new(bytes, data_start);
        let mut dc_preds = [0i32; MAX_COMPONENTS];
        let mut eob_run = 0u32;
        let mut restart = RestartState::new(state.restart_interval);
        let total_mcus = frame.mcus_x * frame.mcus_y;
        let mut seen = 0usize;
        run_rolling_strips(
            &scaled_frame, bs, color_space, format, options.upsample, options.limits, dst,
            |_my, strip| {
                decode_mcu_row_into_strip(
                    &mut br, &frame, &first_scan, &quants, &state.dc_huff, &state.ac_huff,
                    &mut dc_preds, &mut eob_run, &mut restart, total_mcus, &mut seen, scale, strip,
                )
            },
        )?;
        let (next_marker, pos) = br.finish_scan();
        return expect_eoi(bytes, pos, next_marker, state, options.limits.max_scans);
    }

    let (coeffs, quants) =
        decode_buffered(bytes, state, first_scan, data_start, &frame, options.limits)?;
    let dst = target.into_sink()?;
    if frame.has_uniform_divisors() {
        run_rolling_strips(
            &scaled_frame, bs, color_space, format, options.upsample, options.limits, dst,
            |my, strip| {
                idct_mcu_row_from_coeffs(&frame, &coeffs, &quants, my, scale, strip);
                Ok(())
            },
        )
    } else {
        debug_assert_eq!(scale, IdctScale::Full);
        render_coeffs_general(
            &frame, &coeffs, &quants, color_space, format, options.upsample, options.limits, dst,
        )
    }
}

/// Checks that enough bytes remain after `data_start` (excluding the mandatory 2-byte `EOI`
/// marker) to hold the minimum entropy bit count for `scan`.
fn check_min_scan_bytes(
    bytes: &[u8],
    data_start: usize,
    frame: &FrameHeader,
    scan: &ScanHeader,
) -> Result<(), JpegError> {
    let rem_bytes = bytes
        .len()
        .checked_sub(data_start)
        .and_then(|n| n.checked_sub(2))
        .ok_or(JpegError::UnexpectedEof)?;

    let blocks = if scan.num_components == 1 {
        let (bx, by) = frame.comp_blocks(scan.components[0].comp_idx);
        (bx as u64) * (by as u64)
    } else {
        let mut mcu_blocks = 0u64;
        for si in 0..scan.num_components {
            let c = frame.components[scan.components[si].comp_idx];
            mcu_blocks += u64::from(c.h_samp) * u64::from(c.v_samp);
        }
        (frame.mcus_x as u64) * (frame.mcus_y as u64) * mcu_blocks
    };

    // Each sequential block consumes at least one DC and one AC Huffman code (>= 2 bits); each
    // progressive DC block consumes at least 1 bit; each progressive AC Huffman symbol can span
    // at most 32,767 blocks via EOB14.
    let min_bits = if frame.encoding != Encoding::Progressive {
        blocks.saturating_mul(2)
    } else if scan.ss == 0 {
        blocks
    } else {
        blocks.div_ceil(32_767)
    };

    if (rem_bytes as u64) < min_bits.div_ceil(8) {
        return Err(JpegError::UnexpectedEof);
    }
    Ok(())
}

fn collect_quants(
    frame: &FrameHeader,
    tables: &[Option<[u16; 64]>; 4],
) -> Result<[[u16; 64]; MAX_COMPONENTS], JpegError> {
    let mut out = [[0u16; 64]; MAX_COMPONENTS];
    for i in 0..frame.num_components {
        let qid = frame.components[i].quant_table;
        out[i] = tables[usize::from(qid)].ok_or(JpegError::MissingQuantTable(qid))?;
    }
    Ok(out)
}

/// Fast path for single-scan interleaved `1×1` (4:4:4 / Gray / RGB / CMYK) baseline streams.
///
/// Writes 8×8 tiles directly into `RowSink::Slice` with zero scratch heap, appends `h == 1`
/// `RowSink::Append` output straight into the destination `Vec`, and otherwise streams through
/// `min(height, 8)` unzeroed per-row `Vec<u8>` buffers (appended on band 0, overwritten in place
/// on later bands) so neither output nor band storage is pre-zeroed.
#[allow(clippy::too_many_arguments)]
fn decode_sequential_1x1(
    bytes: &[u8],
    data_start: usize,
    frame: &FrameHeader,
    scan: &ScanHeader,
    quants: &[[u16; 64]; MAX_COMPONENTS],
    state: &DecoderState,
    color_space: ColorSpace,
    format: OutputFormat,
    scale: IdctScale,
    mut dst: RowSink<'_>,
) -> Result<(Option<u8>, usize), JpegError> {
    let bs = scale.block_size();
    let (sw, sh) = scale.dimensions(frame.width, frame.height);
    let (w, h) = (sw as usize, sh as usize);
    let bpp = format.channels(color_space);
    let row_stride = w * bpp;
    let blocks_x = (frame.width as usize).div_ceil(8);
    let blocks_y = (frame.height as usize).div_ceil(8);
    let total_mcus = blocks_x * blocks_y;
    let max_bytes = state.limits.max_bytes;
    let band_rows = match &dst {
        RowSink::Slice(_) => 0,
        RowSink::Append(_) if h == 1 => 0,
        RowSink::Append(_) | RowSink::Callback(_) => {
            let n = h.min(bs);
            let band_bytes = row_stride
                .checked_mul(n)
                .ok_or(JpegError::MemoryLimitExceeded { needed: None, max: max_bytes })?;
            state.limits.check_bytes(band_bytes as u64)?;
            n
        }
    };
    let mut band = [const { Vec::new() }; 8];
    for row in &mut band[..band_rows] {
        *row = try_alloc_vec(row_stride, max_bytes)?;
    }

    let mut br = BitReader::new(bytes, data_start);
    let mut dc_preds = [0i32; MAX_COMPONENTS];
    let mut eob_run = 0u32;
    let mut restart = RestartState::new(state.restart_interval);
    let mut coeff = [0i16; 64];
    let mut tiles = [[0u8; 64]; MAX_COMPONENTS];
    let mut px_buf = [0u8; 8 * 4];
    let mut seen = 0usize;

    for my in 0..blocks_y {
        let y0 = my * bs;
        let rows = (h - y0).min(bs);
        let first_band = my == 0;
        for mx in 0..blocks_x {
            let x0 = mx * bs;
            let cols = (w - x0).min(bs);
            for si in 0..scan.num_components {
                let sc = scan.components[si];
                let dc = lookup_table(&state.dc_huff, sc.dc_table, false)?;
                let ac = lookup_table(&state.ac_huff, sc.ac_table, true)?;
                decode_and_idct_sequential(
                    &mut br, dc, ac, &mut dc_preds[sc.comp_idx], &mut coeff,
                    &quants[sc.comp_idx], &mut tiles[sc.comp_idx], 8, scale,
                )?;
            }
            let nbytes = cols * bpp;
            match &mut dst {
                RowSink::Slice(slice) => {
                    for r in 0..rows {
                        let planes = tile_row_planes(&tiles, r * 8, cols);
                        let dst_off = (y0 + r) * row_stride + x0 * bpp;
                        let dst_slice = &mut slice[dst_off..dst_off + nbytes];
                        convert_row(color_space, format, &planes, cols, dst_slice);
                    }
                }
                RowSink::Append(out) if band_rows == 0 => {
                    let planes = tile_row_planes(&tiles, 0, cols);
                    convert_row(color_space, format, &planes, cols, &mut px_buf[..nbytes]);
                    out.extend_from_slice(&px_buf[..nbytes]);
                }
                RowSink::Append(_) | RowSink::Callback(_) if first_band => {
                    for (r, row) in band[..rows].iter_mut().enumerate() {
                        let planes = tile_row_planes(&tiles, r * 8, cols);
                        convert_row(color_space, format, &planes, cols, &mut px_buf[..nbytes]);
                        row.extend_from_slice(&px_buf[..nbytes]);
                    }
                }
                RowSink::Append(_) | RowSink::Callback(_) => {
                    let dst_off = x0 * bpp;
                    for (r, row) in band[..rows].iter_mut().enumerate() {
                        let planes = tile_row_planes(&tiles, r * 8, cols);
                        let dst_slice = &mut row[dst_off..dst_off + nbytes];
                        convert_row(color_space, format, &planes, cols, dst_slice);
                    }
                }
            }
            seen += 1;
            restart.step_if_due(&mut br, &mut dc_preds, &mut eob_run, seen < total_mcus)?;
        }
        match &mut dst {
            RowSink::Slice(_) => {}
            RowSink::Append(out) if band_rows == 0 => debug_assert_eq!(out.len(), row_stride),
            RowSink::Append(out) => {
                debug_assert_eq!(out.len(), y0 * row_stride);
                for row in &band[..rows] {
                    out.extend_from_slice(row);
                }
            }
            RowSink::Callback(cb) => {
                for row in &band[..rows] {
                    cb(row)?;
                }
            }
        }
    }
    Ok(br.finish_scan())
}

#[inline]
fn tile_row_planes(t: &[[u8; 64]; MAX_COMPONENTS], o: usize, n: usize) -> [&[u8]; 4] {
    [&t[0][o..o + n], &t[1][o..o + n], &t[2][o..o + n], &t[3][o..o + n]]
}

#[allow(clippy::too_many_arguments)]
fn decode_mcu_row_into_strip(
    br: &mut BitReader<'_>,
    frame: &FrameHeader,
    scan: &ScanHeader,
    quants: &[[u16; 64]; MAX_COMPONENTS],
    dc_huff: &[Vec<HuffmanTable>; 4],
    ac_huff: &[Vec<HuffmanTable>; 4],
    dc_preds: &mut [i32; MAX_COMPONENTS],
    eob_run: &mut u32,
    restart: &mut RestartState,
    total_mcus: usize,
    seen: &mut usize,
    scale: IdctScale,
    strip: &mut StripBuffers,
) -> Result<(), JpegError> {
    let bs = scale.block_size();
    let mut coeff = [0i16; 64];
    for mx in 0..frame.mcus_x {
        for si in 0..scan.num_components {
            let sc = scan.components[si];
            let comp = frame.components[sc.comp_idx];
            let h = usize::from(comp.h_samp);
            let v = usize::from(comp.v_samp);
            let stride = strip.strides[sc.comp_idx];
            let dc = lookup_table(dc_huff, sc.dc_table, false)?;
            let ac = lookup_table(ac_huff, sc.ac_table, true)?;
            let q = &quants[sc.comp_idx];
            for vy in 0..v {
                for hx in 0..h {
                    let x = (mx * h + hx) * bs;
                    let y = vy * bs;
                    let dst_slice = &mut strip.planes[sc.comp_idx][y * stride + x..];
                    decode_and_idct_sequential(
                        br, dc, ac, &mut dc_preds[sc.comp_idx], &mut coeff, q, dst_slice, stride,
                        scale,
                    )?;
                }
            }
        }
        *seen += 1;
        restart.step_if_due(br, dc_preds, eob_run, *seen < total_mcus)?;
    }
    Ok(())
}

type DecodedCoeffs = ([Vec<i16>; MAX_COMPONENTS], [[u16; 64]; MAX_COMPONENTS]);

/// Full coefficient-buffer path for progressive (`SOF2`), non-interleaved multi-scan sequential,
/// and non-uniform-divisor sampling factors (e.g. `3:2`).
fn decode_buffered(
    bytes: &[u8],
    state: &mut DecoderState,
    first_scan: ScanHeader,
    first_data_start: usize,
    frame: &FrameHeader,
    limits: DecodeLimits,
) -> Result<DecodedCoeffs, JpegError> {
    let oom = || JpegError::MemoryLimitExceeded { needed: None, max: limits.max_bytes };
    let mut total_coeff_bytes = 0u64;
    let mut comp_lens = [0usize; MAX_COMPONENTS];
    for i in 0..frame.num_components {
        let (pbx, pby) = frame.padded_blocks(i);
        let nbytes = (pbx as u64)
            .checked_mul(pby as u64)
            .and_then(|n| n.checked_mul(64 * 2))
            .ok_or_else(oom)?;
        total_coeff_bytes = total_coeff_bytes.checked_add(nbytes).ok_or_else(oom)?;
        comp_lens[i] = limits.check_bytes(nbytes)? / 2;
    }
    limits.check_bytes(total_coeff_bytes)?;

    let mut snapped_quants: [Option<[u16; 64]>; MAX_COMPONENTS] = [None; MAX_COMPONENTS];
    let mut coeff_al: [[Option<u8>; 64]; MAX_COMPONENTS] = [[None; 64]; MAX_COMPONENTS];
    let mut scanned_mask = 0u8;
    validate_and_snapshot_scan(
        frame, &first_scan, &state.quant, &mut snapped_quants, &mut coeff_al, &mut scanned_mask,
    )?;
    check_min_scan_bytes(bytes, first_data_start, frame, &first_scan)?;

    let mut coeffs = [Vec::new(), Vec::new(), Vec::new(), Vec::new()];
    for i in 0..frame.num_components {
        coeffs[i] = try_alloc_zeroed_i16(comp_lens[i], limits.max_bytes)?;
    }

    let mut scan = first_scan;
    let mut data_start = first_data_start;
    let mut scan_count = 1u32;
    loop {
        let mut br = BitReader::new(bytes, data_start);
        decode_scan_into_coeffs(
            &mut br,
            frame,
            &scan,
            &state.dc_huff,
            &state.ac_huff,
            state.restart_interval,
            &mut coeffs,
        )?;
        let (next_marker, mut pos) = br.finish_scan();
        match parse_until_scan(bytes, &mut pos, next_marker, state)? {
            NextSection::Scan { header, data_start: next_start } => {
                scan_count = scan_count.saturating_add(1);
                if scan_count > limits.max_scans {
                    return Err(JpegError::TooManyScans { max: limits.max_scans });
                }
                validate_and_snapshot_scan(
                    frame, &header, &state.quant, &mut snapped_quants, &mut coeff_al, &mut scanned_mask,
                )?;
                check_min_scan_bytes(bytes, next_start, frame, &header)?;
                scan = header;
                data_start = next_start;
            }
            NextSection::Eoi => break,
        }
    }

    let expected_mask = (1u8 << frame.num_components) - 1;
    if scanned_mask != expected_mask {
        return Err(JpegError::MissingScanData);
    }
    let mut quants = [[0u16; 64]; MAX_COMPONENTS];
    for i in 0..frame.num_components {
        quants[i] = snapped_quants[i].ok_or(JpegError::MissingScanData)?;
    }
    Ok((coeffs, quants))
}

fn expect_eoi(
    bytes: &[u8],
    mut pos: usize,
    next_marker: Option<u8>,
    state: &mut DecoderState,
    max_scans: u32,
) -> Result<(), JpegError> {
    match parse_until_scan(bytes, &mut pos, next_marker, state)? {
        NextSection::Eoi => Ok(()),
        NextSection::Scan { .. } if max_scans <= 1 => Err(JpegError::TooManyScans { max: max_scans }),
        NextSection::Scan { .. } => Err(JpegError::InvalidScanHeader),
    }
}

fn validate_and_snapshot_scan(
    frame: &FrameHeader,
    scan: &ScanHeader,
    quant_tables: &[Option<[u16; 64]>; 4],
    snapped_quants: &mut [Option<[u16; 64]>; MAX_COMPONENTS],
    coeff_al: &mut [[Option<u8>; 64]; MAX_COMPONENTS],
    scanned_mask: &mut u8,
) -> Result<(), JpegError> {
    for si in 0..scan.num_components {
        let ci = scan.components[si].comp_idx;
        *scanned_mask |= 1 << ci;
        if snapped_quants[ci].is_none() {
            let qid = frame.components[ci].quant_table;
            snapped_quants[ci] =
                Some(quant_tables[usize::from(qid)].ok_or(JpegError::MissingQuantTable(qid))?);
        }
        for slot in &mut coeff_al[ci][usize::from(scan.ss)..=usize::from(scan.se)] {
            match (*slot, scan.ah) {
                (None, 0) => *slot = Some(scan.al),
                (Some(prev_al), ah) if ah > 0 && ah == prev_al => *slot = Some(scan.al),
                _ => return Err(JpegError::InvalidScanHeader),
            }
        }
    }
    Ok(())
}

#[cfg(test)]
#[path = "decode_fast_tests.rs"]
mod fast_tests;
