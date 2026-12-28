//! PNG decoder entrypoints, fused RGBA8/RGB8 reconstruction, and row-by-row streaming reader.

use alloc::vec::Vec;

use rune_deflate::{
    DeflateError, InflateScratch, ZlibInflater, decompress_zlib_with_retired,
    decompress_zlib_with_scratch,
};

use crate::error::{map_deflate_err, try_alloc_zeroed};
use crate::{AlphaMode, CodecError, DecodeLimits};

use super::adam7::{pass_dimensions, scatter_row_bytes, scatter_row_native};
use super::chunks::{
    ChunkCursor, ChunkIter, ChunkRun, ParseMode, inflate_run, parse_ihdr, parse_png,
};
use super::filter::{unfilter_paeth_pair_shifted, unfilter_row, unfilter_row_shifted};
use super::pixel::{PaletteLut, expand_row_rgb8, expand_row_rgba8, premultiply_rgba8_in_place};
use super::stream::{RowPumpScratch, RowPumpSpec, ZlibRowPump, reuse_vec, reuse_zeroed};
use super::{
    BitDepth, ColorType, DecodedPng, DecodedPngRaw, InterlaceMethod, PngHeader, PngInfo,
};

/// Parses only the PNG signature and `IHDR` chunk (with CRC-32 verification) in `O(1)` time.
pub fn read_header(bytes: &[u8]) -> Result<PngHeader, CodecError> {
    let mut iter = ChunkIter::new(bytes)?;
    let first = iter.next_chunk()?.ok_or(CodecError::MissingData)?;
    if &first.kind != b"IHDR" {
        return Err(CodecError::InvalidHeader);
    }
    parse_ihdr(first.data(bytes))
}

/// Parses the PNG header and all metadata chunks (including pre- and post-`IDAT` `eXIf` and
/// decompressed `iCCP`), verifying chunk CRCs without decompressing `IDAT`.
pub fn read_info(bytes: &[u8], limits: DecodeLimits) -> Result<PngInfo, CodecError> {
    let mut scratch = InflateScratch::new();
    Ok(parse_png(bytes, limits, &mut scratch, ParseMode::Full)?.info)
}

/// Decodes a PNG image into straight-alpha packed RGBA8 (`width * height * 4` bytes).
pub fn decode_rgba8(bytes: &[u8], limits: DecodeLimits) -> Result<DecodedPng, CodecError> {
    decode_with_alpha(bytes, limits, AlphaMode::Straight)
}

/// Decodes a PNG image directly into premultiplied-alpha packed RGBA8 (`width * height * 4` bytes)
/// using a fused single-pass scanline pipeline.
pub fn decode_premultiplied_rgba8(
    bytes: &[u8],
    limits: DecodeLimits,
) -> Result<DecodedPng, CodecError> {
    decode_with_alpha(bytes, limits, AlphaMode::Premultiplied)
}

/// Decodes a PNG image into packed RGBA8 using the requested [`AlphaMode`].
pub fn decode_with_alpha(
    bytes: &[u8],
    limits: DecodeLimits,
    alpha: AlphaMode,
) -> Result<DecodedPng, CodecError> {
    let mut scratch = InflateScratch::new();
    decode_with_scratch(bytes, limits, alpha, &mut scratch)
}

/// Decodes a PNG image into packed RGBA8 while reusing a caller-owned [`InflateScratch`].
pub fn decode_with_scratch(
    bytes: &[u8],
    limits: DecodeLimits,
    alpha: AlphaMode,
    scratch: &mut InflateScratch,
) -> Result<DecodedPng, CodecError> {
    let parsed = parse_png(bytes, limits, scratch, ParseMode::Full)?;
    let palette = PaletteLut::from_info(&parsed.info, alpha)?;
    let frame = FrameDecode {
        bytes, run: parsed.idat_run, info: &parsed.info, palette: palette.as_ref(),
        width: parsed.info.width, height: parsed.info.height, limits, alpha,
    };
    let mut pixels = Vec::new();
    decode_frame_rgba8_into(frame, scratch, &mut RowPumpScratch::default(), &mut pixels)?;
    let out_len = pixels.len();
    trim_in_place_buffer(&mut pixels, out_len);
    Ok(DecodedPng { info: parsed.info, pixels })
}

