//! RFC 8878 section 4.2 Zstandard canonical Huffman weight decoding (direct 4-bit and
//! FSE-compressed) and 1-stream / 4-stream reverse-bitstream literal decoding (up to 11 bits).

use alloc::vec::Vec;

use crate::error::{ZstdError, try_vec_elem};
use crate::fse::{FseTable, RevBitReader};

/// Maximum RFC 8878 Huffman code length in bits.
pub(crate) const MAX_HUFF_BITS: u8 = 11;
const MAX_FSE_WEIGHT_SYM: usize = 12;
const MAX_FSE_WEIGHT_LOG: u8 = 6;
const MAX_EXPLICIT_WEIGHTS: usize = 255;

/// Flat prefix-lookup table for an RFC 8878 canonical Huffman literal tree.
#[derive(Clone, Debug)]
pub(crate) struct HuffTable {
    max_bits: u8,
    symbols: Vec<u8>,
    bits: Vec<u8>,
}

impl HuffTable {
    /// Builds a Huffman lookup table from `1..=255` explicit symbol weights, deducing the final
    /// non-zero weight that completes the sum to a power of two `<= 2^11`.
    pub(crate) fn from_weights(weights: &[u8]) -> Result<Self, ZstdError> {
        if weights.is_empty() || weights.len() > MAX_EXPLICIT_WEIGHTS {
            return Err(ZstdError::InvalidHuffmanTable);
        }
        let mut weight_sum = 0u32;
        for &w in weights {
            if w > MAX_HUFF_BITS {
                return Err(ZstdError::InvalidHuffmanTable);
            }
            if w > 0 {
                weight_sum += 1u32 << (w - 1);
            }
        }
        if weight_sum == 0 {
            return Err(ZstdError::InvalidHuffmanTable);
        }
        let next_pow2 = weight_sum.next_power_of_two();
        let last_pow = if next_pow2 == weight_sum {
            weight_sum
        } else {
            next_pow2 - weight_sum
        };
        if !last_pow.is_power_of_two() {
            return Err(ZstdError::InvalidHuffmanTable);
        }
        let total = weight_sum + last_pow;
        let max_bits = total.trailing_zeros() as u8;
        if max_bits == 0 || max_bits > MAX_HUFF_BITS {
            return Err(ZstdError::InvalidHuffmanTable);
        }
        let last_weight = (last_pow.trailing_zeros() as u8) + 1;
        let count = weights.len() + 1;
        let mut all_weights = [0u8; 256];
        all_weights[..weights.len()].copy_from_slice(weights);
        all_weights[weights.len()] = last_weight;

        let mut rank_count = [0usize; 12];
        for &w in &all_weights[..count] {
            rank_count[usize::from(w)] += 1;
        }
        // RFC 8878 section 4.2.1.3: a valid tree of depth `max_bits >= 1` must have a non-zero,
        // even number (`>= 2`) of weight-1 (`max_bits`-length) symbols (rejects e.g. `[2]`).
        if rank_count[1] < 2 || (rank_count[1] & 1) != 0 {
            return Err(ZstdError::InvalidHuffmanTable);
        }
        let mut rank_idx = [0usize; 12];
        let mut idx = 0usize;
        for w in 1..=usize::from(max_bits) {
            rank_idx[w] = idx;
            idx += rank_count[w] << (w - 1);
        }
        let size = 1usize << max_bits;
        if idx != size {
            return Err(ZstdError::InvalidHuffmanTable);
        }
        let mut symbols = try_vec_elem(0u8, size)?;
        let mut bits = try_vec_elem(0u8, size)?;
        for (sym, &w) in all_weights[..count].iter().enumerate() {
            if w == 0 {
                continue;
            }
            let span = 1usize << (w - 1);
            let nb = max_bits + 1 - w;
            let start = rank_idx[usize::from(w)];
            symbols[start..start + span].fill(sym as u8);
            bits[start..start + span].fill(nb);
            rank_idx[usize::from(w)] = start + span;
        }
        Ok(Self {
            max_bits,
            symbols,
            bits,
        })
    }

