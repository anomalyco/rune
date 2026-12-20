//! RFC 6386 Section 7.3 Boolean arithmetic decoder.

use crate::error::WebpError;

/// Maximum zero-padded refill bytes permitted past the end of a partition before reporting EOF.
///
/// VP8 arithmetic encoders flush up to 2 trailing zero bytes that may be omitted at the end of a
/// partition; allowing a 4-byte slack matches RFC 6386 while promptly rejecting truncated streams.
const MAX_OVERREAD_BYTES: u32 = 4;

/// Stateful Boolean arithmetic decoder operating on one VP8 partition slice.
///
/// `value` is MSB-aligned in a 64-bit register: bits `63..=56` hold the active arithmetic window
/// and bits `55..=0` hold prefetched lookahead bits, with all bits below the `count + 8` valid
/// MSB-aligned bits kept zero. `count` stores the number of valid buffered bits below bit 56
/// (`1..=56` between successful `read_bit` calls).
#[derive(Clone, Copy, Debug)]
pub(crate) struct BoolDecoder<'a> {
    data: &'a [u8],
    value: u64,
    range: u32,
    count: i32,
    overread: u32,
}

impl<'a> BoolDecoder<'a> {
    /// Initializes a Boolean decoder from a partition slice.
    pub(crate) fn new(data: &'a [u8]) -> Result<Self, WebpError> {
        if data.is_empty() {
            return Err(WebpError::UnexpectedEof);
        }
        if let Some(chunk) = data.first_chunk::<8>() {
            return Ok(Self {
                data: &data[8..],
                value: u64::from_be_bytes(*chunk),
                range: 255,
                count: 56,
                overread: 0,
            });
        }
        let mut dec = Self { data, value: 0, range: 255, count: -8, overread: 0 };
        dec.refill_slow()?;
        Ok(dec)
    }

    /// Refills 7 bytes (56 bits) via a single big-endian load when at least 8 bytes remain,
    /// falling back to [`Self::refill_slow`] near the end of the partition.
    ///
    /// Invoked only when `self.count` is in `-6..=0` (`valid_bits` in `2..=8`).
    #[inline]
    fn refill(&mut self) -> Result<(), WebpError> {
        if let Some(chunk) = self.data.first_chunk::<8>() {
            let valid_bits = (self.count + 8) as u32;
            let word = u64::from_be_bytes(*chunk) & !0xffu64;
            self.value |= word >> valid_bits;
            self.data = &self.data[7..];
            self.count += 56;
            Ok(())
        } else {
            self.refill_slow()
        }
    }

    /// Byte-by-byte refill near EOF, exposing at most one synthetic zero byte past the slice end
    /// when `self.count <= 0` so EOF triggers on the exact same shift boundary as a 1-byte reader.
    #[cold]
    #[inline(never)]
    fn refill_slow(&mut self) -> Result<(), WebpError> {
        while self.count <= 48 {
            let Some((&byte, rest)) = self.data.split_first() else {
                break;
            };
            self.data = rest;
            let shift = (48 - self.count) as u32;
            self.value |= u64::from(byte) << shift;
            self.count += 8;
        }
        while self.count <= 0 {
            self.overread = self.overread.saturating_add(1);
            if self.overread > MAX_OVERREAD_BYTES {
                return Err(WebpError::UnexpectedEof);
            }
            // Low bits below `count + 8` are already zero; advancing `count` exposes 8 zero bits.
            self.count += 8;
        }
        Ok(())
    }

    /// Decodes a single Boolean symbol whose probability of being `false` (`0`) is `prob / 256`.
    #[inline]
    pub(crate) fn read_bit(&mut self, prob: u8) -> Result<bool, WebpError> {
        let split = 1 + (((self.range - 1) * u32::from(prob)) >> 8);
        let big_split = u64::from(split) << 56;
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
        self.value <<= shift;
        self.count -= shift as i32;
        if self.count <= 0 {
            self.refill()?;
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