/// Decodes an opaque PNG image directly into packed RGB8 (`width * height * 3` bytes).
///
/// Returns [`CodecError::UnsupportedFormat`] if the image carries an alpha channel or `tRNS`.
pub fn decode_rgb8(bytes: &[u8], limits: DecodeLimits) -> Result<DecodedPng, CodecError> {
    let mut scratch = InflateScratch::new();
    let parsed = parse_png(bytes, limits, &mut scratch, ParseMode::Full)?;
    if !parsed.info.is_opaque() {
        return Err(CodecError::UnsupportedFormat);
    }
    let header = parsed.info.header();
    let (w, h) = (header.width, header.height);
    let out_len = limits.check_image_bytes(w, h, 3)?;
    let expected_raw_u64 = header.filtered_bytes(w, h).ok_or(CodecError::MemoryLimitExceeded {
        needed: None,
        max: limits.max_bytes,
    })?;
    let expected_raw = limits.check_bytes(expected_raw_u64)?;
    let row_bytes = limits.check_bytes(
        header
            .row_bytes(w)
            .ok_or(CodecError::MemoryLimitExceeded { needed: None, max: limits.max_bytes })?,
    )?;
    let palette = PaletteLut::from_info(&parsed.info, AlphaMode::Straight)?;
    let bpp = header.filter_bpp();
    let dst_row_bytes = (w as usize) * 3;
    let spec = row_pump_spec(parsed.idat_run, row_bytes, bpp, expected_raw);
    let mut ps = RowPumpScratch::default();
    let mut out = Vec::new();
    let pixels = if matches!(header.interlace, InterlaceMethod::Adam7) {
        let mut pump = RowStream::new(bytes, spec, limits, &mut scratch, &mut ps)?;
        reuse_zeroed(&mut out, out_len, limits.max_bytes)?;
        reuse_zeroed(&mut ps.row_out, dst_row_bytes, limits.max_bytes)?;
        stream_adam7_rows(&mut pump, &header, w, h, &mut out, |pass, py, pw, row, dst| {
            let n = (pw as usize) * 3;
            expand_row_rgb8(header.color_type, header.bit_depth, palette.as_ref(), pw as usize, row, &mut ps.row_out[..n])?;
            scatter_row_bytes(pass, py, pw, w, 3, &ps.row_out[..n], dst);
            Ok(())
        })?;
        out
    } else if let Some(tail_start) =
        tail_offset(row_bytes, dst_row_bytes, h, out_len, expected_raw)
    {
        inflate_run_into_tail(bytes, parsed.idat_run, (tail_start, out_len), limits, &mut scratch, &mut out, None)?;
        expand_tail_rows(&mut out, bpp, h, row_bytes, dst_row_bytes, &mut ps, |row, dst| {
            expand_row_rgb8(header.color_type, header.bit_depth, palette.as_ref(), w as usize, row, dst)
        })?;
        out
    } else if (header.color_type, header.bit_depth) == (ColorType::Rgb, BitDepth::Eight) {
        let mut inflated = inflate_run(bytes, parsed.idat_run, expected_raw, limits, &mut scratch)?;
        unfilter_in_place_rows(&mut inflated, h as usize, row_bytes, bpp)?;
        trim_in_place_buffer(&mut inflated, out_len);
        inflated
    } else {
        let mut pump = RowStream::new(bytes, spec, limits, &mut scratch, &mut ps)?;
        reuse_vec(&mut out, out_len, limits.max_bytes)?;
        reuse_zeroed(&mut ps.row_out, dst_row_bytes, limits.max_bytes)?;
        stream_wide_rows(&mut pump, h, row_bytes, &mut ps.row_out, &mut out, |row, dst| {
            expand_row_rgb8(header.color_type, header.bit_depth, palette.as_ref(), w as usize, row, dst)
        })?;
        out
    };
    Ok(DecodedPng { info: parsed.info, pixels })
}

