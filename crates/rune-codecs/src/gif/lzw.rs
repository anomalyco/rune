//! Safe, variable-width GIF LZW decoder (2..=12 bits, LSB-first, deferred clear code).

use alloc::vec::Vec;

use crate::CodecError;

const MAX_CODES: usize = 4096;
const MAX_CODE_BITS: u8 = 12;
const NO_PREFIX: u16 = u16::MAX;
/// Palette indices buffered on the stack in `LzwState::decode_into` before flushing to the sink.
const PIXEL_BATCH_CAP: usize = 256;
/// Pixels expanded per stack-staged `Vec::extend_from_slice` write on linear frames (`256` B).
const RGBA_BATCH_PIXELS: usize = 64;
const RGBA_BATCH_BYTES: usize = RGBA_BATCH_PIXELS * 4;

/// Reusable fixed-capacity LZW dictionary and reversal stack (28 KiB, boxed by [`super::GifDecoder`]).
#[derive(Debug)]
pub(crate) struct LzwState {
    prefix: [u16; MAX_CODES],
    suffix: [u8; MAX_CODES],
    first: [u8; MAX_CODES],
    length: [u16; MAX_CODES],
    stack: [u8; MAX_CODES],
}

impl LzwState {
    pub(crate) fn new() -> Self {
        Self {
            prefix: [NO_PREFIX; MAX_CODES],
            suffix: [0u8; MAX_CODES],
            first: [0u8; MAX_CODES],
            length: [0u16; MAX_CODES],
            stack: [0u8; MAX_CODES],
        }
    }

    fn init_roots(&mut self, clear_code: usize) {
        for i in 0..clear_code {
            self.prefix[i] = NO_PREFIX;
            self.suffix[i] = i as u8;
            self.first[i] = i as u8;
            self.length[i] = 1;
        }
    }

    /// Expands `code` (`clear_code < code < next_code`) directly into `batch`, flushing through
    /// `sink` when the stack buffer lacks room or when the string exceeds `PIXEL_BATCH_CAP`.
    #[inline]
    fn push_code(
        &mut self,
        code: u16,
        batch: &mut PixelBatch,
        sink: &mut FramePixelSink<'_>,
    ) -> Result<(), CodecError> {
        let len = usize::from(self.length[usize::from(code)]);
        if len == 0 || len > MAX_CODES {
            return Err(CodecError::InvalidLzwCode);
        }
        if len > batch.remaining {
            // Interlaced sinks write accepted prefix pixels up to the frame boundary before
            // failing, whereas linear sinks reject the overflowing slice atomically.
            if batch.remaining > 0 && sink.is_interlaced() {
                batch.flush(sink)?;
                let sp = MAX_CODES - len;
                expand_chain(&self.prefix, &self.suffix, code, &mut self.stack[sp..])?;
                let res = sink.push_slice(&self.stack[sp..]);
                batch.remaining = sink.remaining_pixels();
                return res;
            }
            return Err(CodecError::TrailingData);
        }
        if len <= PIXEL_BATCH_CAP {
            if len > PIXEL_BATCH_CAP - batch.len {
                batch.flush(sink)?;
            }
            let start = batch.len;
            let end = start + len;
            expand_chain(&self.prefix, &self.suffix, code, &mut batch.buf[start..end])?;
            batch.len = end;
            batch.remaining -= len;
            return Ok(());
        }
        batch.flush(sink)?;
        let sp = MAX_CODES - len;
        expand_chain(&self.prefix, &self.suffix, code, &mut self.stack[sp..])?;
        sink.push_slice(&self.stack[sp..])?;
        batch.remaining -= len;
        Ok(())
    }

    #[inline]
    fn insert(
        &mut self,
        prev: u16,
        suffix: u8,
        next_code: &mut u16,
        code_size: &mut u8,
    ) -> Result<(), CodecError> {
        let slot = usize::from(*next_code);
        let prev_idx = usize::from(prev);
        let new_len = self.length[prev_idx]
            .checked_add(1)
            .filter(|&l| usize::from(l) <= MAX_CODES)
            .ok_or(CodecError::InvalidLzwCode)?;
        self.prefix[slot] = prev;
        self.suffix[slot] = suffix;
        self.first[slot] = self.first[prev_idx];
        self.length[slot] = new_len;
        *next_code += 1;
        if *next_code == (1u16 << *code_size) && *code_size < MAX_CODE_BITS {
            *code_size += 1;
        }
        Ok(())
    }

