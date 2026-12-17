//! MSB-first bitstream reader, RFC 9639 UTF-8 coded integers, and FLAC CRC-8/CRC-16 checksums.

use crate::error::AudioError;

const CRC8_TABLE: [u8; 256] = make_crc8_table();
const CRC16_TABLE: [u16; 256] = make_crc16_table();

const fn make_crc8_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = i as u8;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 0x80) != 0 {
                crc = (crc << 1) ^ 0x07;
            } else {
                crc <<= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

const fn make_crc16_table() -> [u16; 256] {
    let mut table = [0u16; 256];
    let mut i = 0usize;
    while i < 256 {
        let mut crc = (i as u16) << 8;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 0x8000) != 0 {
                crc = (crc << 1) ^ 0x8005;
            } else {
                crc <<= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
}

/// Computes the FLAC CRC-8 checksum (polynomial `0x07`, init `0x00`, unreflected).
#[inline]
pub(crate) fn crc8(data: &[u8]) -> u8 {
    let mut crc = 0u8;
    for &b in data {
        crc = CRC8_TABLE[usize::from(crc ^ b)];
    }
    crc
}

/// Computes the FLAC CRC-16 checksum (polynomial `0x8005`, init `0x0000`, unreflected).
#[inline]
pub(crate) fn crc16(data: &[u8]) -> u16 {
    let mut crc = 0u16;
    for &b in data {
        let idx = usize::from(((crc >> 8) as u8) ^ b);
        crc = (crc << 8) ^ CRC16_TABLE[idx];
    }
    crc
}

/// Returns the inclusive `(min, max)` signed integer range for a two's-complement `bits`-wide value
/// (`1 <= bits <= 63`).
#[inline]
pub(crate) const fn sample_bounds(bits: u32) -> (i64, i64) {
    let half = 1i64 << (bits - 1);
    (-half, half - 1)
}

/// MSB-first bit reader over an immutable byte slice.
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    byte_pos: usize,
    bit_pos: u8,
}

impl<'a> BitReader<'a> {
    #[inline]
    pub(crate) const fn new(data: &'a [u8], byte_pos: usize) -> Self {
        Self {
            data,
            byte_pos,
            bit_pos: 0,
        }
    }

    #[inline]
    pub(crate) const fn byte_pos(&self) -> usize {
        self.byte_pos
    }

    #[inline]
    pub(crate) const fn is_at_end(&self) -> bool {
        self.bit_pos == 0 && self.byte_pos >= self.data.len()
    }

    #[inline]
    pub(crate) const fn remaining_bits(&self) -> u64 {
        let rem_bytes = self.data.len().saturating_sub(self.byte_pos) as u64;
        rem_bytes.saturating_mul(8).saturating_sub(self.bit_pos as u64)
    }

    #[inline]
    pub(crate) fn read_byte(&mut self) -> Result<u8, AudioError> {
        if self.bit_pos == 0 {
            let &b = self.data.get(self.byte_pos).ok_or(AudioError::UnexpectedEof)?;
            self.byte_pos += 1;
            return Ok(b);
        }
        Ok(self.read_bits(8)? as u8)
    }

    #[inline]
    pub(crate) fn read_u16_be(&mut self) -> Result<u16, AudioError> {
        let hi = self.read_byte()?;
        let lo = self.read_byte()?;
        Ok(u16::from_be_bytes([hi, lo]))
    }

    /// Reads `bits` (`0..=64`) unsigned bits in MSB-first order.
    #[inline]
    pub(crate) fn read_bits(&mut self, bits: u32) -> Result<u64, AudioError> {
        if bits == 0 {
            return Ok(0);
        }
        if bits > 64 {
            return Err(AudioError::InvalidData);
        }
        let mut remaining = bits;
        let mut acc = 0u64;
        while remaining > 0 {
            let &byte = self.data.get(self.byte_pos).ok_or(AudioError::UnexpectedEof)?;
            let avail = u32::from(8 - self.bit_pos);
            let take = remaining.min(avail);
            let shift = avail - take;
            let mask = if take == 8 { 0xFFu8 } else { (1u8 << take) - 1 };
            let chunk = (byte >> shift) & mask;
            acc = (acc << take) | u64::from(chunk);
            self.bit_pos += take as u8;
            if self.bit_pos == 8 {
                self.bit_pos = 0;
                self.byte_pos += 1;
            }
            remaining -= take;
        }
        Ok(acc)
    }

    /// Reads a two's-complement signed integer of `bits` (`1..=64`) bits.
    #[inline]
    pub(crate) fn read_signed(&mut self, bits: u32) -> Result<i64, AudioError> {
        if bits == 0 || bits > 64 {
            return Err(AudioError::InvalidData);
        }
        let raw = self.read_bits(bits)?;
        let shift = 64 - bits;
        Ok(((raw << shift) as i64) >> shift)
    }

    /// Counts leading `0` bits up to and consuming the terminating `1` bit, returning
    /// [`AudioError::InvalidData`] immediately if more than `max_zeros` zero bits are seen.
    #[inline]
    pub(crate) fn read_unary_bounded(&mut self, max_zeros: u32) -> Result<u32, AudioError> {
        let mut count = 0u32;
        loop {
            let &byte = self.data.get(self.byte_pos).ok_or(AudioError::UnexpectedEof)?;
            let avail = 8 - self.bit_pos;
            let shifted = byte << self.bit_pos;
            let zeros = (shifted.leading_zeros() as u8).min(avail);
            if u32::from(zeros) > max_zeros - count {
                return Err(AudioError::InvalidData);
            }
            count += u32::from(zeros);
            if zeros < avail {
                self.bit_pos += zeros + 1;
                if self.bit_pos == 8 {
                    self.bit_pos = 0;
                    self.byte_pos += 1;
                }
                return Ok(count);
            }
            self.bit_pos = 0;
            self.byte_pos += 1;
        }
    }

    /// Advances to the next byte boundary and rejects non-zero padding bits.
    #[inline]
    pub(crate) fn align_to_byte_zero(&mut self) -> Result<(), AudioError> {
        if self.bit_pos == 0 {
            return Ok(());
        }
        let rem = u32::from(8 - self.bit_pos);
        if self.read_bits(rem)? != 0 {
            return Err(AudioError::InvalidData);
        }
        Ok(())
    }

    /// Reads an RFC 9639 UTF-8-like coded frame (up to 6 bytes) or sample (up to 7 bytes) number.
    pub(crate) fn read_utf8_u64(&mut self, max_bytes: usize) -> Result<u64, AudioError> {
        let first = self.read_byte()?;
        let (len, min_value, mut value) = match first {
            0x00..=0x7F => return Ok(u64::from(first)),
            0xC0..=0xDF => (2usize, 0x80u64, u64::from(first & 0x1F)),
            0xE0..=0xEF => (3usize, 0x800u64, u64::from(first & 0x0F)),
            0xF0..=0xF7 => (4usize, 0x1_0000u64, u64::from(first & 0x07)),
            0xF8..=0xFB => (5usize, 0x20_0000u64, u64::from(first & 0x03)),
            0xFC..=0xFD => (6usize, 0x400_0000u64, u64::from(first & 0x01)),
            0xFE => (7usize, 0x8000_0000u64, 0u64),
            _ => return Err(AudioError::InvalidHeader),
        };
        if len > max_bytes {
            return Err(AudioError::InvalidHeader);
        }
        for _ in 1..len {
            let cont = self.read_byte()?;
            if (cont & 0xC0) != 0x80 {
                return Err(AudioError::InvalidHeader);
            }
            value = (value << 6) | u64::from(cont & 0x3F);
        }
        if value < min_value {
            return Err(AudioError::InvalidHeader);
        }
        Ok(value)
    }
}
