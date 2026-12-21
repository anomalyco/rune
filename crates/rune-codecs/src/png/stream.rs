//! Truly incremental row-by-row PNG decoder backed by [`rune_deflate::ZlibInflater`].
//!
//! Keeps peak memory proportional to one scanline plus the 32 KiB DEFLATE sliding window (never
//! allocating the full inflated image, concatenating `IDAT` chunks, or storing a `Vec` of `IDAT`
//! chunk offsets), allowing large multi-`IDAT` non-interlaced PNGs to stream directly into
//! downsamplers under tight [`DecodeLimits::max_bytes`] caps.

use alloc::vec::Vec;

use rune_deflate::{InflateScratch, ZlibInflater};

use crate::error::{map_deflate_err, try_alloc_zeroed};
use crate::{AlphaMode, CodecError, DecodeLimits};

use super::PngInfo;
use super::chunks::{ChunkCursor, ChunkRun, ParseMode, parse_png};
use super::filter::unfilter_row;
use super::pixel::{PaletteLut, expand_row_rgb8, expand_row_rgba8};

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
        if run.is_empty() {
            return Err(CodecError::UnexpectedEof);
        }
        let max_stride = max_row_bytes
            .checked_add(1)
            .ok_or(CodecError::MemoryLimitExceeded { needed: None, max: max_bytes })?;
        let raw_row = try_alloc_zeroed(max_stride, max_bytes)?;
        let prev_row = try_alloc_zeroed(max_row_bytes, max_bytes)?;
        let cur_row = try_alloc_zeroed(max_row_bytes, max_bytes)?;
        Ok(Self {
            bytes,
            cursor: ChunkCursor::new(run, verify_crc),
            cur_start: 0,
            cur_end: 0,
            inflater: ZlibInflater::new_with_limit(expected_raw),
            raw_row,
            prev_row,
            cur_row,
            bpp,
            max_bytes,
            has_prev: false,
            verified_end: false,
        })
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

    /// Consumes the pump after all expected rows have been read and runs [`Self::verify_zlib_end`].
    #[inline]
    pub(crate) fn finish(mut self) -> Result<(), CodecError> {
        self.verify_zlib_end()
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
}