/// Decodes a PNG image into unfiltered, de-interlaced bytes in its native color type and bit depth
/// (16-bit samples remain big-endian; sub-byte samples remain MSB-first packed).
pub fn decode_raw(bytes: &[u8], limits: DecodeLimits) -> Result<DecodedPngRaw, CodecError> {
    let mut scratch = InflateScratch::new();
    let parsed = parse_png(bytes, limits, &mut scratch, ParseMode::Full)?;
    let header = parsed.info.header();
    let (w, h) = (header.width, header.height);
    limits.check_dimensions(w, h)?;
    let row_bytes_u64 = header.row_bytes(w).ok_or(CodecError::MemoryLimitExceeded {
        needed: None,
        max: limits.max_bytes,
    })?;
    let row_bytes = limits.check_bytes(row_bytes_u64)?;
    let out_len_u64 = row_bytes_u64
        .checked_mul(u64::from(h))
        .ok_or(CodecError::MemoryLimitExceeded { needed: None, max: limits.max_bytes })?;
    let out_len = limits.check_bytes(out_len_u64)?;
    let expected_raw_u64 = header.filtered_bytes(w, h).ok_or(CodecError::MemoryLimitExceeded {
        needed: None,
        max: limits.max_bytes,
    })?;
    let expected_raw = limits.check_bytes(expected_raw_u64)?;

    let bpp = header.filter_bpp();
    let pixels = match header.interlace {
        InterlaceMethod::None => {
            let mut inflated =
                inflate_run(bytes, parsed.idat_run, expected_raw, limits, &mut scratch)?;
            unfilter_in_place_rows(&mut inflated, h as usize, row_bytes, bpp)?;
            inflated.truncate(out_len);
            inflated
        }
        InterlaceMethod::Adam7 => {
            let spec = row_pump_spec(parsed.idat_run, row_bytes, bpp, expected_raw);
            let mut pump = RowStream::new(bytes, spec, limits, &mut scratch, &mut RowPumpScratch::default())?;
            let mut out = Vec::new();
            reuse_zeroed(&mut out, out_len, limits.max_bytes)?;
            stream_adam7_rows(&mut pump, &header, w, h, &mut out, |pass, py, pw, row, dst| {
                scatter_row_native(pass, py, pw, w, row_bytes, header.color_type, header.bit_depth, row, dst);
                Ok(())
            })?;
            out
        }
    };
    Ok(DecodedPngRaw { info: parsed.info, pixels })
}

/// Borrowed inputs for decoding one still PNG or APNG frame via [`decode_frame_rgba8_into`].
pub(crate) struct FrameDecode<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) run: ChunkRun,
    pub(crate) info: &'a PngInfo,
    pub(crate) palette: Option<&'a PaletteLut>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) limits: DecodeLimits,
    pub(crate) alpha: AlphaMode,
}

#[inline]
const fn row_pump_spec(run: ChunkRun, max_row_bytes: usize, bpp: usize, expected_raw: usize) -> RowPumpSpec {
    RowPumpSpec { run, verify_crc: false, max_row_bytes, bpp, expected_raw: expected_raw as u64, max_bytes: expected_raw }
}

/// Shared frame decoder writing RGBA8 pixels into `out` (reusing its capacity) and `ps`.
///
/// Enforces `frame.limits` even when `out` already has sufficient capacity, and leaves `out`'s
/// capacity unshrunk for reuse across frames.
pub(crate) fn decode_frame_rgba8_into(
    frame: FrameDecode<'_>,
    scratch: &mut InflateScratch,
    ps: &mut RowPumpScratch,
    out: &mut Vec<u8>,
) -> Result<(), CodecError> {
    let (info, palette, w, h, limits, alpha) =
        (frame.info, frame.palette, frame.width, frame.height, frame.limits, frame.alpha);
    let header = info.header();
    let out_len = limits.check_image_bytes(w, h, 4)?;
    let oom = || CodecError::MemoryLimitExceeded { needed: None, max: limits.max_bytes };
    let expected_raw = limits.check_bytes(header.filtered_bytes(w, h).ok_or_else(oom)?)?;
    let row_bytes = limits.check_bytes(header.row_bytes(w).ok_or_else(oom)?)?;
    let bpp = header.filter_bpp();
    let dst_row_bytes = (w as usize) * 4;
    let trns = info.trns.as_ref();

    if matches!(header.interlace, InterlaceMethod::Adam7) {
        let spec = row_pump_spec(frame.run, row_bytes, bpp, expected_raw);
        let mut pump = RowStream::new(frame.bytes, spec, limits, scratch, ps)?;
        let res = reuse_zeroed(out, out_len, limits.max_bytes)
            .and_then(|()| reuse_zeroed(&mut ps.row_out, dst_row_bytes, limits.max_bytes))
            .and_then(|()| {
                stream_adam7_rows(&mut pump, &header, w, h, out, |pass, py, pw, row, dst| {
                    let n = (pw as usize) * 4;
                    expand_row_rgba8(info.color_type, info.bit_depth, trns, palette, pw as usize, alpha, row, &mut ps.row_out[..n])?;
                    scatter_row_bytes(pass, py, pw, w, 4, &ps.row_out[..n], dst);
                    Ok(())
                })
            });
        pump.return_scratch(ps);
        return res;
    }
    if let Some(tail_start) = tail_offset(row_bytes, dst_row_bytes, h, out_len, expected_raw) {
        inflate_run_into_tail(frame.bytes, frame.run, (tail_start, out_len), limits, scratch, out, None)?;
        return expand_tail_rows(out, bpp, h, row_bytes, dst_row_bytes, ps, |row, dst| {
            expand_row_rgba8(info.color_type, info.bit_depth, trns, palette, w as usize, alpha, row, dst)
        });
    }
    if (info.color_type, info.bit_depth) == (ColorType::Rgba, BitDepth::Eight) {
        debug_assert!(trns.is_none());
        // Pipeline in-place unfiltering on completed rows once they are Adler-32-hashed and past
        // the LZ77 window so rows stay hot in L1/L2 cache; defer filter errors until zlib finishes
        // so checksum, truncation, and trailing-data errors keep identical precedence.
        let (height, src_stride) = (h as usize, row_bytes + 1);
        let (mut next_y, mut filter_err) = (0usize, None);
        let mut on_retired = |retired: &mut [u8]| {
            if filter_err.is_some() { return; }
            let ready = (retired.len() / src_stride).min(height);
            if ready > next_y {
                match unfilter_in_place_range(retired, next_y, ready, row_bytes, bpp) {
                    Ok(()) => next_y = ready,
                    Err(err) => filter_err = Some(err),
                }
            }
        };
        inflate_run_into_tail(
            frame.bytes, frame.run, (0, expected_raw), limits, scratch, out, Some(&mut on_retired),
        )?;
        if let Some(err) = filter_err { return Err(err); }
        unfilter_in_place_range(out, next_y, height, row_bytes, bpp)?;
        if matches!(alpha, AlphaMode::Premultiplied) {
            premultiply_rgba8_in_place(&mut out[..out_len]);
        }
        out.truncate(out_len);
        return Ok(());
    }
    let spec = row_pump_spec(frame.run, row_bytes, bpp, expected_raw);
    let mut pump = RowStream::new(frame.bytes, spec, limits, scratch, ps)?;
    let res = reuse_vec(out, out_len, limits.max_bytes)
        .and_then(|()| reuse_zeroed(&mut ps.row_out, dst_row_bytes, limits.max_bytes))
        .and_then(|()| {
            stream_wide_rows(&mut pump, h, row_bytes, &mut ps.row_out, out, |row, dst| {
                expand_row_rgba8(info.color_type, info.bit_depth, trns, palette, w as usize, alpha, row, dst)
            })
        });
    pump.return_scratch(ps);
    res
}

