//! LSB-first bitstream reader and Vorbis I scalar math helpers.

use alloc::vec::Vec;

use super::VorbisError;

/// LSB-first bitstream reader over an immutable byte slice backed by a 64-bit reservoir
/// (Vorbis I §2).
///
/// Tracks the unread byte cursor separately from the cached bit count so `data.len() * 8` can
/// never overflow `usize` on 32-bit targets.
#[derive(Clone, Copy, Debug)]
pub struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    buf: u64,
    bits: u32,
}

impl<'a> BitReader<'a> {
    /// Creates a reader positioned at `byte_pos` (bit 0) inside `data`.
    #[inline]
    pub const fn new(data: &'a [u8], byte_pos: usize) -> Self {
        Self {
            data,
            byte_pos,
            buf: 0,
            bits: 0,
        }
    }

    #[inline]
    fn refill(&mut self) {
        if self.bits >= 56 {
            return;
        }
        let avail_bytes = self.data.len().saturating_sub(self.byte_pos);
        if avail_bytes >= 8 {
            let src = &self.data[self.byte_pos..self.byte_pos + 8];
            let chunk = u64::from_le_bytes([
                src[0], src[1], src[2], src[3], src[4], src[5], src[6], src[7],
            ]);
            let take_bytes = ((64 - self.bits) >> 3) as usize;
            let new_bits = self.bits + ((take_bytes as u32) << 3);
            self.buf = (self.buf | (chunk << self.bits)) & (u64::MAX >> (64 - new_bits));
            self.byte_pos += take_bytes;
            self.bits = new_bits;
            return;
        }
        while self.bits <= 56 && self.byte_pos < self.data.len() {
            self.buf |= u64::from(self.data[self.byte_pos]) << self.bits;
            self.byte_pos += 1;
            self.bits += 8;
        }
    }

    /// Reads a single bit, returning `None` at end-of-packet.
    #[inline]
    pub fn read_bit_or_eof(&mut self) -> Option<bool> {
        if self.bits == 0 {
            self.refill();
            if self.bits == 0 {
                return None;
            }
        }
        let bit = (self.buf & 1) != 0;
        self.buf >>= 1;
        self.bits -= 1;
        Some(bit)
    }

    /// Reads a single bit, returning `UnexpectedEof` when the slice is exhausted.
    #[inline]
    pub fn read_bit(&mut self) -> Result<bool, VorbisError> {
        self.read_bit_or_eof().ok_or(VorbisError::UnexpectedEof)
    }

    /// Reads `count` bits (`0..=32`) packed least-significant-bit first, consuming any remaining
    /// trailing bits on `UnexpectedEof`.
    #[inline]
    pub fn read_bits(&mut self, count: u32) -> Result<u32, VorbisError> {
        if count == 0 {
            return Ok(0);
        }
        if count > 32 {
            return Err(VorbisError::InvalidPacket);
        }
        if self.bits < count {
            self.refill();
            if self.bits < count {
                self.buf = 0;
                self.bits = 0;
                self.byte_pos = self.byte_pos.max(self.data.len());
                return Err(VorbisError::UnexpectedEof);
            }
        }
        let mask = u64::MAX >> (64 - count);
        let val = (self.buf & mask) as u32;
        self.buf >>= count;
        self.bits -= count;
        Ok(val)
    }

    /// Returns the next 8 bits (LSB-first) without consuming them, or `None` when fewer than
    /// 8 bits remain in the slice.
    #[cfg(test)]
    #[inline]
    pub(super) fn peek_u8(&mut self) -> Option<u8> {
        if self.bits < 8 {
            self.refill();
            if self.bits < 8 {
                return None;
            }
        }
        Some((self.buf & 0xFF) as u8)
    }

    /// Returns the next 10 bits (LSB-first) without consuming them, or `None` when fewer than
    /// 10 bits remain in the slice.
    #[inline]
    pub(super) fn peek_u10(&mut self) -> Option<u16> {
        if self.bits < 10 {
            self.refill();
            if self.bits < 10 {
                return None;
            }
        }
        Some((self.buf & 0x03FF) as u16)
    }

