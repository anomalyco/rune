//! Truly incremental row-by-row PNG decoder backed by [`rune_deflate::ZlibInflater`].
//!
//! Keeps peak memory proportional to one scanline plus the 32 KiB DEFLATE sliding window (never
//! allocating the full inflated image, concatenating `IDAT` chunks, or storing a `Vec` of `IDAT`
//! chunk offsets), allowing large multi-`IDAT` non-interlaced PNGs to stream directly into
//! downsamplers under tight [`DecodeLimits::max_bytes`] caps.

use alloc::vec::Vec;

use rune_deflate::{InflateScratch, ZlibInflater};

use crate::error::map_deflate_err;
use crate::{AlphaMode, CodecError, DecodeLimits};

use super::PngInfo;
use super::chunks::{ChunkCursor, ChunkRun, ParseMode, parse_png};
use super::filter::unfilter_row;
use super::pixel::{PaletteLut, expand_row_rgb8, expand_row_rgba8};

/// Reusable per-scanline scratch buffers retained across sequential frames (such as APNG).
///
/// [`ZlibInflater`] does not currently expose a public reset API, so only these `Vec<u8>`
/// capacities are retained here; callers clear and re-check limits before each frame.
#[derive(Debug, Default)]
pub(crate) struct RowPumpScratch {
    pub(crate) raw_row: Vec<u8>,
    pub(crate) prev_row: Vec<u8>,
    pub(crate) cur_row: Vec<u8>,
    pub(crate) row_out: Vec<u8>,
    pub(crate) data: Vec<u8>,
}

/// Configuration for creating a [`ZlibRowPump`] over one PNG/APNG [`ChunkRun`].
#[derive(Clone, Copy, Debug)]
pub(crate) struct RowPumpSpec {
    pub(crate) run: ChunkRun,
    pub(crate) verify_crc: bool,
    pub(crate) max_row_bytes: usize,
    pub(crate) bpp: usize,
    pub(crate) expected_raw: u64,
    pub(crate) max_bytes: usize,
}

/// Clears `buf` and reserves at least `cap` bytes without shrinking existing capacity, enforcing
/// `max_bytes` even when `buf` already holds sufficient capacity.
#[inline]
pub(crate) fn reuse_vec(
    buf: &mut Vec<u8>,
    cap: usize,
    max_bytes: usize,
) -> Result<(), CodecError> {
    buf.clear();
    if cap > (isize::MAX as usize) {
        return Err(CodecError::MemoryLimitExceeded { needed: None, max: max_bytes });
    }
    if cap > max_bytes {
        return Err(CodecError::MemoryLimitExceeded { needed: Some(cap), max: max_bytes });
    }
    if buf.capacity() < cap {
        buf.try_reserve_exact(cap).map_err(|_| CodecError::OutOfMemory)?;
    }
    Ok(())
}

/// Clears `buf` and fills it with `len` zero bytes without shrinking existing capacity, enforcing
/// `max_bytes` even when `buf` already holds sufficient capacity.
#[inline]
pub(crate) fn reuse_zeroed(
    buf: &mut Vec<u8>,
    len: usize,
    max_bytes: usize,
) -> Result<(), CodecError> {
    reuse_vec(buf, len, max_bytes)?;
    buf.resize(len, 0);
    Ok(())
}

/// Shared incremental zlib scanline pump reading one filtered PNG/APNG scanline at a time from a
/// [`ChunkRun`] into bounded single-row scratch buffers.
///
/// Handles empty chunks, multi-chunk `IDAT`/`fdAT` runs, optional per-chunk CRC-32 checks,
/// Adler-32 trailer validation, and strict output-size / trailing-byte rejection without
/// allocating the full inflated image.
#[derive(Debug)]
pub(crate) struct ZlibRowPump<'a> {
    bytes: &'a [u8],
    cursor: ChunkCursor,
    cur_start: usize,
    cur_end: usize,
    inflater: ZlibInflater,
    raw_row: Vec<u8>,
    prev_row: Vec<u8>,
    cur_row: Vec<u8>,
    bpp: usize,
    max_bytes: usize,
    has_prev: bool,
    verified_end: bool,
}

impl<'a> ZlibRowPump<'a> {
    /// Creates a row pump over `run`, sizing single-row scratch buffers for scanlines up to
    /// `max_row_bytes` (plus one filter byte) and capping inflated output at `expected_raw`.
    ///
    /// Returns [`CodecError::UnexpectedEof`] immediately if `run` contains no payload bytes.
    pub(crate) fn new(
        bytes: &'a [u8],
        run: ChunkRun,
        verify_crc: bool,
        max_row_bytes: usize,
        bpp: usize,
        expected_raw: u64,
        max_bytes: usize,
    ) -> Result<Self, CodecError> {
        let spec = RowPumpSpec { run, verify_crc, max_row_bytes, bpp, expected_raw, max_bytes };
        Self::with_scratch(bytes, spec, &mut RowPumpScratch::default())
    }