/// Maximum RFC 1950 DEFLATE sliding window allocated lazily by [`ZlibInflater`].
const ZLIB_WINDOW_BYTES: usize = 32 * 1024;

/// Streams via [`ZlibRowPump`] only when `expected_raw` exceeds the 32 KiB zlib window and
/// `max_bytes` accommodates it; smaller frames stay on `inflate_run` to avoid a 32 KiB allocation.
#[inline]
const fn use_streaming_inflate(expected_raw: usize, max_bytes: usize) -> bool {
    expected_raw > ZLIB_WINDOW_BYTES && max_bytes >= ZLIB_WINDOW_BYTES
}

enum RowStream<'a> {
    Pump(ZlibRowPump<'a>),
    Buffered { data: Vec<u8>, pos: usize, prev: Vec<u8>, cur: Vec<u8>, bpp: usize, has_prev: bool },
}

impl<'a> RowStream<'a> {
    fn new(
        bytes: &'a [u8], spec: RowPumpSpec, limits: DecodeLimits,
        scratch: &mut InflateScratch, ps: &mut RowPumpScratch,
    ) -> Result<Self, CodecError> {
        let expected_raw = spec.expected_raw as usize;
        if use_streaming_inflate(expected_raw, limits.max_bytes) {
            return Ok(Self::Pump(ZlibRowPump::with_scratch(bytes, spec, ps)?));
        }
        inflate_run_into_tail(bytes, spec.run, (0, expected_raw), limits, scratch, &mut ps.data, None)?;
        reuse_zeroed(&mut ps.prev_row, spec.max_row_bytes, limits.max_bytes)?;
        reuse_zeroed(&mut ps.cur_row, spec.max_row_bytes, limits.max_bytes)?;
        Ok(Self::Buffered {
            data: core::mem::take(&mut ps.data), pos: 0,
            prev: core::mem::take(&mut ps.prev_row), cur: core::mem::take(&mut ps.cur_row),
            bpp: spec.bpp, has_prev: false,
        })
    }

    #[inline]
    fn reset_pass(&mut self) {
        match self {
            Self::Pump(pump) => pump.reset_pass(),
            Self::Buffered { prev, has_prev, .. } => { prev.fill(0); *has_prev = false; }
        }
    }

    fn read_unfiltered(&mut self, row_bytes: usize) -> Result<&[u8], CodecError> {
        match self {
            Self::Pump(pump) => pump.read_unfiltered(row_bytes),
            Self::Buffered { data, pos, prev, cur, bpp, has_prev } => {
                let stride = row_bytes + 1;
                let prior = if *has_prev { &prev[..row_bytes] } else { &[][..] };
                unfilter_row(
                    data[*pos], *bpp, prior, &data[*pos + 1..*pos + stride], &mut cur[..row_bytes],
                )?;
                core::mem::swap(prev, cur);
                *pos += stride;
                *has_prev = true;
                Ok(&prev[..row_bytes])
            }
        }
    }

