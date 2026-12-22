//! MSB-first bitstream reader, RFC 9639 UTF-8 coded integers, and FLAC CRC-8/CRC-16 checksums.

use crate::error::AudioError;

static CRC8_TABLE: [u8; 256] = make_crc8_table();
// Single shared 4 KiB slicing-by-8 table so inlined/cross-CGU callers do not duplicate it.
static CRC16_TABLES: [[u16; 256]; 8] = make_crc16_tables();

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

const fn make_crc16_tables() -> [[u16; 256]; 8] {
    let mut tables = [[0u16; 256]; 8];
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
        tables[0][i] = crc;
        i += 1;
    }
    let mut t = 1usize;
    while t < 8 {
        let mut i = 0usize;
        while i < 256 {
            let prev = tables[t - 1][i];
            tables[t][i] = (prev << 8) ^ tables[0][(prev >> 8) as usize];
            i += 1;
        }
        t += 1;
    }
    tables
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
    let t = &CRC16_TABLES;
    let (chunks, tail) = data.as_chunks::<8>();
    for c in chunks {
        let hi = usize::from(((crc >> 8) as u8) ^ c[0]);
        let lo = usize::from((crc as u8) ^ c[1]);
        crc = t[7][hi]
            ^ t[6][lo]
            ^ t[5][usize::from(c[2])]
            ^ t[4][usize::from(c[3])]
            ^ t[3][usize::from(c[4])]
            ^ t[2][usize::from(c[5])]
            ^ t[1][usize::from(c[6])]
            ^ t[0][usize::from(c[7])];
    }
    for &b in tail {
        let idx = usize::from(((crc >> 8) as u8) ^ b);
        crc = (crc << 8) ^ t[0][idx];
    }
    crc
}

/// Pulls `1..=8` bytes into a left-aligned MSB-first reservoir when `*bits <= 56` and at least
/// 8 unread bytes remain in `data`.
#[inline]
fn refill_regs(data: &[u8], byte_pos: &mut usize, buf: &mut u64, bits: &mut u32) {
    debug_assert!(*bits <= 56 && data.len().saturating_sub(*byte_pos) >= 8);
    let src = &data[*byte_pos..*byte_pos + 8];
    let chunk = u64::from_be_bytes([
        src[0], src[1], src[2], src[3], src[4], src[5], src[6], src[7],
    ]);
    let take = ((64 - *bits) >> 3) as usize;
    let new_bits = *bits + ((take as u32) << 3);
    *buf = (*buf | (chunk >> *bits)) & (!0u64 << (64 - new_bits));
    *byte_pos += take;
    *bits = new_bits;
}

/// Unfolds a zigzag-encoded unsigned Rice residual to a signed `i64`.
#[inline]
const fn zigzag_i64(folded: u64) -> i64 {
    ((folded >> 1) as i64) ^ -((folded & 1) as i64)
}

/// Returns the inclusive `(min, max)` signed integer range for a two's-complement `bits`-wide value
/// (`1 <= bits <= 63`).
#[inline]
pub(crate) const fn sample_bounds(bits: u32) -> (i64, i64) {
    let half = 1i64 << (bits - 1);
    (-half, half - 1)
}

/// MSB-first bit reader over an immutable byte slice backed by a 64-bit reservoir.
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    /// Next unread byte index in `data` to pull into `buf` (always `>=` logical byte offset).
    byte_pos: usize,
    /// Left-aligned MSB-first bit cache; top `bits` bits are valid, lower `64 - bits` are `0`.
    buf: u64,
    /// Number of valid bits currently cached in `buf` (`0..=64`).
    bits: u32,
}

impl<'a> BitReader<'a> {
    #[inline]
    pub(crate) const fn new(data: &'a [u8], byte_pos: usize) -> Self {
        Self {
            data,
            byte_pos,
            buf: 0,
            bits: 0,
        }
    }

    #[inline]
    pub(crate) const fn byte_pos(&self) -> usize {
        self.byte_pos - self.bits.div_ceil(8) as usize
    }

    #[inline]
    pub(crate) const fn is_at_end(&self) -> bool {
        self.bits == 0 && self.byte_pos >= self.data.len()
    }

    #[inline]
    pub(crate) const fn remaining_bits(&self) -> u64 {
        let rem_bytes = self.data.len().saturating_sub(self.byte_pos) as u64;
        rem_bytes.saturating_mul(8).saturating_add(self.bits as u64)
    }