    /// Like [`Self::new`], reusing and zeroing the scanline buffers held in `scratch`.
    ///
    /// Call [`Self::return_scratch`] when done to retain those capacities for a later frame.
    pub(crate) fn with_scratch(
        bytes: &'a [u8],
        spec: RowPumpSpec,
        scratch: &mut RowPumpScratch,
    ) -> Result<Self, CodecError> {
        if spec.run.is_empty() {
            return Err(CodecError::UnexpectedEof);
        }
        let max_stride = spec
            .max_row_bytes
            .checked_add(1)
            .ok_or(CodecError::MemoryLimitExceeded { needed: None, max: spec.max_bytes })?;
        reuse_zeroed(&mut scratch.raw_row, max_stride, spec.max_bytes)?;
        reuse_zeroed(&mut scratch.prev_row, spec.max_row_bytes, spec.max_bytes)?;
        reuse_zeroed(&mut scratch.cur_row, spec.max_row_bytes, spec.max_bytes)?;
        Ok(Self {
            bytes,
            cursor: ChunkCursor::new(spec.run, spec.verify_crc),
            cur_start: 0,
            cur_end: 0,
            inflater: ZlibInflater::new_with_limit(spec.expected_raw),
            raw_row: core::mem::take(&mut scratch.raw_row),
            prev_row: core::mem::take(&mut scratch.prev_row),
            cur_row: core::mem::take(&mut scratch.cur_row),
            bpp: spec.bpp,
            max_bytes: spec.max_bytes,
            has_prev: false,
            verified_end: false,
        })
    }

    /// Returns the scanline scratch allocations into `scratch` for reuse by a later frame.
    #[inline]
    pub(crate) fn return_scratch(self, scratch: &mut RowPumpScratch) {
        scratch.raw_row = self.raw_row;
        scratch.prev_row = self.prev_row;
        scratch.cur_row = self.cur_row;
    }

    fn current_chunk(&mut self) -> Result<&'a [u8], CodecError> {
        if self.cur_start == self.cur_end {
            if let Some((s, e)) = self.cursor.next_payload_range(self.bytes)? {
                self.cur_start = s;
                self.cur_end = e;
            }
        }
        Ok(&self.bytes[self.cur_start..self.cur_end])
    }

    /// Resets prior-scanline predictor state at the start of an Adam7 interlace pass.
    #[inline]
    pub(crate) fn reset_pass(&mut self) {
        self.prev_row.fill(0);
        self.has_prev = false;
    }

    /// Inflates exactly `stride` filtered scanline bytes (filter byte plus payload) into `raw_row`.
    pub(crate) fn read_row(&mut self, stride: usize) -> Result<&[u8], CodecError> {
        debug_assert!(stride <= self.raw_row.len());
        let mut filled = 0usize;
        while filled < stride {
            let chunk = self.current_chunk()?;
            let progress = self
                .inflater
                .decompress(chunk, &mut self.raw_row[filled..stride])
                .map_err(|e| map_deflate_err(e, self.max_bytes))?;
            self.cur_start += progress.consumed;
            filled += progress.written;
            if filled < stride && progress.consumed == 0 && progress.written == 0 {
                return Err(CodecError::UnexpectedEof);
            }
        }
        Ok(&self.raw_row[..stride])
    }

    /// Inflates and unfilters one scanline of `row_bytes` native bytes (`stride = row_bytes + 1`),
    /// advancing the stored previous row and returning the newly unfiltered scanline slice.
    pub(crate) fn read_unfiltered(&mut self, row_bytes: usize) -> Result<&[u8], CodecError> {
        let stride = row_bytes + 1;
        self.read_row(stride)?;
        let filter = self.raw_row[0];
        let prev = if self.has_prev { &self.prev_row[..row_bytes] } else { &[][..] };
        unfilter_row(
            filter,
            self.bpp,
            prev,
            &self.raw_row[1..stride],
            &mut self.cur_row[..row_bytes],
        )?;
        core::mem::swap(&mut self.prev_row, &mut self.cur_row);
        self.has_prev = true;
        Ok(&self.prev_row[..row_bytes])
    }

    #[inline]
    fn current_row(&self, row_bytes: usize) -> &[u8] {
        &self.prev_row[..row_bytes]
    }

    /// Advances the zlib stream to completion, checking the Adler-32 trailer, trailing bytes
    /// (inline, buffered, or in subsequent chunks), and CRCs of any remaining empty chunks.
    pub(crate) fn verify_zlib_end(&mut self) -> Result<(), CodecError> {
        if self.verified_end {
            return Ok(());
        }
        while !self.inflater.is_done() {
            let chunk = self.current_chunk()?;
            let progress = self
                .inflater
                .decompress(chunk, &mut [])
                .map_err(|e| map_deflate_err(e, self.max_bytes))?;
            self.cur_start += progress.consumed;
            if !progress.done && progress.consumed == 0 {
                return Err(CodecError::UnexpectedEof);
            }
        }
        if self.cur_start < self.cur_end
            || self.inflater.buffered_input() > 0
            || self.cursor.drain_and_has_more(self.bytes)?
        {
            return Err(CodecError::TrailingData);
        }
        self.verified_end = true;
        Ok(())
    }
}