    #[inline]
    fn verify_end(&mut self) -> Result<(), CodecError> {
        match self { Self::Pump(pump) => pump.verify_zlib_end(), Self::Buffered { .. } => Ok(()) }
    }

    #[inline]
    fn return_scratch(self, ps: &mut RowPumpScratch) {
        match self {
            Self::Pump(pump) => pump.return_scratch(ps),
            Self::Buffered { data, prev, cur, .. } => {
                ps.data = data;
                ps.prev_row = prev;
                ps.cur_row = cur;
            }
        }
    }
}

/// Decodes a wide non-interlaced frame (`src_stride > dst_row_bytes`) row by row into `out`
/// (cleared and reserved by the caller) via `row_out`, without holding a full-frame `inflated`
/// buffer once above [`ZLIB_WINDOW_BYTES`].
fn stream_wide_rows(
    pump: &mut RowStream<'_>, height: u32, row_bytes: usize,
    row_out: &mut [u8], out: &mut Vec<u8>,
    mut expand: impl FnMut(&[u8], &mut [u8]) -> Result<(), CodecError>,
) -> Result<(), CodecError> {
    for _ in 0..height {
        let row = pump.read_unfiltered(row_bytes)?;
        expand(row, row_out)?;
        out.extend_from_slice(row_out);
    }
    pump.verify_end()?;
    debug_assert_eq!(out.len(), (height as usize) * row_out.len());
    Ok(())
}

/// Streams the 7 Adam7 interlace passes directly into caller-zeroed `out` without holding a
/// full-frame `inflated` buffer, skipping empty passes and resetting `prev_row` per pass.
fn stream_adam7_rows(
    pump: &mut RowStream<'_>, header: &PngHeader, w: u32, h: u32, out: &mut [u8],
    mut on_row: impl FnMut(usize, u32, u32, &[u8], &mut [u8]) -> Result<(), CodecError>,
) -> Result<(), CodecError> {
    for pass in 0..7 {
        let (pw, ph) = pass_dimensions(pass, w, h);
        if pw == 0 || ph == 0 {
            continue;
        }
        let prb = header.row_bytes(pw).ok_or(CodecError::InvalidDimensions)? as usize;
        pump.reset_pass();
        for py in 0..ph {
            let row = pump.read_unfiltered(prb)?;
            on_row(pass, py, pw, row, out)?;
        }
    }
    pump.verify_end()
}

/// Expands a tail-inflated non-interlaced frame (`src_stride <= dst_row_bytes`) forward in place.
///
/// With `tail_start == out_len - expected_raw`, `(tail_start + (y + 1) * src_stride) - (y + 1) *
/// dst_row_bytes == (h - 1 - y) * (dst_row_bytes - src_stride) >= 0`, so row `y` (unfiltered into
/// `cur_row` while keeping the prior row in `prev_row`) never overwrites unread rows `y + 1..h - 1`.
fn expand_tail_rows(
    inflated: &mut [u8], bpp: usize, h: u32, row_bytes: usize, dst_row_bytes: usize,
    ps: &mut RowPumpScratch, mut expand: impl FnMut(&[u8], &mut [u8]) -> Result<(), CodecError>,
) -> Result<(), CodecError> {
    let src_stride = row_bytes + 1;
    let max_bytes = inflated.len();
    let tail_start = max_bytes - (h as usize) * src_stride;
    reuse_zeroed(&mut ps.prev_row, row_bytes, max_bytes)?;
    reuse_zeroed(&mut ps.cur_row, row_bytes, max_bytes)?;
    for y in 0..(h as usize) {
        let s = tail_start + y * src_stride;
        let filter = inflated[s];
        let prev = if y == 0 { &[][..] } else { ps.prev_row.as_slice() };
        unfilter_row(filter, bpp, prev, &inflated[s + 1..s + src_stride], &mut ps.cur_row)?;
        let d = y * dst_row_bytes;
        expand(&ps.cur_row, &mut inflated[d..d + dst_row_bytes])?;
        core::mem::swap(&mut ps.prev_row, &mut ps.cur_row);
    }
    Ok(())
}

#[inline]
fn trim_in_place_buffer(inflated: &mut Vec<u8>, out_len: usize) {
    inflated.truncate(out_len);
    if inflated.capacity() > out_len.saturating_add(out_len >> 2) {
        inflated.shrink_to_fit();
    }
}

