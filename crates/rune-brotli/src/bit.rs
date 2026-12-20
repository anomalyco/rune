//! LSB-first 64-bit bitstream reader with strict zero-padding checks.

use crate::error::BrotliError;

/// LSB-first reader over an in-memory byte slice.
///
/// Invariant: valid bits occupy indices `0..len` of `buf`; all bits at indices `>= len` are
/// strictly zero so prefix-table lookups never observe stale bits near EOF.
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    len: u32,
}

impl<'a> BitReader<'a> {
    #[inline]
    pub(crate) fn new(data: &'a [u8]) -> Self {
        Self {
            data,
            pos: 0,
            buf: 0,
            len: 0,
        }
    }

    #[inline]
    pub(crate) fn available(&self) -> u32 {
        self.len
    }

    #[inline]
    pub(crate) fn peek_raw(&self) -> u64 {
        self.buf
    }

    #[inline]
    pub(crate) fn drop_bits(&mut self, n: u32) {
        debug_assert!(n <= self.len && n < 64);
        self.buf >>= n;
        self.len -= n;
    }

    /// Refills `buf` to at least 57 valid bits whenever enough input bytes remain.
    ///
    /// Uses a single little-endian `u64` load via `first_chunk::<8>()` on the hot path and masks
    /// off unconsumed top bits branchlessly so every bit at index `>= self.len` stays zero.
    #[inline]
    pub(crate) fn refill(&mut self) {
        if self.len > 56 {
            return;
        }
        if let Some(chunk) = self.data[self.pos..].first_chunk::<8>() {
            let taken_bits = (64 - self.len) & !7u32;
            self.buf |= u64::from_le_bytes(*chunk) << self.len;
            self.pos += (taken_bits >> 3) as usize;
            self.len += taken_bits;
            self.buf &= u64::MAX >> (64 - self.len);
            return;
        }
        self.refill_slow();
    }

    #[cold]
    #[inline(never)]
    fn refill_slow(&mut self) {
        while self.len <= 56 && self.pos < self.data.len() {
            self.buf |= u64::from(self.data[self.pos]) << self.len;
            self.pos += 1;
            self.len += 8;
        }
    }

    /// Reads `n` (`0..=24`) bits LSB-first.
    #[inline]
    pub(crate) fn read_bits(&mut self, n: u32) -> Result<u32, BrotliError> {
        debug_assert!(n <= 24);
        if n == 0 {
            return Ok(0);
        }
        if self.len < n {
            self.refill();
            if self.len < n {
                return Err(BrotliError::UnexpectedEof);
            }
        }
        let val = (self.buf & ((1u64 << n) - 1)) as u32;
        self.buf >>= n;
        self.len -= n;
        Ok(val)
    }

    /// Decodes an RFC 7932 section 9.2 `VarLenUint8` in `0..=255`.
    pub(crate) fn decode_var_len_uint8(&mut self) -> Result<usize, BrotliError> {
        if self.read_bits(1)? == 0 {
            return Ok(0);
        }
        let nbits = self.read_bits(3)?;
        if nbits == 0 {
            return Ok(1);
        }
        let extra = self.read_bits(nbits)?;
        Ok(((1u32 << nbits) + extra) as usize)
    }

    /// Advances to the next byte boundary and rejects any non-zero padding bits.
    #[inline]
    pub(crate) fn align_byte(&mut self) -> Result<(), BrotliError> {
        let pad = self.len & 7;
        if pad != 0 {
            if (self.buf & ((1u64 << pad) - 1)) != 0 {
                return Err(BrotliError::InvalidPadding);
            }
            self.buf >>= pad;
            self.len -= pad;
        }
        Ok(())
    }

    /// Current byte offset in the input slice. Caller must be byte-aligned.
    #[inline]
    pub(crate) fn byte_pos(&self) -> usize {
        debug_assert_eq!(self.len & 7, 0);
        self.pos - (self.len >> 3) as usize
    }

    /// Total number of bits consumed so far.
    #[inline]
    pub(crate) fn bit_pos(&self) -> u64 {
        (self.pos as u64) * 8 - u64::from(self.len)
    }

    /// Remaining unread bytes in the input slice. Caller must be byte-aligned.
    #[inline]
    pub(crate) fn remaining_bytes(&self) -> usize {
        debug_assert_eq!(self.len & 7, 0);
        (self.data.len() - self.pos) + (self.len >> 3) as usize
    }

    /// Consumes and returns `n` contiguous bytes from the current byte-aligned position.
    pub(crate) fn read_aligned_slice(&mut self, n: usize) -> Result<&'a [u8], BrotliError> {
        if self.remaining_bytes() < n {
            return Err(BrotliError::UnexpectedEof);
        }
        let start = self.byte_pos();
        self.pos = start + n;
        self.buf = 0;
        self.len = 0;
        Ok(&self.data[start..start + n])
    }
}