    /// Decodes one GIF image's LZW sub-block stream directly into `sink`, then drains any
    /// remaining sub-blocks through the `0x00` terminator and returns the byte offset after it.
    ///
    /// Enforces exact frame pixel count: returns [`CodecError::UnexpectedEof`] if fewer than
    /// `width * height` pixels are decoded and [`CodecError::TrailingData`] if a code decodes
    /// pixels past `width * height`. For real-world compatibility with encoders that omit the
    /// trailing EOI code, hitting the `0x00` sub-block terminator without an EOI code succeeds
    /// only when `sink` is already full.
    pub(crate) fn decode_into(
        &mut self,
        bytes: &[u8],
        start_pos: usize,
        min_code_size: u8,
        sink: &mut FramePixelSink<'_>,
    ) -> Result<usize, CodecError> {
        // GIF89a Appendix F restricts pixel bit widths to 1..=8 (LZW min code size 2..=8).
        if !(2..=8).contains(&min_code_size) {
            return Err(CodecError::InvalidLzwCode);
        }
        let mut reader = BitReader::new(bytes, start_pos);
        let mut batch = PixelBatch::new(sink.remaining_pixels());
        let loop_res = self.decode_loop(&mut reader, min_code_size, &mut batch, sink);
        // Always flush accepted pixels before propagating an error so `sink` matches the exact
        // partial-output bytes and remaining capacity of unbatched decoding.
        let flush_res = batch.flush(sink);
        loop_res?;
        flush_res?;
        if sink.remaining_pixels() != 0 {
            return Err(CodecError::UnexpectedEof);
        }
        reader.drain()
    }

    fn decode_loop(
        &mut self,
        reader: &mut BitReader<'_>,
        min_code_size: u8,
        batch: &mut PixelBatch,
        sink: &mut FramePixelSink<'_>,
    ) -> Result<(), CodecError> {
        let clear_code = 1u16 << min_code_size;
        let eoi_code = clear_code + 1;
        let init_code_size = min_code_size + 1;
        self.init_roots(usize::from(clear_code));

        let mut code_size = init_code_size;
        let mut next_code = eoi_code + 1;
        let mut prev_code: Option<u16> = None;

        loop {
            let Some(code) = reader.read_bits(code_size)? else {
                // Real-world compatibility: accept an omitted trailing EOI code only when the
                // frame buffer already holds the exact `width * height` pixels; otherwise error.
                if batch.remaining == 0 {
                    break;
                }
                return Err(CodecError::UnexpectedEof);
            };
            if code == clear_code {
                code_size = init_code_size;
                next_code = eoi_code + 1;
                prev_code = None;
                continue;
            }
            if code == eoi_code {
                break;
            }
            if code < next_code {
                let first = self.first[usize::from(code)];
                if code < clear_code {
                    batch.push(first, sink)?;
                } else {
                    self.push_code(code, batch, sink)?;
                }
                if let Some(prev) = prev_code {
                    if usize::from(next_code) < MAX_CODES {
                        self.insert(prev, first, &mut next_code, &mut code_size)?;
                    }
                    // When `next_code == 4096`, stay at 12 bits until a deferred clear code arrives.
                }
                prev_code = Some(code);
            } else if code == next_code && usize::from(next_code) < MAX_CODES {
                let Some(prev) = prev_code else {
                    return Err(CodecError::InvalidLzwCode);
                };
                let first = self.first[usize::from(prev)];
                if prev < clear_code {
                    batch.push(first, sink)?;
                } else {
                    self.push_code(prev, batch, sink)?;
                }
                batch.push(first, sink)?;
                self.insert(prev, first, &mut next_code, &mut code_size)?;
                prev_code = Some(code);
            } else {
                return Err(CodecError::InvalidLzwCode);
            }
        }
        Ok(())
    }
}

/// Walks the dictionary chain for `code` into `dst` in decoded order (`dst.len() == length[code]`).
#[inline]
fn expand_chain(
    prefix: &[u16; MAX_CODES],
    suffix: &[u8; MAX_CODES],
    code: u16,
    dst: &mut [u8],
) -> Result<(), CodecError> {
    let mut cur = code;
    for slot in dst.iter_mut().rev() {
        let idx = usize::from(cur);
        if idx >= MAX_CODES {
            return Err(CodecError::InvalidLzwCode);
        }
        *slot = suffix[idx];
        cur = prefix[idx];
    }
    if cur != NO_PREFIX {
        return Err(CodecError::InvalidLzwCode);
    }
    Ok(())
}

/// Stack-resident batch of decoded palette indices, tracking `remaining` frame capacity so
/// `CodecError::TrailingData` is still raised immediately on the overflowing code.
struct PixelBatch {
    buf: [u8; PIXEL_BATCH_CAP],
    len: usize,
    remaining: usize,
}

impl PixelBatch {
    #[inline]
    const fn new(remaining: usize) -> Self {
        Self { buf: [0u8; PIXEL_BATCH_CAP], len: 0, remaining }
    }