/// Incremental zero-fill step for multi-chunk tail inflation so each span is initialized once.
const TAIL_ZERO_STEP: usize = 64 * 1024;

/// Returns `Some(out_len - expected_raw)` when a non-interlaced frame fits inside the tail of its
/// expanded output buffer (`src_stride <= dst_row_bytes`), enabling single-allocation decode.
#[inline]
fn tail_offset(
    row_bytes: usize,
    dst_row_bytes: usize,
    height: u32,
    out_len: usize,
    expected_raw: usize,
) -> Option<usize> {
    let src_stride = row_bytes.checked_add(1)?;
    if src_stride > dst_row_bytes || src_stride.checked_mul(height as usize) != Some(expected_raw) {
        return None;
    }
    out_len.checked_sub(expected_raw)
}

/// Inflates `run` directly into `out[tail_start..out_len]` (reusing `out`'s capacity),
/// matching `inflate_run` errors (checksum, trailing bytes, output limit). `rune_deflate` anchors
/// LZ77 back-references and Adler-32 at `out_base = tail_start` for single-chunk streams, and
/// `ZlibInflater` writes strictly into `&mut out[dst_start..init_end]` with its own window.
fn inflate_run_into_tail(
    bytes: &[u8],
    run: ChunkRun,
    (tail_start, out_len): (usize, usize),
    limits: DecodeLimits,
    scratch: &mut InflateScratch,
    out: &mut Vec<u8>,
    mut on_retired: Option<&mut dyn FnMut(&mut [u8])>,
) -> Result<(), CodecError> {
    if run.is_empty() {
        return Err(CodecError::UnexpectedEof);
    }
    let expected_len = out_len.checked_sub(tail_start).ok_or(CodecError::InvalidDimensions)?;
    let cap_limit = expected_len.min(limits.max_bytes);
    reuse_vec(out, out_len, limits.max_bytes)?;
    out.resize(tail_start, 0);

    if run.non_empty_count == 1 {
        let (s, e) = run.first_payload;
        let compressed = &bytes[s..e];
        let res = match on_retired {
            Some(cb) => decompress_zlib_with_retired(compressed, out, out_len, scratch, cb),
            None => decompress_zlib_with_scratch(compressed, out, out_len, scratch),
        };
        let consumed = res.map_err(|err| match err {
            DeflateError::OutputLimitExceeded { needed } => CodecError::MemoryLimitExceeded {
                needed: needed.map(|n| n.saturating_sub(tail_start)),
                max: cap_limit,
            },
            other => map_deflate_err(other, cap_limit),
        })?;
        if consumed != compressed.len() {
            return Err(CodecError::TrailingData);
        }
        return if out.len() == out_len { Ok(()) } else { Err(CodecError::UnexpectedEof) };
    }

    let mut inflater = ZlibInflater::new_with_limit(expected_len as u64);
    let mut cursor = ChunkCursor::new(run, false);
    let (mut written, mut init_end, mut next_retire) = (0usize, tail_start, TAIL_ZERO_STEP);
    let mut pump = |inf: &mut ZlibInflater,
                    buf: &mut Vec<u8>,
                    done_bytes: &mut usize,
                    zeroed: &mut usize,
                    slice: &[u8]|
     -> Result<(), CodecError> {
        let mut pos = 0usize;
        loop {
            let dst_start = tail_start + *done_bytes;
            if dst_start == *zeroed && *zeroed < out_len {
                *zeroed = out_len.min((*zeroed).saturating_add(TAIL_ZERO_STEP));
                buf.resize(*zeroed, 0);
            }
            let p = inf
                .decompress(&slice[pos..], &mut buf[dst_start..*zeroed])
                .map_err(|err| map_deflate_err(err, cap_limit))?;
            *done_bytes += p.written;
            pos += p.consumed;
            if let Some(cb) = on_retired.as_deref_mut()
                && *done_bytes >= next_retire
            {
                cb(&mut buf[tail_start..tail_start + *done_bytes]);
                next_retire = (*done_bytes).saturating_add(TAIL_ZERO_STEP);
            }
            if p.done {
                return if pos < slice.len() { Err(CodecError::TrailingData) } else { Ok(()) };
            }
            if p.consumed == 0 && p.written == 0 {
                return Ok(());
            }
        }
    };

    while let Some((s, e)) = cursor.next_payload_range(bytes)? {
        if inflater.is_done() {
            return Err(CodecError::TrailingData);
        }
        pump(&mut inflater, out, &mut written, &mut init_end, &bytes[s..e])?;
    }
    if !inflater.is_done() {
        pump(&mut inflater, out, &mut written, &mut init_end, &[])?;
    }
    if !inflater.is_done() {
        return Err(CodecError::UnexpectedEof);
    }
    if inflater.buffered_input() > 0 {
        return Err(CodecError::TrailingData);
    }
    if written != expected_len {
        return Err(CodecError::UnexpectedEof);
    }
    debug_assert_eq!(out.len(), out_len);
    Ok(())
}