    /// Walks a Huffman trie starting at `*cursor` using only bits currently cached in `self.buf`.
    ///
    /// Returns `Ok(Some(sym))` on a leaf, `Err(InvalidPacket)` on an unassigned slot (`0`), or
    /// `Ok(None)` when the cached bits run out (leaving `*cursor` at the last internal node).
    #[inline]
    pub(super) fn walk_buffered(
        &mut self,
        nodes: &[[i32; 2]],
        cursor: &mut usize,
    ) -> Result<Option<u32>, VorbisError> {
        let mut buf = self.buf;
        let mut bits = self.bits;
        let mut cur = *cursor;
        while bits > 0 {
            let bit = (buf & 1) as usize;
            buf >>= 1;
            bits -= 1;
            let next = nodes[cur][bit];
            if next < 0 {
                self.buf = buf;
                self.bits = bits;
                return Ok(Some(!next as u32));
            }
            if next == 0 {
                self.buf = buf;
                self.bits = bits;
                return Err(VorbisError::InvalidPacket);
            }
            cur = next as usize;
        }
        self.buf = 0;
        self.bits = 0;
        *cursor = cur;
        Ok(None)
    }

    /// Consumes `count` already-buffered bits (`count <= 32`, `count <= self.bits`).
    #[inline]
    pub(super) fn consume_buffered(&mut self, count: u32) {
        debug_assert!(count <= 32 && count <= self.bits);
        self.buf >>= count;
        self.bits -= count;
    }
}

/// Returns the position of the highest set bit of `x`, or `0` when `x <= 0` (Vorbis I §9.2.1).
#[inline]
pub const fn ilog(x: i32) -> u32 {
    if x <= 0 {
        0
    } else {
        32 - (x as u32).leading_zeros()
    }
}

/// Unpacks a 32-bit Vorbis custom floating-point value into IEEE 754 `f32` (Vorbis I §9.2.2).
///
/// The exponent range `0..=1023` minus the Vorbis bias `788` yields `-788..=235`, which lies
/// strictly inside the normal IEEE 754 `f64` exponent range `-1022..=1023`, so the power-of-two
/// scaling factor is constructed without rounding or `std` helpers.
#[inline]
pub const fn float32_unpack(val: u32) -> f32 {
    let raw_mantissa = (val & 0x001f_ffff) as i32;
    if raw_mantissa == 0 {
        return 0.0;
    }
    let mantissa = if (val & 0x8000_0000) != 0 {
        -raw_mantissa
    } else {
        raw_mantissa
    };
    let exponent = ((val & 0x7fe0_0000) >> 21) as i32;
    let biased_f64 = (exponent - 788 + 1023) as u64;
    let scale = f64::from_bits(biased_f64 << 52);
    ((mantissa as f64) * scale) as f32
}