    #[inline]
    fn push(&mut self, idx: u8, sink: &mut FramePixelSink<'_>) -> Result<(), CodecError> {
        if self.remaining == 0 {
            return Err(CodecError::TrailingData);
        }
        if self.len == PIXEL_BATCH_CAP {
            sink.push_slice(&self.buf)?;
            self.len = 0;
        }
        self.buf[self.len] = idx;
        self.len += 1;
        self.remaining -= 1;
        Ok(())
    }

    #[inline]
    fn flush(&mut self, sink: &mut FramePixelSink<'_>) -> Result<(), CodecError> {
        if self.len > 0 {
            let len = self.len;
            self.len = 0;
            sink.push_slice(&self.buf[..len])?;
        }
        Ok(())
    }
}

/// Fused index-to-RGBA8 + optional 4-pass GIF de-interlacing pixel sink.
///
/// Non-interlaced frames append directly into a pre-reserved empty [`Vec`] so callers skip
/// pre-zeroing `width * height * 4` bytes; interlaced frames scatter into a pre-sized slice.
pub(crate) struct FramePixelSink<'a> {
    lut: &'a [[u8; 4]; 256],
    mode: SinkMode<'a>,
}

enum SinkMode<'a> {
    Linear { out: &'a mut Vec<u8>, rgba_len: usize },
    Interlaced(InterlacedSink<'a>),
}

struct InterlacedSink<'a> {
    out: &'a mut [u8],
    width: usize,
    height: usize,
    x: usize,
    y: usize,
    pass: usize,
    remaining: usize,
}

const INTERLACE_START: [usize; 4] = [0, 4, 2, 1];
const INTERLACE_STEP: [usize; 4] = [8, 8, 4, 2];

impl<'a> FramePixelSink<'a> {
    pub(crate) fn new_linear(
        out: &'a mut Vec<u8>,
        rgba_len: usize,
        lut: &'a [[u8; 4]; 256],
    ) -> Self {
        debug_assert!(out.is_empty());
        debug_assert!(out.capacity() >= rgba_len);
        debug_assert_eq!(rgba_len % 4, 0);
        Self { lut, mode: SinkMode::Linear { out, rgba_len } }
    }

    pub(crate) fn new_interlaced(
        out: &'a mut [u8],
        lut: &'a [[u8; 4]; 256],
        width: usize,
        height: usize,
    ) -> Self {
        debug_assert!(width > 0 && height > 0);
        debug_assert_eq!(out.len(), width * height * 4);
        Self {
            lut,
            mode: SinkMode::Interlaced(InterlacedSink {
                out,
                width,
                height,
                x: 0,
                y: 0,
                pass: 0,
                remaining: width * height,
            }),
        }
    }

    #[inline]
    fn is_interlaced(&self) -> bool {
        matches!(self.mode, SinkMode::Interlaced(_))
    }

    #[inline]
    pub(crate) fn remaining_pixels(&self) -> usize {
        match &self.mode {
            SinkMode::Linear { out, rgba_len } => (*rgba_len - out.len()) >> 2,
            SinkMode::Interlaced(s) => s.remaining,
        }
    }

    #[inline]
    pub(crate) fn push_slice(&mut self, indices: &[u8]) -> Result<(), CodecError> {
        match &mut self.mode {
            SinkMode::Linear { out, rgba_len } => push_linear(out, *rgba_len, self.lut, indices),
            SinkMode::Interlaced(s) => s.push_slice(self.lut, indices),
        }
    }
}

/// Expands palette `indices` into `out` in `RGBA_BATCH_PIXELS`-pixel stack chunks so each chunk
/// performs a single `Vec::extend_from_slice` instead of one 4-byte append per pixel.
#[inline]
fn push_linear(
    out: &mut Vec<u8>,
    rgba_len: usize,
    lut: &[[u8; 4]; 256],
    indices: &[u8],
) -> Result<(), CodecError> {
    if indices.len() > (rgba_len - out.len()) >> 2 {
        return Err(CodecError::TrailingData);
    }
    let mut rgba = [0u8; RGBA_BATCH_BYTES];
    let mut chunks = indices.chunks_exact(RGBA_BATCH_PIXELS);
    for chunk in chunks.by_ref() {
        for (dst, &idx) in rgba.chunks_exact_mut(4).zip(chunk) {
            dst.copy_from_slice(&lut[usize::from(idx)]);
        }
        out.extend_from_slice(&rgba);
    }
    let rem = chunks.remainder();
    if !rem.is_empty() {
        let byte_len = rem.len() * 4;
        for (dst, &idx) in rgba[..byte_len].chunks_exact_mut(4).zip(rem) {
            dst.copy_from_slice(&lut[usize::from(idx)]);
        }
        out.extend_from_slice(&rgba[..byte_len]);
    }
    Ok(())
}