/// Reverses PNG scanline filters across all `height` contiguous non-interlaced rows in place,
/// compacting `height * (row_bytes + 1)` bytes into `inflated[..height * row_bytes]` without
/// allocating per-row scratch buffers or performing a second whole-frame copy.
///
/// Callers must call `inflated.truncate(height * row_bytes)` after a successful return.
fn unfilter_in_place_rows(
    inflated: &mut [u8], height: usize, row_bytes: usize, bpp: usize,
) -> Result<(), CodecError> {
    let src_stride = row_bytes.checked_add(1).ok_or(CodecError::InvalidDimensions)?;
    let expected = height.checked_mul(src_stride).ok_or(CodecError::InvalidDimensions)?;
    if inflated.len() != expected {
        return Err(CodecError::InvalidBufferLength { expected, actual: inflated.len() });
    }
    unfilter_in_place_range(inflated, 0, height, row_bytes, bpp)
}

/// Unfilters scanlines `start_y..end_y` in place, assuming `0..start_y` are already compacted at
/// `inflated[..start_y * row_bytes]` and `inflated.len() >= end_y * (row_bytes + 1)`.
fn unfilter_in_place_range(
    inflated: &mut [u8], start_y: usize, end_y: usize, row_bytes: usize, bpp: usize,
) -> Result<(), CodecError> {
    let mut y = start_y;
    while y < end_y {
        let d = y * row_bytes;
        let (done, rest) = inflated.split_at_mut(d);
        let filter = rest[y];
        let shift = y + 1;
        if filter == 4 && bpp == 4 && y > 0 && y + 1 < end_y && row_bytes >= 4
            && row_bytes.is_multiple_of(4) && rest[row_bytes + shift] == 4
        {
            unfilter_paeth_pair_shifted(&done[d - row_bytes..d], rest, row_bytes, shift);
            y += 2;
            continue;
        }
        let prev = if y == 0 { &[][..] } else { &done[d - row_bytes..d] };
        if shift >= row_bytes {
            let (dst_gap, src_tail) = rest.split_at_mut(shift);
            unfilter_row(filter, bpp, prev, &src_tail[..row_bytes], &mut dst_gap[..row_bytes])?;
        } else {
            unfilter_row_shifted(filter, bpp, prev, &mut rest[..shift + row_bytes], row_bytes, shift)?;
        }
        y += 1;
    }
    Ok(())
}

/// Row-by-row streaming decoder for non-interlaced PNG images (avoids allocating a full expanded
/// output frame buffer, useful for streaming downsamplers).
#[derive(Debug)]
pub struct PngRowReader {
    info: PngInfo,
    inflated: Vec<u8>,
    prev_row: Vec<u8>,
    cur_row: Vec<u8>,
    palette_straight: Option<PaletteLut>,
    palette_premul: Option<PaletteLut>,
    row_bytes: usize,
    bpp: usize,
    next_y: usize,
    failed: Option<CodecError>,
}

impl PngRowReader {
    /// Opens a non-interlaced PNG for row-by-row decoding under `limits`.
    ///
    /// Returns [`CodecError::UnsupportedFormat`] for Adam7-interlaced PNGs.
    pub fn new(bytes: &[u8], limits: DecodeLimits) -> Result<Self, CodecError> {
        let mut scratch = InflateScratch::new();
        let parsed = parse_png(bytes, limits, &mut scratch, ParseMode::Full)?;
        if parsed.info.interlaced() {
            return Err(CodecError::UnsupportedFormat);
        }
        let header = parsed.info.header();
        let (w, h) = (header.width, header.height);
        let row_bytes = limits.check_bytes(
            header
                .row_bytes(w)
                .ok_or(CodecError::MemoryLimitExceeded { needed: None, max: limits.max_bytes })?,
        )?;
        let expected_raw = limits.check_bytes(
            header
                .filtered_bytes(w, h)
                .ok_or(CodecError::MemoryLimitExceeded { needed: None, max: limits.max_bytes })?,
        )?;
        let palette_straight = PaletteLut::from_info(&parsed.info, AlphaMode::Straight)?;
        let palette_premul = PaletteLut::from_info(&parsed.info, AlphaMode::Premultiplied)?;
        let inflated = inflate_run(bytes, parsed.idat_run, expected_raw, limits, &mut scratch)?;
        let prev_row = try_alloc_zeroed(row_bytes, limits.max_bytes)?;
        let cur_row = try_alloc_zeroed(row_bytes, limits.max_bytes)?;
        Ok(Self {
            bpp: header.filter_bpp(),
            info: parsed.info,
            inflated,
            prev_row,
            cur_row,
            palette_straight,
            palette_premul,
            row_bytes,
            next_y: 0,
            failed: None,
        })
    }

