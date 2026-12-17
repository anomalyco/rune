//! RFC 6386 Section 7.3 Boolean arithmetic decoder.

use crate::error::WebpError;

/// Maximum zero-padded refill bytes permitted past the end of a partition before reporting EOF.
///
/// VP8 arithmetic encoders flush up to 2 trailing zero bytes that may be omitted at the end of a
/// partition; allowing a 4-byte slack matches RFC 6386 while promptly rejecting truncated streams.
const MAX_OVERREAD_BYTES: u32 = 4;

/// Stateful Boolean arithmetic decoder operating on one VP8 partition slice.
#[derive(Clone, Copy, Debug)]
pub(crate) struct BoolDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    value: u32,
    range: u32,
    count: u32,
    overread: u32,
}

impl<'a> BoolDecoder<'a> {
    /// Initializes a Boolean decoder from a partition slice.
    pub(crate) fn new(data: &'a [u8]) -> Result<Self, WebpError> {
        if data.is_empty() {
            return Err(WebpError::UnexpectedEof);
        }
        let b0 = u32::from(data[0]);
        let (b1, pos, overread) = if data.len() >= 2 {
            (u32::from(data[1]), 2, 0)
        } else {
            (0, 1, 1)
        };
        Ok(Self { data, pos, value: (b0 << 8) | b1, range: 255, count: 0, overread })
    }

    /// Decodes a single Boolean symbol whose probability of being `false` (`0`) is `prob / 256`.
    #[inline]
    pub(crate) fn read_bit(&mut self, prob: u8) -> Result<bool, WebpError> {
        let split = 1 + (((self.range - 1) * u32::from(prob)) >> 8);
        let big_split = split << 8;
        let bit = if self.value >= big_split {
            self.range -= split;
            self.value -= big_split;
            true
        } else {
            self.range = split;
            false
        };

        // `self.range` is strictly in `1..=255`, so `leading_zeros` is in `0..=7`.
        let shift = (self.range as u8).leading_zeros();
        self.range <<= shift;
        let next_count = self.count + shift;
        if next_count >= 8 {
            let rem = next_count - 8;
            let byte = if self.pos < self.data.len() {
                let b = self.data[self.pos];
                self.pos += 1;
                u32::from(b)
            } else {
                self.overread += 1;
                if self.overread > MAX_OVERREAD_BYTES {
                    return Err(WebpError::UnexpectedEof);
                }
                0
            };
            self.value = (self.value << shift) | (byte << rem);
            self.count = rem;
        } else {
            self.value <<= shift;
            self.count = next_count;
        }
        Ok(bit)
    }

    /// Decodes an equiprobable (`prob = 128`) flag bit.
    #[inline]
    pub(crate) fn read_flag(&mut self) -> Result<bool, WebpError> {
        self.read_bit(128)
    }

    /// Decodes an unsigned `n`-bit MSB-first literal (`prob = 128` per bit).
    #[inline]
    pub(crate) fn read_literal(&mut self, n: u32) -> Result<u32, WebpError> {
        let mut val = 0u32;
        for _ in 0..n {
            val = (val << 1) | u32::from(self.read_flag()?);
        }
        Ok(val)
    }

    /// Decodes a signed magnitude-plus-sign literal: `n` magnitude bits followed by 1 sign bit.
    #[inline]
    pub(crate) fn read_signed(&mut self, n: u32) -> Result<i32, WebpError> {
        let mag = self.read_literal(n)? as i32;
        Ok(if self.read_flag()? { -mag } else { mag })
    }

    /// Walks a binary coding tree in RFC 6386 Section 8.1 layout, returning the negated leaf.
    #[inline]
    pub(crate) fn read_tree(&mut self, tree: &[i8], probs: &[u8]) -> Result<u8, WebpError> {
        let mut i = 0usize;
        loop {
            let bit = usize::from(self.read_bit(probs[i >> 1])?);
            let next = tree[i + bit];
            if next <= 0 {
                return Ok((-next) as u8);
            }
            i = next as usize;
        }
    }
}