impl InterlacedSink<'_> {
    #[inline]
    fn push_slice(&mut self, lut: &[[u8; 4]; 256], rem: &[u8]) -> Result<(), CodecError> {
        let count = rem.len().min(self.remaining);
        let overflow = count < rem.len();
        self.remaining -= count;
        let mut slice = &rem[..count];
        while !slice.is_empty() {
            let take = (self.width - self.x).min(slice.len());
            let start = (self.y * self.width + self.x) * 4;
            let dst = &mut self.out[start..start + take * 4];
            for (px, &idx) in dst.chunks_exact_mut(4).zip(&slice[..take]) {
                px.copy_from_slice(&lut[usize::from(idx)]);
            }
            self.x += take;
            slice = &slice[take..];
            if self.x == self.width {
                self.x = 0;
                self.advance_row();
            }
        }
        if overflow {
            return Err(CodecError::TrailingData);
        }
        Ok(())
    }

    fn advance_row(&mut self) {
        self.y += INTERLACE_STEP[self.pass];
        while self.y >= self.height {
            self.pass += 1;
            if self.pass >= 4 {
                return;
            }
            self.y = INTERLACE_START[self.pass];
        }
    }
}

struct BitReader<'a> {
    bytes: &'a [u8],
    pos: usize,
    block_end: usize,
    terminated: bool,
    bit_buf: u64,
    bit_count: u8,
}

impl<'a> BitReader<'a> {
    fn new(bytes: &'a [u8], pos: usize) -> Self {
        Self { bytes, pos, block_end: pos, terminated: false, bit_buf: 0, bit_count: 0 }
    }

    fn next_byte(&mut self) -> Result<Option<u8>, CodecError> {
        if self.pos == self.block_end {
            if self.terminated {
                return Ok(None);
            }
            let len = usize::from(*self.bytes.get(self.pos).ok_or(CodecError::UnexpectedEof)?);
            self.pos += 1;
            if len == 0 {
                self.terminated = true;
                self.block_end = self.pos;
                return Ok(None);
            }
            let end = self.pos.checked_add(len).ok_or(CodecError::UnexpectedEof)?;
            if end > self.bytes.len() {
                return Err(CodecError::UnexpectedEof);
            }
            self.block_end = end;
        }
        let b = self.bytes[self.pos];
        self.pos += 1;
        Ok(Some(b))
    }

    /// Refills `bit_buf` with 6..=8 whole bytes from the active sub-block via one little-endian
    /// `u64` load whenever at least 8 bytes remain, masking off unconsumed top bytes so every bit
    /// at index `>= self.bit_count` stays strictly zero.
    #[inline]
    fn refill(&mut self, n: u8) -> Result<bool, CodecError> {
        debug_assert!(self.bit_count < n && n <= MAX_CODE_BITS);
        if let Some(chunk) = self.bytes[self.pos..self.block_end].first_chunk::<8>() {
            let word = u64::from_le_bytes(*chunk);
            let taken_bits = (64u8 - self.bit_count) & !7u8;
            let mask = u64::MAX >> (64u8 - taken_bits);
            self.bit_buf |= (word & mask) << self.bit_count;
            self.pos += usize::from(taken_bits >> 3);
            self.bit_count += taken_bits;
            return Ok(true);
        }
        self.refill_slow(n)
    }

    #[cold]
    #[inline(never)]
    fn refill_slow(&mut self, n: u8) -> Result<bool, CodecError> {
        while self.bit_count < n {
            let Some(b) = self.next_byte()? else {
                return Ok(false);
            };
            self.bit_buf |= u64::from(b) << self.bit_count;
            self.bit_count += 8;
        }
        Ok(true)
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn read_bits(&mut self, n: u8) -> Result<Option<u16>, CodecError> {
        debug_assert!(n <= MAX_CODE_BITS);
        if self.bit_count < n && !self.refill(n)? {
            return Ok(None);
        }
        let code = (self.bit_buf & ((1u64 << n) - 1)) as u16;
        self.bit_buf >>= n;
        self.bit_count -= n;
        Ok(Some(code))
    }

    fn drain(mut self) -> Result<usize, CodecError> {
        self.pos = self.block_end;
        while !self.terminated {
            let len = usize::from(*self.bytes.get(self.pos).ok_or(CodecError::UnexpectedEof)?);
            self.pos += 1;
            if len == 0 {
                self.terminated = true;
                break;
            }
            let end = self.pos.checked_add(len).ok_or(CodecError::UnexpectedEof)?;
            if end > self.bytes.len() {
                return Err(CodecError::UnexpectedEof);
            }
            self.pos = end;
        }
        Ok(self.pos)
    }
}

#[cfg(test)]
#[path = "lzw_fast_tests.rs"]
mod lzw_fast_tests;