    /// Returns parsed PNG metadata.
    #[inline]
    pub fn info(&self) -> &PngInfo {
        &self.info
    }

    /// Returns the native unfiltered row width in bytes.
    #[inline]
    pub const fn raw_row_bytes(&self) -> usize {
        self.row_bytes
    }

    fn latch_step<F>(&mut self, f: F) -> Result<bool, CodecError>
    where
        F: FnOnce(&mut Self) -> Result<bool, CodecError>,
    {
        if let Some(err) = self.failed {
            return Err(err);
        }
        let res = f(self);
        if let Err(err) = res {
            self.failed = Some(err);
        }
        res
    }

    fn unfilter_next_row(&mut self) -> Result<bool, CodecError> {
        if self.next_y >= self.info.height as usize {
            return Ok(false);
        }
        let stride = self.row_bytes + 1;
        let s = self.next_y * stride;
        let filter = self.inflated[s];
        let prev = if self.next_y == 0 { &[][..] } else { self.prev_row.as_slice() };
        unfilter_row(filter, self.bpp, prev, &self.inflated[s + 1..s + stride], &mut self.cur_row)?;
        Ok(true)
    }

    /// Decodes the next scanline into `out` (`width * 4` bytes) as RGBA8.
    ///
    /// Returns `Ok(false)` once all rows have been read.
    pub fn next_row_rgba8(&mut self, alpha: AlphaMode, out: &mut [u8]) -> Result<bool, CodecError> {
        let expected = (self.info.width as usize).checked_mul(4).ok_or(CodecError::InvalidDimensions)?;
        if out.len() != expected {
            return Err(CodecError::InvalidBufferLength { expected, actual: out.len() });
        }
        self.latch_step(|this| {
            if !this.unfilter_next_row()? {
                return Ok(false);
            }
            let lut = match alpha {
                AlphaMode::Straight => this.palette_straight.as_ref(),
                AlphaMode::Premultiplied => this.palette_premul.as_ref(),
            };
            expand_row_rgba8(
                this.info.color_type,
                this.info.bit_depth,
                this.info.trns.as_ref(),
                lut,
                this.info.width as usize,
                alpha,
                &this.cur_row,
                out,
            )?;
            core::mem::swap(&mut this.prev_row, &mut this.cur_row);
            this.next_y += 1;
            Ok(true)
        })
    }

    /// Decodes the next scanline of an opaque PNG into `out` (`width * 3` bytes) as RGB8.
    ///
    /// Returns [`CodecError::UnsupportedFormat`] if the image is not opaque, or `Ok(false)` at EOF.
    pub fn next_row_rgb8(&mut self, out: &mut [u8]) -> Result<bool, CodecError> {
        if !self.info.is_opaque() {
            return Err(CodecError::UnsupportedFormat);
        }
        let expected = (self.info.width as usize).checked_mul(3).ok_or(CodecError::InvalidDimensions)?;
        if out.len() != expected {
            return Err(CodecError::InvalidBufferLength { expected, actual: out.len() });
        }
        self.latch_step(|this| {
            if !this.unfilter_next_row()? {
                return Ok(false);
            }
            expand_row_rgb8(
                this.info.color_type,
                this.info.bit_depth,
                this.palette_straight.as_ref(),
                this.info.width as usize,
                &this.cur_row,
                out,
            )?;
            core::mem::swap(&mut this.prev_row, &mut this.cur_row);
            this.next_y += 1;
            Ok(true)
        })
    }

    /// Reads the next unfiltered native scanline into `out` ([`Self::raw_row_bytes`] bytes).
    pub fn next_row_raw(&mut self, out: &mut [u8]) -> Result<bool, CodecError> {
        if out.len() != self.row_bytes {
            return Err(CodecError::InvalidBufferLength {
                expected: self.row_bytes,
                actual: out.len(),
            });
        }
        self.latch_step(|this| {
            if !this.unfilter_next_row()? {
                return Ok(false);
            }
            out.copy_from_slice(&this.cur_row);
            core::mem::swap(&mut this.prev_row, &mut this.cur_row);
            this.next_y += 1;
            Ok(true)
        })
    }
}

#[cfg(test)]
#[path = "decode_fast_tests.rs"]
mod fast_tests;
