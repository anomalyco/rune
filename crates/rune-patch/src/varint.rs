//! Base-128 unsigned LEB128 and ZigZag-encoded signed varints matching `integer-encoding` 2.x
//! as used by `bidiff` / `bipatch` 1.0.0.

use crate::error::PatchError;

/// Maximum encoded byte length of a 64-bit base-128 varint (`ceil(64 / 7) = 10`).
pub(crate) const MAX_VARINT_LEN: usize = 10;

const CONTINUATION: u8 = 0x80;
const PAYLOAD_MASK: u8 = 0x7F;

/// Maps a signed 64-bit integer to an unsigned integer using Protocol Buffers ZigZag encoding.
#[inline]
pub(crate) const fn zigzag_encode(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

/// Reverses [`zigzag_encode`] without signed overflow across the full `i64` range.
#[inline]
pub(crate) const fn zigzag_decode(value: u64) -> i64 {
    ((value >> 1) ^ 0u64.wrapping_sub(value & 1)) as i64
}

/// Encodes `value` into `dst`, returning the number of bytes written (`1..=10`).
#[inline]
pub(crate) fn encode_u64(mut value: u64, dst: &mut [u8; MAX_VARINT_LEN]) -> usize {
    let mut i = 0usize;
    while value >= 0x80 {
        dst[i] = (value as u8) | CONTINUATION;
        value >>= 7;
        i += 1;
    }
    dst[i] = value as u8;
    i + 1
}

/// ZigZag-encodes `value` into `dst`, returning the number of bytes written (`1..=10`).
#[inline]
pub(crate) fn encode_i64(value: i64, dst: &mut [u8; MAX_VARINT_LEN]) -> usize {
    encode_u64(zigzag_encode(value), dst)
}

/// Incremental byte-at-a-time decoder for unsigned 64-bit base-128 varints.
#[derive(Clone, Copy, Debug)]
pub(crate) struct VarintDecoder {
    value: u64,
    shift: u32,
}

impl VarintDecoder {
    /// Creates a fresh decoder at bit offset 0.
    #[inline]
    pub(crate) const fn new() -> Self {
        Self { value: 0, shift: 0 }
    }

    /// Feeds one byte, returning `Ok(Some(v))` on the terminating byte, `Ok(None)` when more
    /// bytes are required, or `Err(PatchError::VarintOverflow)` on 11+ bytes or bits `>= 64`.
    #[inline]
    pub(crate) fn push(&mut self, byte: u8) -> Result<Option<u64>, PatchError> {
        if self.shift == 63 {
            if byte > 1 {
                return Err(PatchError::VarintOverflow);
            }
            return Ok(Some(self.value | (u64::from(byte) << 63)));
        }
        self.value |= u64::from(byte & PAYLOAD_MASK) << self.shift;
        self.shift += 7;
        if byte & CONTINUATION == 0 {
            Ok(Some(self.value))
        } else {
            Ok(None)
        }
    }
}

/// Decodes one unsigned 64-bit base-128 varint from the front of `src`.
///
/// Returns `(value, bytes_consumed)`.
#[inline]
pub(crate) fn decode_u64(src: &[u8]) -> Result<(u64, usize), PatchError> {
    let mut decoder = VarintDecoder::new();
    for (i, &byte) in src.iter().enumerate() {
        if let Some(value) = decoder.push(byte)? {
            return Ok((value, i + 1));
        }
    }
    Err(PatchError::UnexpectedEof)
}
