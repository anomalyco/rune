//! Canonical Huffman tables (9-bit primary LUT + 16-bit fallback) and MSB-first JPEG bitstream
//! reader with `0xFF 0x00` byte-unstuffing and `0xFF` fill-byte handling.

use alloc::vec::Vec;

use crate::error::JpegError;

/// Bit width of the fast primary Huffman lookup table (`2^9 = 512` entries = 1 KiB per table).
const LUT_BITS: usize = 9;
const LUT_SIZE: usize = 1 << LUT_BITS;

/// Validated canonical Huffman decoding table (ITU-T T.81 Annex C).
#[derive(Clone, Debug)]
pub(crate) struct HuffmanTable {
    /// Packed `((len as u16) << 8) | (sym as u16)`; `0` indicates a code longer than `LUT_BITS`
    /// or an unassigned prefix.
    lut: [u16; LUT_SIZE],
    /// First canonical code of each bit length `1..=16`.
    min_code: [u32; 16],
    /// Exclusive upper bound (`min_code + count`) for each bit length `1..=16`.
    max_code: [u32; 16],
    /// Starting offset into `values` for each bit length `1..=16`.
    val_offset: [u16; 16],
    /// Symbol values ordered by ascending canonical code length (up to 256).
    values: [u8; 256],
}

impl HuffmanTable {
    /// Builds a validated canonical Huffman table from `BITS` (16 code-length counts) and
    /// `HUFFVAL` (symbol bytes), rejecting total counts `> 256` and oversubscribed trees.
    pub(crate) fn build(counts: &[u8; 16], vals: &[u8]) -> Result<Self, JpegError> {
        let mut total = 0usize;
        for &c in counts {
            total += usize::from(c);
        }
        if total > 256 || vals.len() != total {
            return Err(JpegError::InvalidHuffmanTable);
        }

        let mut lut = [0u16; LUT_SIZE];
        let mut min_code = [0u32; 16];
        let mut max_code = [0u32; 16];
        let mut val_offset = [0u16; 16];
        let mut values = [0u8; 256];
        values[..total].copy_from_slice(vals);

        let mut code = 0u32;
        let mut idx = 0usize;
        for len in 1..=16usize {
            let count = u32::from(counts[len - 1]);
            let limit = 1u32 << len;
            let end_code = code.checked_add(count).ok_or(JpegError::InvalidHuffmanTable)?;
            // ITU-T T.81 §C.2 reserves the all-ones codeword at every length 1..=16.
            if end_code >= limit {
                return Err(JpegError::InvalidHuffmanTable);
            }
            min_code[len - 1] = code;
            max_code[len - 1] = end_code;
            val_offset[len - 1] = idx as u16;

            if len <= LUT_BITS {
                let shift = LUT_BITS - len;
                let span = 1usize << shift;
                for _ in 0..count {
                    let sym = values[idx];
                    let entry = ((len as u16) << 8) | u16::from(sym);
                    let base = (code as usize) << shift;
                    lut[base..base + span].fill(entry);
                    code += 1;
                    idx += 1;
                }
            } else {
                code = end_code;
                idx += count as usize;
            }
            code <<= 1;
        }

        Ok(Self { lut, min_code, max_code, val_offset, values })
    }

    /// Decodes the next symbol from `br`, returning [`JpegError::UnexpectedEof`] when fewer real
    /// bits remain than needed to match a code or [`JpegError::InvalidHuffmanCode`] on an
    /// unassigned bit sequence.
    #[inline]
    pub(crate) fn decode(&self, br: &mut BitReader<'_>) -> Result<u8, JpegError> {
        if br.count < 16 {
            br.refill();
        }
        if br.count == 0 {
            return Err(JpegError::UnexpectedEof);
        }
        let top = (br.buf >> (64 - LUT_BITS)) as usize;
        let entry = self.lut[top];
        let len = u32::from(entry >> 8);
        if len != 0 {
            if len <= br.count {
                br.buf <<= len;
                br.count -= len;
                return Ok((entry & 0xFF) as u8);
            }
            return Err(JpegError::UnexpectedEof);
        }
        self.decode_slow(br)
    }

    #[cold]
    fn decode_slow(&self, br: &mut BitReader<'_>) -> Result<u8, JpegError> {
        let avail = br.count.min(16) as usize;
        for len in (LUT_BITS + 1)..=avail {
            let bits = (br.buf >> (64 - len)) as u32;
            if bits >= self.min_code[len - 1] && bits < self.max_code[len - 1] {
                let idx = usize::from(self.val_offset[len - 1])
                    + (bits - self.min_code[len - 1]) as usize;
                br.buf <<= len;
                br.count -= len as u32;
                return Ok(self.values[idx]);
            }
        }
        if br.count < 16 {
            Err(JpegError::UnexpectedEof)
        } else {
            Err(JpegError::InvalidHuffmanCode)
        }
    }
}

/// Looks up a fallibly allocated Huffman table slot by index.
#[inline]
pub(crate) fn lookup_table(
    tables: &[Vec<HuffmanTable>; 4],
    idx: usize,
    is_ac: bool,
) -> Result<&HuffmanTable, JpegError> {
    tables
        .get(idx)
        .and_then(|slot| slot.first())
        .ok_or(JpegError::MissingHuffmanTable { is_ac, index: idx as u8 })
}

/// MSB-first JPEG entropy-coded bitstream reader.
///
/// Valid bits occupy the most significant `count` bits of `buf`; all lower `64 - count` bits are
/// always zero so peeking past `count` is deterministic and every consumer checks `count`.
pub(crate) struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    buf: u64,
    count: u32,
    marker: Option<u8>,
}