    /// Reads an RFC 8878 section 4.2.1 Huffman tree description from `input`, returning the table
    /// and total header bytes consumed.
    pub(crate) fn read(input: &[u8]) -> Result<(Self, usize), ZstdError> {
        let Some(&header) = input.first() else {
            return Err(ZstdError::InvalidHuffmanTable);
        };
        if header >= 128 {
            let count = usize::from(header - 127);
            let byte_len = count.div_ceil(2);
            let Some(body) = input.get(1..1 + byte_len) else {
                return Err(ZstdError::InvalidHuffmanTable);
            };
            let mut weights = [0u8; 128];
            for i in 0..count {
                let b = body[i / 2];
                weights[i] = if i & 1 == 0 { b >> 4 } else { b & 0x0F };
            }
            return Ok((Self::from_weights(&weights[..count])?, 1 + byte_len));
        }

        let comp_len = usize::from(header);
        if comp_len == 0 {
            return Err(ZstdError::InvalidHuffmanTable);
        }
        let Some(body) = input.get(1..1 + comp_len) else {
            return Err(ZstdError::InvalidHuffmanTable);
        };
        let (fse, used) = FseTable::read(body, MAX_FSE_WEIGHT_SYM, MAX_FSE_WEIGHT_LOG)?;
        let Some(stream) = body.get(used..) else {
            return Err(ZstdError::InvalidHuffmanTable);
        };
        let mut br = RevBitReader::new(stream).map_err(|_| ZstdError::InvalidHuffmanTable)?;
        let mut s1 = br
            .read_bits(fse.accuracy_log)
            .map_err(|_| ZstdError::InvalidHuffmanTable)? as usize;
        let mut s2 = br
            .read_bits(fse.accuracy_log)
            .map_err(|_| ZstdError::InvalidHuffmanTable)? as usize;
        let mut weights = [0u8; MAX_EXPLICIT_WEIGHTS];
        let mut len = 0usize;
        loop {
            let e1 = *fse.entries.get(s1).ok_or(ZstdError::InvalidHuffmanTable)?;
            if len >= MAX_EXPLICIT_WEIGHTS {
                return Err(ZstdError::InvalidHuffmanTable);
            }
            weights[len] = e1.symbol;
            len += 1;
            if br.remaining() < usize::from(e1.nb_bits) {
                let e2 = *fse.entries.get(s2).ok_or(ZstdError::InvalidHuffmanTable)?;
                if len >= MAX_EXPLICIT_WEIGHTS {
                    return Err(ZstdError::InvalidHuffmanTable);
                }
                weights[len] = e2.symbol;
                len += 1;
                break;
            }
            let extra1 = br
                .read_bits(e1.nb_bits)
                .map_err(|_| ZstdError::InvalidHuffmanTable)? as usize;
            s1 = usize::from(e1.baseline) + extra1;

            let e2 = *fse.entries.get(s2).ok_or(ZstdError::InvalidHuffmanTable)?;
            if len >= MAX_EXPLICIT_WEIGHTS {
                return Err(ZstdError::InvalidHuffmanTable);
            }
            weights[len] = e2.symbol;
            len += 1;
            if br.remaining() < usize::from(e2.nb_bits) {
                let e1_last = *fse.entries.get(s1).ok_or(ZstdError::InvalidHuffmanTable)?;
                if len >= MAX_EXPLICIT_WEIGHTS {
                    return Err(ZstdError::InvalidHuffmanTable);
                }
                weights[len] = e1_last.symbol;
                len += 1;
                break;
            }
            let extra2 = br
                .read_bits(e2.nb_bits)
                .map_err(|_| ZstdError::InvalidHuffmanTable)? as usize;
            s2 = usize::from(e2.baseline) + extra2;
        }
        Ok((Self::from_weights(&weights[..len])?, 1 + comp_len))
    }

    /// Decodes a single reverse-bitstream Huffman literal stream of exactly `expected` bytes into
    /// `out` (caller must have already reserved capacity for `expected` bytes).
    pub(crate) fn decode_stream(
        &self,
        stream: &[u8],
        out: &mut Vec<u8>,
        expected: usize,
    ) -> Result<(), ZstdError> {
        let mut br = RevBitReader::new(stream)?;
        let mb = self.max_bits;
        let mut decoded = 0usize;
        while br.remaining() > 0 {
            if decoded >= expected {
                return Err(ZstdError::InvalidHuffmanTable);
            }
            let idx = br.peek_padded(mb) as usize;
            let nb = self.bits[idx];
            if nb == 0 || usize::from(nb) > br.remaining() {
                return Err(ZstdError::InvalidHuffmanTable);
            }
            br.consume(nb);
            out.push(self.symbols[idx]);
            decoded += 1;
        }
        if decoded != expected {
            return Err(ZstdError::InvalidHuffmanTable);
        }
        Ok(())
    }

    /// Decodes an RFC 8878 section 3.1.1.3.1.5 4-stream Huffman literal section (6-byte jump table
    /// followed by four independent reverse bitstreams) into `out`.
    pub(crate) fn decode_four_streams(
        &self,
        streams: &[u8],
        out: &mut Vec<u8>,
        regen: usize,
    ) -> Result<(), ZstdError> {
        if regen < 6 || streams.len() < 10 {
            return Err(ZstdError::InvalidLiterals);
        }
        let s1 = usize::from(u16::from_le_bytes([streams[0], streams[1]]));
        let s2 = usize::from(u16::from_le_bytes([streams[2], streams[3]]));
        let s3 = usize::from(u16::from_le_bytes([streams[4], streams[5]]));
        if s1 == 0 || s2 == 0 || s3 == 0 {
            return Err(ZstdError::InvalidLiterals);
        }
        let p0 = 6usize;
        let p1 = p0.checked_add(s1).ok_or(ZstdError::InvalidLiterals)?;
        let p2 = p1.checked_add(s2).ok_or(ZstdError::InvalidLiterals)?;
        let p3 = p2.checked_add(s3).ok_or(ZstdError::InvalidLiterals)?;
        if p3 >= streams.len() {
            return Err(ZstdError::InvalidLiterals);
        }
        let chunk = regen.div_ceil(4);
        let last = regen
            .checked_sub(chunk * 3)
            .ok_or(ZstdError::InvalidLiterals)?;
        self.decode_stream(&streams[p0..p1], out, chunk)?;
        self.decode_stream(&streams[p1..p2], out, chunk)?;
        self.decode_stream(&streams[p2..p3], out, chunk)?;
        self.decode_stream(&streams[p3..], out, last)
    }
}
