//! Safe, variable-width GIF LZW decoder (2..=12 bits, LSB-first, deferred clear code).

use crate::CodecError;

const MAX_CODES: usize = 4096;
const MAX_CODE_BITS: u8 = 12;
const NO_PREFIX: u16 = u16::MAX;

/// Reusable fixed-capacity LZW dictionary and reversal stack (~24 KiB, boxed by [`super::GifDecoder`]).
#[derive(Debug)]
pub(crate) struct LzwState {
    prefix: [u16; MAX_CODES],
    suffix: [u8; MAX_CODES],
    length: [u16; MAX_CODES],
    stack: [u8; MAX_CODES],
}

impl LzwState {
    pub(crate) fn new() -> Self {
        Self {
            prefix: [NO_PREFIX; MAX_CODES],
            suffix: [0u8; MAX_CODES],
            length: [0u16; MAX_CODES],
            stack: [0u8; MAX_CODES],
        }
    }

    fn init_roots(&mut self, clear_code: usize) {
        for i in 0..clear_code {
            self.prefix[i] = NO_PREFIX;
            self.suffix[i] = i as u8;
            self.length[i] = 1;
        }
    }

    /// Walks the dictionary chain for `code` (`< next_code`) into `self.stack` (reversed) and
    /// returns `(start_index, first_byte)`.
    fn expand(&mut self, code: u16) -> Result<(usize, u8), CodecError> {
        let mut cur = code;
        let mut sp = MAX_CODES;
        let expected_len = usize::from(self.length[usize::from(code)]);
        if expected_len == 0 || expected_len > MAX_CODES {
            return Err(CodecError::InvalidLzwCode);
        }
        let mut steps = 0usize;
        loop {
            if sp == 0 || steps >= MAX_CODES {
                return Err(CodecError::InvalidLzwCode);
            }
            sp -= 1;
            steps += 1;
            let idx = usize::from(cur);
            let sym = self.suffix[idx];
            self.stack[sp] = sym;
            let parent = self.prefix[idx];
            if parent == NO_PREFIX {
                return Ok((sp, sym));
            }
            // Every inserted entry has strictly smaller prefix; reject any invariant violation.
            if parent >= cur {
                return Err(CodecError::InvalidLzwCode);
            }
            cur = parent;
        }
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
        let clear_code = 1u16 << min_code_size;
        let eoi_code = clear_code + 1;
        let init_code_size = min_code_size + 1;
        self.init_roots(usize::from(clear_code));

        let mut code_size = init_code_size;
        let mut next_code = eoi_code + 1;
        let mut prev_code: Option<u16> = None;
        let mut reader = BitReader::new(bytes, start_pos);

        loop {
            let Some(code) = reader.read_bits(code_size)? else {
                // Real-world compatibility: accept an omitted trailing EOI code only when the
                // frame buffer already holds the exact `width * height` pixels; otherwise error.
                if sink.is_full() {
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
                let (sp, first) = self.expand(code)?;
                sink.push_slice(&self.stack[sp..])?;
                if let Some(prev) = prev_code {
                    if usize::from(next_code) < MAX_CODES {
                        let slot = usize::from(next_code);
                        let new_len = self.length[usize::from(prev)]
                            .checked_add(1)
                            .filter(|&l| usize::from(l) <= MAX_CODES)
                            .ok_or(CodecError::InvalidLzwCode)?;
                        self.prefix[slot] = prev;
                        self.suffix[slot] = first;
                        self.length[slot] = new_len;
                        next_code += 1;
                        if next_code == (1u16 << code_size) && code_size < MAX_CODE_BITS {
                            code_size += 1;
                        }
                    }
                    // When `next_code == 4096`, stay at 12 bits until a deferred clear code arrives.
                }
                prev_code = Some(code);
            } else if code == next_code && usize::from(next_code) < MAX_CODES {
                let Some(prev) = prev_code else {
                    return Err(CodecError::InvalidLzwCode);
                };
                let (sp, first) = self.expand(prev)?;
                sink.push_slice(&self.stack[sp..])?;
                sink.push(first)?;
                let slot = usize::from(next_code);
                let new_len = self.length[usize::from(prev)]
                    .checked_add(1)
                    .filter(|&l| usize::from(l) <= MAX_CODES)
                    .ok_or(CodecError::InvalidLzwCode)?;
                self.prefix[slot] = prev;
                self.suffix[slot] = first;
                self.length[slot] = new_len;
                next_code += 1;
                if next_code == (1u16 << code_size) && code_size < MAX_CODE_BITS {
                    code_size += 1;
                }
                prev_code = Some(code);
            } else {
                return Err(CodecError::InvalidLzwCode);
            }
        }

        if !sink.is_full() {
            return Err(CodecError::UnexpectedEof);
        }
        reader.drain()
    }
}

/// Fused index-to-RGBA8 + optional 4-pass GIF de-interlacing pixel sink.
pub(crate) struct FramePixelSink<'a> {
    out: &'a mut [u8],
    lut: &'a [[u8; 4]; 256],
    width: usize,
    height: usize,
    interlaced: bool,
    x: usize,
    y: usize,
    pass: usize,
    done: bool,
}

const INTERLACE_START: [usize; 4] = [0, 4, 2, 1];
const INTERLACE_STEP: [usize; 4] = [8, 8, 4, 2];

impl<'a> FramePixelSink<'a> {
    pub(crate) fn new(
        out: &'a mut [u8],
        lut: &'a [[u8; 4]; 256],
        width: usize,
        height: usize,
        interlaced: bool,
    ) -> Self {
        Self { out, lut, width, height, interlaced, x: 0, y: 0, pass: 0, done: false }
    }

    #[inline]
    pub(crate) fn is_full(&self) -> bool {
        self.done
    }

    #[inline]
    pub(crate) fn push(&mut self, idx: u8) -> Result<(), CodecError> {
        if self.done {
            return Err(CodecError::TrailingData);
        }
        let d = (self.y * self.width + self.x) * 4;
        self.out[d..d + 4].copy_from_slice(&self.lut[usize::from(idx)]);
        self.x += 1;
        if self.x == self.width {
            self.x = 0;
            self.advance_row();
        }
        Ok(())
    }

    #[inline]
    pub(crate) fn push_slice(&mut self, indices: &[u8]) -> Result<(), CodecError> {
        let mut rem = indices;
        while !rem.is_empty() {
            if self.done {
                return Err(CodecError::TrailingData);
            }
            let take = (self.width - self.x).min(rem.len());
            let mut d = (self.y * self.width + self.x) * 4;
            for &idx in &rem[..take] {
                self.out[d..d + 4].copy_from_slice(&self.lut[usize::from(idx)]);
                d += 4;
            }
            self.x += take;
            rem = &rem[take..];
            if self.x == self.width {
                self.x = 0;
                self.advance_row();
            }
        }
        Ok(())
    }

    fn advance_row(&mut self) {
        if !self.interlaced {
            self.y += 1;
            if self.y >= self.height {
                self.done = true;
            }
            return;
        }
        self.y += INTERLACE_STEP[self.pass];
        while self.y >= self.height {
            self.pass += 1;
            if self.pass >= 4 {
                self.done = true;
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
    bit_buf: u32,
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

    fn read_bits(&mut self, n: u8) -> Result<Option<u16>, CodecError> {
        while self.bit_count < n {
            let Some(b) = self.next_byte()? else {
                return Ok(None);
            };
            self.bit_buf |= u32::from(b) << self.bit_count;
            self.bit_count += 8;
        }
        let code = (self.bit_buf & ((1u32 << n) - 1)) as u16;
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