/// Returns the largest integer `r` such that `r^dimensions <= entries` (Vorbis I §9.2.3).
///
/// Uses checked integer arithmetic rather than floating-point `pow` so rounding never skews
/// `r` off by one.
pub fn lookup1_values(entries: u32, dimensions: u32) -> u32 {
    if entries == 0 || dimensions == 0 {
        return 0;
    }
    if dimensions == 1 {
        return entries;
    }
    let target = u64::from(entries);
    let mut lo = 0u64;
    let mut hi = target;
    while lo < hi {
        let mid = lo + (hi - lo).div_ceil(2);
        if checked_pow_le(mid, dimensions, target) {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    lo as u32
}

/// Returns `true` if `base^exp <= limit` using checked integer arithmetic.
#[inline]
pub fn checked_pow_le(base: u64, exp: u32, limit: u64) -> bool {
    if exp == 0 {
        return 1 <= limit;
    }
    if base <= 1 {
        return base <= limit;
    }
    let mut acc = 1u64;
    for _ in 0..exp {
        match acc.checked_mul(base) {
            Some(next) if next <= limit => acc = next,
            _ => return false,
        }
    }
    true
}

/// Fallibly reserves exact capacity for `additional` extra elements in `buf`.
#[inline]
pub fn reserve_exact<T>(buf: &mut Vec<T>, additional: usize) -> Result<(), VorbisError> {
    if additional == 0 {
        return Ok(());
    }
    buf.try_reserve_exact(additional)
        .map_err(|_| VorbisError::OutOfMemory)
}

/// Fallibly allocates a vector of `len` copies of `zero`.
#[inline]
pub fn alloc_zeroed<T: Copy>(len: usize, zero: T) -> Result<Vec<T>, VorbisError> {
    let mut buf = Vec::new();
    reserve_exact(&mut buf, len)?;
    buf.resize(len, zero);
    Ok(buf)
}

/// Reads a little-endian `u32` at `*pos` as `usize` and advances `*pos` by 4.
#[inline]
pub fn read_u32_le(data: &[u8], pos: &mut usize) -> Result<usize, VorbisError> {
    let end = pos.checked_add(4).ok_or(VorbisError::UnexpectedEof)?;
    let b = data.get(*pos..end).ok_or(VorbisError::UnexpectedEof)?;
    *pos = end;
    usize::try_from(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
        .map_err(|_| VorbisError::UnexpectedEof)
}

/// Advances `pos` by `delta`, failing with `UnexpectedEof` on overflow or past `total`.
#[inline]
pub fn advance_checked(pos: usize, delta: usize, total: usize) -> Result<usize, VorbisError> {
    pos.checked_add(delta)
        .filter(|&next| next <= total)
        .ok_or(VorbisError::UnexpectedEof)
}

#[cfg(test)]
mod tests {
    use super::{BitReader, VorbisError};

    fn read_ref(data: &[u8], bit_pos: &mut usize, count: u32) -> u32 {
        let mut acc = 0u32;
        for shift in 0..count {
            let bit = u32::from((data[*bit_pos >> 3] >> (*bit_pos & 7)) & 1);
            acc |= bit << shift;
            *bit_pos += 1;
        }
        acc
    }

    #[test]
    fn bit_reader_reservoir_matches_reference_across_widths_and_tail() {
        let mut data = [0u8; 80];
        for (i, b) in data.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(59).wrapping_add(0xA3);
        }
        let mut br = BitReader::new(&data, 3);
        let mut pos = 24usize;
        assert_eq!(br.read_bits(33), Err(VorbisError::InvalidPacket));
        for w in 0..=32u32 {
            assert_eq!(br.read_bits(w), Ok(read_ref(&data, &mut pos, w)));
        }
        let mut clone = br;
        assert_eq!(clone.read_bits(17), Ok(read_ref(&data, &mut pos, 17)));
        pos -= 17;
        assert_eq!(br.read_bits(17), Ok(read_ref(&data, &mut pos, 17)));

        while data.len() * 8 - pos >= 8 {
            let peek = br.peek_u8();
            let exp = read_ref(&data, &mut pos, 8) as u8;
            assert_eq!(peek, Some(exp));
            pos -= 5;
            br.consume_buffered(3);
        }
        assert_eq!(br.peek_u8(), None);
        while pos < data.len() * 8 {
            assert_eq!(br.read_bit_or_eof(), Some(read_ref(&data, &mut pos, 1) != 0));
        }
        assert_eq!(br.read_bit_or_eof(), None);
        assert_eq!(br.read_bits(1), Err(VorbisError::UnexpectedEof));

        let mut past = BitReader::new(&data, data.len() + 5);
        assert_eq!(past.read_bit_or_eof(), None);
        assert_eq!(past.peek_u8(), None);
    }

    #[test]
    fn read_bits_drains_tail_on_eof_while_peek_preserves_it() {
        let data = [0xFEu8, 0xFF, 0xFF];
        let mut br = BitReader::new(&data, 0);
        assert_eq!(br.read_bits(19), Ok(0x7_FFFE));
        assert_eq!(br.bits, 5);
        assert_eq!(br.read_bits(33), Err(VorbisError::InvalidPacket));
        assert_eq!(br.bits, 5);
        assert_eq!(br.peek_u8(), None);
        assert_eq!(br.bits, 5);
        let mut probe = br;
        assert_eq!(probe.read_bits(5), Ok(0b1_1111));
        assert_eq!(br.read_bits(8), Err(VorbisError::UnexpectedEof));
        assert_eq!((br.buf, br.bits, br.byte_pos), (0, 0, data.len()));
        assert_eq!(br.read_bit_or_eof(), None);
        assert_eq!(br.read_bits(1), Err(VorbisError::UnexpectedEof));
        assert_eq!(br.read_bits(0), Ok(0));

        let mut short = BitReader::new(&[0xAA, 0x55], 0);
        assert_eq!(short.read_bits(20), Err(VorbisError::UnexpectedEof));
        assert_eq!((short.buf, short.bits, short.byte_pos), (0, 0, 2));
        assert_eq!(short.read_bit_or_eof(), None);
    }
}