impl<'a> BitReader<'a> {
    /// Creates a reader positioned at `start` (the first byte after an `SOS` segment).
    #[inline]
    pub(crate) fn new(data: &'a [u8], start: usize) -> Self {
        Self { data, pos: start.min(data.len()), buf: 0, count: 0, marker: None }
    }

    /// Refills `buf` up to at least 57 bits when unstuffed scan bytes are available.
    #[inline]
    pub(crate) fn refill(&mut self) {
        if self.marker.is_some() || self.count > 56 {
            return;
        }
        // SWAR fast path: pull up to 7 bytes at once when no 0xFF byte lies in the next 8 bytes.
        if let Some(chunk) = self.data.get(self.pos..self.pos + 8) {
            let word = u64::from_be_bytes([
                chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
            ]);
            let has_ff = (!word).wrapping_sub(0x0101_0101_0101_0101) & word & 0x8080_8080_8080_8080;
            if has_ff == 0 {
                let take = ((64 - self.count) >> 3) as usize;
                self.buf |= word >> self.count;
                self.count += (take as u32) * 8;
                self.buf &= !0u64 << (64 - self.count);
                self.pos += take;
                return;
            }
        }
        self.refill_slow();
    }

    #[cold]
    fn refill_slow(&mut self) {
        while self.count <= 56 {
            if self.marker.is_some() || self.pos >= self.data.len() {
                break;
            }
            let b = self.data[self.pos];
            self.pos += 1;
            if b != 0xFF {
                self.buf |= u64::from(b) << (56 - self.count);
                self.count += 8;
                continue;
            }
            // Skip repeated 0xFF fill bytes per ITU-T T.81 B.1.1.2.
            loop {
                if self.pos >= self.data.len() {
                    return;
                }
                let next = self.data[self.pos];
                self.pos += 1;
                if next == 0x00 {
                    // Byte-stuffed literal 0xFF.
                    self.buf |= 0xFFu64 << (56 - self.count);
                    self.count += 8;
                    break;
                }
                if next != 0xFF {
                    self.marker = Some(next);
                    return;
                }
            }
        }
    }

    /// Reads exactly `nbits` (`1..=16`) MSB-first bits as an unsigned integer.
    #[inline]
    pub(crate) fn read_bits(&mut self, nbits: u32) -> Result<u32, JpegError> {
        debug_assert!((1..=16).contains(&nbits));
        if self.count < nbits {
            self.refill();
            if self.count < nbits {
                return Err(JpegError::UnexpectedEof);
            }
        }
        let val = (self.buf >> (64 - nbits)) as u32;
        self.buf <<= nbits;
        self.count -= nbits;
        Ok(val)
    }

    /// Reads a single bit (`0` or `1`).
    #[inline]
    pub(crate) fn read_bit(&mut self) -> Result<u32, JpegError> {
        self.read_bits(1)
    }

    /// Reads `nbits` (`0..=16`) and applies ITU-T T.81 `EXTEND` sign-magnitude decoding.
    #[inline]
    pub(crate) fn receive_extend(&mut self, nbits: u32) -> Result<i32, JpegError> {
        if nbits == 0 {
            return Ok(0);
        }
        if nbits > 16 {
            return Err(JpegError::InvalidHuffmanCode);
        }
        let v = self.read_bits(nbits)? as i32;
        let vt = 1i32 << (nbits - 1);
        if v < vt { Ok(v + ((-1i32) << nbits) + 1) } else { Ok(v) }
    }

    /// Discards trailing byte-padding bits and consumes the expected `RST0..=RST7` marker.
    pub(crate) fn consume_restart(&mut self, expected_idx: u8) -> Result<(), JpegError> {
        let expected = 0xD0 | (expected_idx & 7);
        // Any complete unread byte already buffered indicates trailing garbage before RSTn.
        if self.count >= 8 {
            return Err(JpegError::InvalidRestartMarker { expected, found: self.marker });
        }
        self.buf = 0;
        self.count = 0;

        let found = if let Some(m) = self.marker.take() {
            Some(m)
        } else {
            self.read_next_marker_at_pos()
        };

        if found == Some(expected) {
            Ok(())
        } else {
            Err(JpegError::InvalidRestartMarker { expected, found })
        }
    }

    /// Ends entropy-coded reading and returns `(marker_byte, byte_offset_after_marker)` for the
    /// next marker following the scan, or `(None, data.len())` at EOF.
    pub(crate) fn finish_scan(mut self) -> (Option<u8>, usize) {
        if let Some(m) = self.marker.take() {
            return (Some(m), self.pos);
        }
        self.buf = 0;
        self.count = 0;
        // Scan forward past any remaining stuffed/padded entropy bytes to the next marker.
        while self.pos < self.data.len() {
            if self.data[self.pos] == 0xFF {
                self.pos += 1;
                while self.pos < self.data.len() && self.data[self.pos] == 0xFF {
                    self.pos += 1;
                }
                if self.pos >= self.data.len() {
                    return (None, self.data.len());
                }
                let next = self.data[self.pos];
                self.pos += 1;
                if next != 0x00 {
                    return (Some(next), self.pos);
                }
            } else {
                self.pos += 1;
            }
        }
        (None, self.data.len())
    }

    fn read_next_marker_at_pos(&mut self) -> Option<u8> {
        if self.pos >= self.data.len() || self.data[self.pos] != 0xFF {
            return None;
        }
        self.pos += 1;
        while self.pos < self.data.len() && self.data[self.pos] == 0xFF {
            self.pos += 1;
        }
        if self.pos >= self.data.len() {
            return None;
        }
        let next = self.data[self.pos];
        self.pos += 1;
        (next != 0x00).then_some(next)
    }
}