/// Incremental, zero-copy-`IDAT` row-by-row decoder for non-interlaced PNG images.
#[derive(Debug)]
pub struct PngStreamReader<'a> {
    info: PngInfo,
    pump: ZlibRowPump<'a>,
    palette_straight: Option<PaletteLut>,
    palette_premul: Option<PaletteLut>,
    row_bytes: usize,
    next_y: usize,
    failed: Option<CodecError>,
}

impl<'a> PngStreamReader<'a> {
    /// Opens a non-interlaced PNG for incremental row-by-row streaming under `limits`.
    ///
    /// Enforces `limits.check_dimensions` and caps per-row buffers and metadata (`iCCP`, `eXIf`,
    /// `PLTE`) at `limits.max_bytes` without requiring the full inflated image or an `IDAT` offset
    /// table to fit inside `limits.max_bytes`. Each `IDAT` chunk's CRC-32 is verified once as it
    /// is visited during streaming.
    ///
    /// Returns [`CodecError::UnsupportedFormat`] for Adam7-interlaced PNGs.
    pub fn new(bytes: &'a [u8], limits: DecodeLimits) -> Result<Self, CodecError> {
        let mut scratch = InflateScratch::new();
        let parsed = parse_png(bytes, limits, &mut scratch, ParseMode::Stream)?;
        if parsed.info.interlaced() {
            return Err(CodecError::UnsupportedFormat);
        }
        if parsed.idat_run.is_empty() {
            return Err(CodecError::UnexpectedEof);
        }
        let header = parsed.info.header();
        let (w, h) = (header.width, header.height);
        let row_bytes_u64 = header.row_bytes(w).ok_or(CodecError::MemoryLimitExceeded {
            needed: None,
            max: limits.max_bytes,
        })?;
        let row_bytes = limits.check_bytes(row_bytes_u64)?;
        let stride_u64 = row_bytes_u64.checked_add(1).ok_or(CodecError::MemoryLimitExceeded {
            needed: None,
            max: limits.max_bytes,
        })?;
        limits.check_bytes(stride_u64)?;
        let expected_raw = header.filtered_bytes(w, h).ok_or(CodecError::MemoryLimitExceeded {
            needed: None,
            max: limits.max_bytes,
        })?;
        let palette_straight = PaletteLut::from_info(&parsed.info, AlphaMode::Straight)?;
        let palette_premul = PaletteLut::from_info(&parsed.info, AlphaMode::Premultiplied)?;
        let pump = ZlibRowPump::new(
            bytes,
            parsed.idat_run,
            true,
            row_bytes,
            header.filter_bpp(),
            expected_raw,
            limits.max_bytes,
        )?;
        Ok(Self {
            info: parsed.info,
            pump,
            palette_straight,
            palette_premul,
            row_bytes,
            next_y: 0,
            failed: None,
        })
    }

    /// Returns parsed PNG metadata (including pre- and post-`IDAT` `eXIf`).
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
        let height = self.info.height as usize;
        if self.next_y >= height {
            return Ok(false);
        }
        self.pump.read_unfiltered(self.row_bytes)?;
        if self.next_y + 1 == height {
            self.pump.verify_zlib_end()?;
        }
        Ok(true)
    }

    /// Decodes the next scanline into `out` (`width * 4` bytes) as RGBA8.
    ///
    /// Returns `Ok(false)` once all rows have been read.
    pub fn next_row_rgba8(&mut self, alpha: AlphaMode, out: &mut [u8]) -> Result<bool, CodecError> {
        let expected =
            (self.info.width as usize).checked_mul(4).ok_or(CodecError::InvalidDimensions)?;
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
                this.pump.current_row(this.row_bytes),
                out,
            )?;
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
        let expected =
            (self.info.width as usize).checked_mul(3).ok_or(CodecError::InvalidDimensions)?;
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
                this.pump.current_row(this.row_bytes),
                out,
            )?;
            this.next_y += 1;
            Ok(true)
        })
    }

    /// Inflates and unfilters the next native scanline ([`Self::raw_row_bytes`] bytes) without
    /// palette expansion, color conversion, or copying into a caller buffer.
    ///
    /// The returned slice omits the leading filter-type byte, keeps sub-byte samples packed
    /// MSB-first with trailing padding bits preserved, does not range-check palette indices for
    /// indexed PNGs, and remains valid until the next call advancing the reader. Returns
    /// `Ok(None)` once all rows have been read.
    pub fn next_row_raw(&mut self) -> Result<Option<&[u8]>, CodecError> {
        let has_row = self.latch_step(|this| {
            if !this.unfilter_next_row()? {
                return Ok(false);
            }
            this.next_y += 1;
            Ok(true)
        })?;
        if has_row { Ok(Some(self.pump.current_row(self.row_bytes))) } else { Ok(None) }
    }
}
