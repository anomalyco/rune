//! LSB-first bitstream reader and Vorbis I scalar math helpers.

use alloc::vec::Vec;

use super::VorbisError;

/// LSB-first bitstream reader over an immutable byte slice (Vorbis I §2).
///
/// Tracks byte and intra-byte bit offsets separately so `data.len() * 8` can never overflow
/// `usize` on 32-bit targets.
#[derive(Clone, Copy, Debug)]
pub struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_offset: u8,
}

impl<'a> BitReader<'a> {
    /// Creates a reader positioned at `byte_pos` (bit 0) inside `data`.
    #[inline]
    pub const fn new(data: &'a [u8], byte_pos: usize) -> Self {
        Self {
            data,
            byte_pos,
            bit_offset: 0,
        }
    }

    /// Reads a single bit, returning `None` at end-of-packet.
    #[inline]
    pub fn read_bit_or_eof(&mut self) -> Option<bool> {
        let byte = *self.data.get(self.byte_pos)?;
        let bit = ((byte >> self.bit_offset) & 1) != 0;
        self.bit_offset += 1;
        if self.bit_offset == 8 {
            self.bit_offset = 0;
            self.byte_pos += 1;
        }
        Some(bit)
    }

    /// Reads a single bit, returning `UnexpectedEof` when the slice is exhausted.
    #[inline]
    pub fn read_bit(&mut self) -> Result<bool, VorbisError> {
        self.read_bit_or_eof().ok_or(VorbisError::UnexpectedEof)
    }

    /// Reads `count` bits (`0..=32`) packed least-significant-bit first.
    #[inline]
    pub fn read_bits(&mut self, count: u32) -> Result<u32, VorbisError> {
        if count == 0 {
            return Ok(0);
        }
        if count > 32 {
            return Err(VorbisError::InvalidPacket);
        }
        let mut acc = 0u32;
        let mut shift = 0u32;
        let mut remaining = count;
        while remaining > 0 {
            let byte = *self
                .data
                .get(self.byte_pos)
                .ok_or(VorbisError::UnexpectedEof)?;
            let avail = u32::from(8 - self.bit_offset);
            let take = remaining.min(avail);
            let mask = (1u32 << take) - 1;
            let chunk = u32::from(byte >> self.bit_offset) & mask;
            acc |= chunk << shift;
            self.bit_offset += take as u8;
            if self.bit_offset == 8 {
                self.bit_offset = 0;
                self.byte_pos += 1;
            }
            shift += take;
            remaining -= take;
        }
        Ok(acc)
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