    #[inline]
    fn refill(&mut self) {
        if self.bits >= 56 {
            return;
        }
        let avail_bytes = self.data.len().saturating_sub(self.byte_pos);
        if avail_bytes >= 8 {
            refill_regs(self.data, &mut self.byte_pos, &mut self.buf, &mut self.bits);
            return;
        }
        while self.bits <= 56 && self.byte_pos < self.data.len() {
            self.buf |= u64::from(self.data[self.byte_pos]) << (56 - self.bits);
            self.byte_pos += 1;
            self.bits += 8;
        }
    }

    #[inline]
    pub(crate) fn read_byte(&mut self) -> Result<u8, AudioError> {
        Ok(self.read_bits(8)? as u8)
    }

    #[inline]
    pub(crate) fn read_u16_be(&mut self) -> Result<u16, AudioError> {
        Ok(self.read_bits(16)? as u16)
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
        if bits <= 56 {
            if self.bits < bits {
                self.refill();
                if self.bits < bits {
                    self.buf = 0;
                    self.bits = 0;
                    self.byte_pos = self.byte_pos.max(self.data.len());
                    return Err(AudioError::UnexpectedEof);
                }
            }
            let val = self.buf >> (64 - bits);
            self.buf <<= bits;
            self.bits -= bits;
            return Ok(val);
        }
        if self.remaining_bits() < u64::from(bits) {
            self.buf = 0;
            self.bits = 0;
            self.byte_pos = self.byte_pos.max(self.data.len());
            return Err(AudioError::UnexpectedEof);
        }
        let hi = self.read_bits(32)?;
        let rem = bits - 32;
        let lo = self.read_bits(rem)?;
        Ok((hi << rem) | lo)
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
            if self.bits == 0 {
                self.refill();
                if self.bits == 0 {
                    return Err(AudioError::UnexpectedEof);
                }
            }
            let zeros = self.buf.leading_zeros().min(self.bits);
            if zeros > max_zeros - count {
                return Err(AudioError::InvalidData);
            }
            count += zeros;
            if zeros < self.bits {
                let consume = zeros + 1;
                if consume == 64 {
                    self.buf = 0;
                } else {
                    self.buf <<= consume;
                }
                self.bits -= consume;
                return Ok(count);
            }
            self.buf = 0;
            self.bits = 0;
        }
    }

    /// Decodes one Rice-coded unsigned value `(quotient << param) | remainder` (`param <= 31`),
    /// returning [`AudioError::InvalidData`] if `quotient > max_zeros`.
    #[inline]
    pub(crate) fn read_rice(&mut self, param: u32, max_zeros: u32) -> Result<u64, AudioError> {
        debug_assert!(param <= 31);
        if self.bits <= param + 16 {
            self.refill();
        }
        let zeros = self.buf.leading_zeros();
        if zeros < self.bits {
            if zeros > max_zeros {
                return Err(AudioError::InvalidData);
            }
            let rem_after_unary = self.bits - zeros - 1;
            if param <= rem_after_unary {
                let rem = if param == 0 {
                    0
                } else {
                    (self.buf << (zeros + 1)) >> (64 - param)
                };
                let total = zeros + 1 + param;
                if total == 64 {
                    self.buf = 0;
                } else {
                    self.buf <<= total;
                }
                self.bits -= total;
                return Ok((u64::from(zeros) << param) | rem);
            }
        }
        let quotient = self.read_unary_bounded(max_zeros)?;
        let rem = self.read_bits(param)?;
        Ok((u64::from(quotient) << param) | rem)
    }

    #[cold]
    #[inline(never)]
    fn read_rice_slow(
        &mut self,
        param: u32,
        max_folded: u64,
        max_q: u32,
        slack: &mut u64,
    ) -> Result<i64, AudioError> {
        let folded = self.read_rice(param, max_q)?;
        *slack -= folded >> param;
        if folded > max_folded {
            return Err(AudioError::InvalidData);
        }
        Ok(zigzag_i64(folded))
    }

    /// Decodes a Rice/Rice2 partition (`param <= 31`) of zigzag-folded residuals into `dst`,
    /// enforcing `max_folded` and remaining-bit slack identically to [`Self::read_rice`].
    pub(crate) fn read_rice_partition_fast(
        &mut self,
        param: u32,
        max_folded: u64,
        dst: &mut [i64],
    ) -> Result<(), AudioError> {
        if param > 31 {
            return Err(AudioError::InvalidData);
        }
        let min_step = 1u64 + u64::from(param);
        let total_min = (dst.len() as u64).saturating_mul(min_step);
        let rem_bits = self.remaining_bits();
        if rem_bits < total_min {
            return Err(AudioError::UnexpectedEof);
        }
        let mut slack = rem_bits - total_min;
        let q_cap = (max_folded >> param).min(u64::from(u32::MAX));
        let mut i = 0usize;

        if let Some(safe_end) = self.data.len().checked_sub(8) {
            let data = self.data;
            let mut buf = self.buf;
            let mut bits = self.bits;
            let mut byte_pos = self.byte_pos;
            if param == 0 {
                while i < dst.len() && byte_pos <= safe_end {
                    if bits <= 56 {
                        refill_regs(data, &mut byte_pos, &mut buf, &mut bits);
                    }
                    let max_q = q_cap.min(slack) as u32;
                    let zeros = buf.leading_zeros();
                    if zeros < bits {
                        if zeros > max_q {
                            (self.buf, self.bits, self.byte_pos) = (buf, bits, byte_pos);
                            return Err(AudioError::InvalidData);
                        }
                        let consume = zeros + 1;
                        buf = if consume == 64 { 0 } else { buf << consume };
                        bits -= consume;
                        let folded = u64::from(zeros);
                        slack -= folded;
                        dst[i] = zigzag_i64(folded);
                    } else {
                        (self.buf, self.bits, self.byte_pos) = (buf, bits, byte_pos);
                        dst[i] = self.read_rice_slow(0, max_folded, max_q, &mut slack)?;
                        (buf, bits, byte_pos) = (self.buf, self.bits, self.byte_pos);
                    }
                    i += 1;
                }
            } else {
                let rem_shift = 64 - param;
                while i < dst.len() && byte_pos <= safe_end {
                    if bits <= 56 {
                        refill_regs(data, &mut byte_pos, &mut buf, &mut bits);
                    }
                    let max_q = q_cap.min(slack) as u32;
                    let zeros = buf.leading_zeros();
                    if zeros < bits && param <= bits - zeros - 1 {
                        if zeros > max_q {
                            (self.buf, self.bits, self.byte_pos) = (buf, bits, byte_pos);
                            return Err(AudioError::InvalidData);
                        }
                        let rem = (buf << (zeros + 1)) >> rem_shift;
                        let total = zeros + 1 + param;
                        buf = if total == 64 { 0 } else { buf << total };
                        bits -= total;
                        let folded = (u64::from(zeros) << param) | rem;
                        slack -= u64::from(zeros);
                        if folded > max_folded {
                            (self.buf, self.bits, self.byte_pos) = (buf, bits, byte_pos);
                            return Err(AudioError::InvalidData);
                        }
                        dst[i] = zigzag_i64(folded);
                    } else {
                        (self.buf, self.bits, self.byte_pos) = (buf, bits, byte_pos);
                        dst[i] = self.read_rice_slow(param, max_folded, max_q, &mut slack)?;
                        (buf, bits, byte_pos) = (self.buf, self.bits, self.byte_pos);
                    }
                    i += 1;
                }
            }
            (self.buf, self.bits, self.byte_pos) = (buf, bits, byte_pos);
        }

        for slot in &mut dst[i..] {
            let max_q = q_cap.min(slack) as u32;
            let folded = self.read_rice(param, max_q)?;
            slack -= folded >> param;
            if folded > max_folded {
                return Err(AudioError::InvalidData);
            }
            *slot = zigzag_i64(folded);
        }
        Ok(())
    }

    /// Advances to the next byte boundary and rejects non-zero padding bits.
    #[inline]
    pub(crate) fn align_to_byte_zero(&mut self) -> Result<(), AudioError> {
        let rem = self.bits & 7;
        if rem == 0 {
            return Ok(());
        }
        let pad = self.buf >> (64 - rem);
        self.buf <<= rem;
        self.bits -= rem;
        if pad != 0 {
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

#[cfg(test)]
mod tests {
    use crate::error::AudioError;

    use super::BitReader;

    fn read_ref(data: &[u8], bit_pos: &mut usize, bits: u32) -> u64 {
        let mut acc = 0u64;
        for _ in 0..bits {
            let b = (data[*bit_pos >> 3] >> (7 - (*bit_pos & 7))) & 1;
            acc = (acc << 1) | u64::from(b);
            *bit_pos += 1;
        }
        acc
    }

    #[test]
    fn bit_reader_reservoir_alignment_and_wide_reads() {
        let data = [
            0x12u8, 0x34, 0x56, 0x78, 0x9A, 0xBC, 0xDE, 0xF0, 0x0F, 0xED, 0xCB, 0xA9, 0x87, 0x65,
            0x43, 0x21, 0x80, 0x55,
        ];
        let mut r = BitReader::new(&data, 0);
        assert_eq!(r.read_bits(0), Ok(0));
        assert_eq!(r.read_bits(65), Err(AudioError::InvalidData));
        assert_eq!(r.read_signed(0), Err(AudioError::InvalidData));
        assert_eq!(r.read_bits(3), Ok(0));
        assert_eq!(r.byte_pos(), 0);
        assert_eq!(r.read_bits(5), Ok(0x12));
        assert_eq!(r.byte_pos(), 1);
        assert_eq!(r.read_bits(64), Ok(0x3456_789A_BCDE_F00F));
        assert_eq!(r.byte_pos(), 9);
        assert_eq!(r.read_bits(57), Ok(0xEDCB_A987_6543_2180u64 >> 7));
        assert_eq!(r.byte_pos(), 16);
        assert_eq!(r.align_to_byte_zero(), Ok(()));
        assert_eq!(r.byte_pos(), 17);
        assert_eq!(r.read_bits(1), Ok(0));
        assert_eq!(r.align_to_byte_zero(), Err(AudioError::InvalidData));
        assert!(r.is_at_end());
        assert_eq!(r.read_bits(1), Err(AudioError::UnexpectedEof));

        let mut past = BitReader::new(&data, data.len() + 4);
        assert!(past.is_at_end());
        assert_eq!(past.remaining_bits(), 0);
        assert_eq!(past.byte_pos(), data.len() + 4);
        assert_eq!(past.read_bits(1), Err(AudioError::UnexpectedEof));
        assert_eq!(past.byte_pos(), data.len() + 4);

        let mut trunc = BitReader::new(&[0xFF; 9], 0);
        assert_eq!(trunc.read_bits(12), Ok(0xFFF));
        assert_eq!(trunc.read_bits(64), Err(AudioError::UnexpectedEof));
        assert_eq!((trunc.remaining_bits(), trunc.is_at_end()), (0, true));

        let mut trunc_sm = BitReader::new(&[0xFF; 2], 0);
        assert_eq!(trunc_sm.read_bits(11), Ok(0x7FF));
        assert_eq!(trunc_sm.read_bits(8), Err(AudioError::UnexpectedEof));
        assert_eq!((trunc_sm.remaining_bits(), trunc_sm.is_at_end()), (0, true));
    }

    #[test]
    fn bit_reader_matches_reference_for_all_widths_and_unary_edges() {
        let mut data = [0u8; 320];
        for (i, b) in data.iter_mut().enumerate() {
            *b = (i as u8).wrapping_mul(41).wrapping_add(0x17);
        }
        let mut r = BitReader::new(&data, 1);
        let mut pos = 8usize;
        for w in 0..=64u32 {
            assert_eq!(r.byte_pos(), pos >> 3);
            assert_eq!(r.remaining_bits(), (data.len() * 8 - pos) as u64);
            assert_eq!(r.read_bits(w), Ok(read_ref(&data, &mut pos, w)));
        }

        let shift64 = [0u8, 0, 0, 0, 0, 0, 0, 1, 0xFF];
        let mut r64 = BitReader::new(&shift64, 0);
        assert_eq!(r64.read_unary_bounded(63), Ok(63));
        assert_eq!(r64.read_byte(), Ok(0xFF));

        let mut r_rice64 = BitReader::new(&shift64, 0);
        assert_eq!(r_rice64.read_rice(0, 63), Ok(63));
        assert_eq!(r_rice64.read_byte(), Ok(0xFF));

        let mut long = [0u8; 24];
        long[16] = 0x2A;
        let mut rl = BitReader::new(&long, 0);
        assert_eq!(rl.read_unary_bounded(130), Ok(130));
        assert_eq!(rl.read_bits(5), Ok(0x0A));

        let mut rb = BitReader::new(&long, 0);
        assert_eq!(rb.read_unary_bounded(129), Err(AudioError::InvalidData));

        let mut reof = BitReader::new(&[0u8; 3], 0);
        assert_eq!(reof.read_unary_bounded(24), Err(AudioError::UnexpectedEof));
    }
}
