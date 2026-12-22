//! LSB-first bit reader for VP8L lossless bitstreams (RFC 9649 Section 3).

use crate::error::WebpError;

/// Buffered LSB-first bit reader with zero-panic, zero-padded end-of-stream peeks.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    bits: u32,
}

impl<'a> BitReader<'a> {
    #[inline]
    pub(crate) const fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0, buf: 0, bits: 0 }
    }

    /// Ensures the 64-bit shift buffer holds at least 57 bits when enough input bytes remain.
    #[inline]
    pub(crate) fn fill(&mut self) {
        if self.bits >= 56 || self.pos >= self.data.len() {
            return;
        }
        let rem = self.data.len() - self.pos;
        if rem >= 8 {
            let word = u64::from_le_bytes([
                self.data[self.pos],
                self.data[self.pos + 1],
                self.data[self.pos + 2],
                self.data[self.pos + 3],
                self.data[self.pos + 4],
                self.data[self.pos + 5],
                self.data[self.pos + 6],
                self.data[self.pos + 7],
            ]);
            self.buf |= word << self.bits;
            let bytes = ((64 - self.bits) >> 3) as usize;
            self.pos += bytes;
            self.bits += (bytes as u32) << 3;
            if self.bits < 64 {
                self.buf &= (1u64 << self.bits) - 1;
            }
        } else {
            while self.bits <= 56 && self.pos < self.data.len() {
                self.buf |= u64::from(self.data[self.pos]) << self.bits;
                self.pos += 1;
                self.bits += 8;
            }
        }
    }

    /// Returns the buffered bits (high bits beyond `available_bits()` are zero-padded).
    #[inline]
    pub(crate) const fn peek(&self) -> u64 {
        self.buf
    }

    /// Returns the number of valid unread bits currently in the shift buffer.
    #[inline]
    pub(crate) const fn available(&self) -> u32 {
        self.bits
    }

    /// Returns the total number of unread bits remaining in the buffer and input slice.
    #[inline]
    pub(crate) const fn remaining_bits(&self) -> u64 {
        (self.data.len().saturating_sub(self.pos) as u64) * 8 + (self.bits as u64)
    }

    /// Returns the backing slice and raw `(pos, buf, bits)` cursor for batched decode loops.
    #[inline]
    pub(super) const fn as_raw_parts(&self) -> (&'a [u8], usize, u64, u32) {
        (self.data, self.pos, self.buf, self.bits)
    }

    /// Restores `(pos, buf, bits)` after a batched decode loop.
    ///
    /// Callers must ensure `pos <= data.len()`, `bits <= 64`, and all bits at or above `bits` in
    /// `buf` are zero.
    #[inline]
    pub(super) fn set_raw_parts(&mut self, pos: usize, buf: u64, bits: u32) {
        self.pos = pos;
        self.buf = buf;
        self.bits = bits;
    }

    /// Consumes `n` bits after the caller has verified `n <= self.available()`.
    #[inline]
    pub(crate) fn consume(&mut self, n: u32) {
        self.buf >>= n;
        self.bits -= n;
    }

    /// Reads `n` bits (`0..=24`) in LSB-first order.
    #[inline]
    pub(crate) fn read_bits(&mut self, n: u32) -> Result<u32, WebpError> {
        if n == 0 {
            return Ok(0);
        }
        if self.bits < n {
            self.fill();
            if self.bits < n {
                return Err(WebpError::UnexpectedEof);
            }
        }
        let val = (self.buf & ((1u64 << n) - 1)) as u32;
        self.buf >>= n;
        self.bits -= n;
        Ok(val)
    }

    /// Reads a single bit as a `bool`.
    #[inline]
    pub(crate) fn read_bit(&mut self) -> Result<bool, WebpError> {
        Ok(self.read_bits(1)? != 0)
    }
}
