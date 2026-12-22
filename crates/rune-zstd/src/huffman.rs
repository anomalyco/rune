//! RFC 8878 section 4.2 Zstandard canonical Huffman weight decoding (direct 4-bit and
//! FSE-compressed) and 1-stream / 4-stream reverse-bitstream literal decoding (up to 11 bits).

use alloc::vec::Vec;

use crate::error::ZstdError;
use crate::fse::{FseEntry, FseTable, RevBitReader};

/// Maximum RFC 8878 Huffman code length in bits.
pub(crate) const MAX_HUFF_BITS: u8 = 11;
const MAX_FSE_WEIGHT_SYM: usize = 12;
const MAX_FSE_WEIGHT_LOG: u8 = 6;
const MAX_EXPLICIT_WEIGHTS: usize = 255;

/// Flat prefix-lookup table for an RFC 8878 canonical Huffman literal tree.
///
/// Each entry packs `(symbol << 8) | nb_bits` into a single `u16`. An uninitialized table has
/// `max_bits == 0`; valid RFC 8878 tables always satisfy `1 <= max_bits <= MAX_HUFF_BITS`.
#[derive(Clone, Debug, Default)]
pub(crate) struct HuffTable {
    max_bits: u8,
    entries: Vec<u16>,
}

impl HuffTable {
    /// Creates an empty, uninitialized Huffman table without allocating.
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            max_bits: 0,
            entries: Vec::new(),
        }
    }

    /// Marks the table uninitialized while retaining its backing allocation for reuse.
    #[inline]
    pub(crate) fn clear(&mut self) {
        self.max_bits = 0;
        self.entries.clear();
    }

    /// Returns `true` when no valid Huffman tree has been loaded yet.
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.max_bits == 0
    }

    #[cfg(test)]
    pub(crate) fn capacity(&self) -> usize {
        self.entries.capacity()
    }

    #[cfg(test)]
    pub(crate) fn build_codes(&self) -> [(u16, u8); 256] {
        let mut codes = [(0u16, 0u8); 256];
        let mb = self.max_bits;
        for (idx, &entry) in self.entries.iter().enumerate() {
            let sym = (entry >> 8) as usize;
            let nb = entry as u8;
            codes[sym] = ((idx as u16) >> (mb - nb), nb);
        }
        codes
    }

    /// Rebuilds this Huffman lookup table in place from `1..=255` explicit symbol weights, deducing
    /// the final non-zero weight that completes the sum to a power of two `<= 2^11`. Leaves `self`
    /// unchanged on error and reuses existing capacity whenever large enough.
    pub(crate) fn build_from_weights(&mut self, weights: &[u8]) -> Result<(), ZstdError> {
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
        if self.entries.capacity() < size {
            self.entries
                .try_reserve_exact(size - self.entries.len())
                .map_err(|_| ZstdError::OutOfMemory)?;
        }
        self.entries.resize(size, 0);
        for (sym, &w) in all_weights[..count].iter().enumerate() {
            if w == 0 {
                continue;
            }
            let span = 1usize << (w - 1);
            let nb = max_bits + 1 - w;
            let entry = (u16::from(sym as u8) << 8) | u16::from(nb);
            let start = rank_idx[usize::from(w)];
            self.entries[start..start + span].fill(entry);
            rank_idx[usize::from(w)] = start + span;
        }
        self.max_bits = max_bits;
        Ok(())
    }

    /// Reads an RFC 8878 section 4.2.1 Huffman tree description from `input` into `self` (reusing
    /// existing table capacity), returning the total header bytes consumed.
    pub(crate) fn read_into(&mut self, input: &[u8]) -> Result<usize, ZstdError> {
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
            self.build_from_weights(&weights[..count])?;
            return Ok(1 + byte_len);
        }

        let comp_len = usize::from(header);
        if comp_len == 0 {
            return Err(ZstdError::InvalidHuffmanTable);
        }
        let Some(body) = input.get(1..1 + comp_len) else {
            return Err(ZstdError::InvalidHuffmanTable);
        };
        let mut fse_buf = [FseEntry::default(); 1 << MAX_FSE_WEIGHT_LOG];
        let (fse_log, used) =
            FseTable::read_into(body, MAX_FSE_WEIGHT_SYM, MAX_FSE_WEIGHT_LOG, &mut fse_buf)?;
        let fse = &fse_buf[..1usize << fse_log];
        let Some(stream) = body.get(used..) else {
            return Err(ZstdError::InvalidHuffmanTable);
        };
        let mut br = RevBitReader::new(stream).map_err(|_| ZstdError::InvalidHuffmanTable)?;
        let mut s1 = br
            .read_bits(fse_log)
            .map_err(|_| ZstdError::InvalidHuffmanTable)? as usize;
        let mut s2 = br
            .read_bits(fse_log)
            .map_err(|_| ZstdError::InvalidHuffmanTable)? as usize;
        let mut weights = [0u8; MAX_EXPLICIT_WEIGHTS];
        let mut len = 0usize;
        loop {
            let e1 = *fse.get(s1).ok_or(ZstdError::InvalidHuffmanTable)?;
            if len >= MAX_EXPLICIT_WEIGHTS {
                return Err(ZstdError::InvalidHuffmanTable);
            }
            weights[len] = e1.symbol;
            len += 1;
            if br.remaining() < usize::from(e1.nb_bits) {
                let e2 = *fse.get(s2).ok_or(ZstdError::InvalidHuffmanTable)?;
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

            let e2 = *fse.get(s2).ok_or(ZstdError::InvalidHuffmanTable)?;
            if len >= MAX_EXPLICIT_WEIGHTS {
                return Err(ZstdError::InvalidHuffmanTable);
            }
            weights[len] = e2.symbol;
            len += 1;
            if br.remaining() < usize::from(e2.nb_bits) {
                let e1_last = *fse.get(s1).ok_or(ZstdError::InvalidHuffmanTable)?;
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
        self.build_from_weights(&weights[..len])?;
        Ok(1 + comp_len)
    }

    #[inline(always)]
    fn decode_buffered_sym(entries: &[u16], mb: u8, br: &mut RevBitReader<'_>) -> u8 {
        let entry = entries[br.peek_buffered(mb) as usize];
        br.consume_buffered(entry as u8);
        (entry >> 8) as u8
    }

    fn decode_into_slice(
        &self,
        br: &mut RevBitReader<'_>,
        dst: &mut [u8],
    ) -> Result<(), ZstdError> {
        let mb = self.max_bits;
        if mb == 0 {
            return Err(ZstdError::MissingHuffmanTable);
        }
        debug_assert!(mb <= MAX_HUFF_BITS);
        let entries = self.entries.as_slice();
        let mut decoded = 0usize;
        while decoded + 4 <= dst.len() && br.can_fast_refill() {
            // `refill_56` guarantees >= 57 buffered bits; 4 * MAX_HUFF_BITS = 44 <= 57.
            br.refill_56();
            let out = &mut dst[decoded..decoded + 4];
            out[0] = Self::decode_buffered_sym(entries, mb, br);
            out[1] = Self::decode_buffered_sym(entries, mb, br);
            out[2] = Self::decode_buffered_sym(entries, mb, br);
            out[3] = Self::decode_buffered_sym(entries, mb, br);
            decoded += 4;
        }
        while decoded < dst.len() && br.can_fast_refill() {
            br.refill_fast();
            dst[decoded] = Self::decode_buffered_sym(entries, mb, br);
            decoded += 1;
        }
        while !br.is_empty() {
            if decoded >= dst.len() {
                return Err(ZstdError::InvalidHuffmanTable);
            }
            let entry = entries[br.peek_padded(mb) as usize];
            let nb = entry as u8;
            if nb == 0 || br.consume(nb).is_err() {
                return Err(ZstdError::InvalidHuffmanTable);
            }
            dst[decoded] = (entry >> 8) as u8;
            decoded += 1;
        }
        if decoded != dst.len() {
            return Err(ZstdError::InvalidHuffmanTable);
        }
        Ok(())
    }

    /// Decodes a single reverse-bitstream Huffman literal stream of exactly `expected` bytes into
    /// `out` (caller must have already reserved capacity for `expected` bytes).
    pub(crate) fn decode_stream(
        &self,
        stream: &[u8],
        out: &mut Vec<u8>,
        expected: usize,
    ) -> Result<(), ZstdError> {
        if self.max_bits == 0 {
            return Err(ZstdError::MissingHuffmanTable);
        }
        let mut br = RevBitReader::new(stream)?;
        let base = out.len();
        out.try_reserve_exact(expected)
            .map_err(|_| ZstdError::OutOfMemory)?;
        out.resize(base + expected, 0);
        self.decode_into_slice(&mut br, &mut out[base..base + expected])
    }

    /// Decodes an RFC 8878 section 3.1.1.3.1.5 4-stream Huffman literal section (6-byte jump table
    /// followed by four independent reverse bitstreams) into `out`.
    pub(crate) fn decode_four_streams(
        &self,
        streams: &[u8],
        out: &mut Vec<u8>,
        regen: usize,
    ) -> Result<(), ZstdError> {
        let mb = self.max_bits;
        if mb == 0 {
            return Err(ZstdError::MissingHuffmanTable);
        }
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

        let mut r0 = RevBitReader::new(&streams[p0..p1])?;
        let mut r1 = RevBitReader::new(&streams[p1..p2])?;
        let mut r2 = RevBitReader::new(&streams[p2..p3])?;
        let mut r3 = RevBitReader::new(&streams[p3..])?;

        let base = out.len();
        out.try_reserve_exact(regen)
            .map_err(|_| ZstdError::OutOfMemory)?;
        out.resize(base + regen, 0);
        let (out0, rest) = out[base..base + regen].split_at_mut(chunk);
        let (out1, rest) = rest.split_at_mut(chunk);
        let (out2, out3) = rest.split_at_mut(chunk);

        debug_assert!(mb <= MAX_HUFF_BITS);
        let entries = self.entries.as_slice();
        let mut i = 0usize;
        while i + 4 <= last
            && r0.can_fast_refill()
            && r1.can_fast_refill()
            && r2.can_fast_refill()
            && r3.can_fast_refill()
        {
            // Each `refill_56` guarantees >= 57 buffered bits; 4 * MAX_HUFF_BITS = 44 <= 57.
            r0.refill_56();
            r1.refill_56();
            r2.refill_56();
            r3.refill_56();
            let d0 = &mut out0[i..i + 4];
            let d1 = &mut out1[i..i + 4];
            let d2 = &mut out2[i..i + 4];
            let d3 = &mut out3[i..i + 4];
            d0[0] = Self::decode_buffered_sym(entries, mb, &mut r0);
            d1[0] = Self::decode_buffered_sym(entries, mb, &mut r1);
            d2[0] = Self::decode_buffered_sym(entries, mb, &mut r2);
            d3[0] = Self::decode_buffered_sym(entries, mb, &mut r3);
            d0[1] = Self::decode_buffered_sym(entries, mb, &mut r0);
            d1[1] = Self::decode_buffered_sym(entries, mb, &mut r1);
            d2[1] = Self::decode_buffered_sym(entries, mb, &mut r2);
            d3[1] = Self::decode_buffered_sym(entries, mb, &mut r3);
            d0[2] = Self::decode_buffered_sym(entries, mb, &mut r0);
            d1[2] = Self::decode_buffered_sym(entries, mb, &mut r1);
            d2[2] = Self::decode_buffered_sym(entries, mb, &mut r2);
            d3[2] = Self::decode_buffered_sym(entries, mb, &mut r3);
            d0[3] = Self::decode_buffered_sym(entries, mb, &mut r0);
            d1[3] = Self::decode_buffered_sym(entries, mb, &mut r1);
            d2[3] = Self::decode_buffered_sym(entries, mb, &mut r2);
            d3[3] = Self::decode_buffered_sym(entries, mb, &mut r3);
            i += 4;
        }
        while i < last
            && r0.can_fast_refill()
            && r1.can_fast_refill()
            && r2.can_fast_refill()
            && r3.can_fast_refill()
        {
            r0.refill_fast();
            r1.refill_fast();
            r2.refill_fast();
            r3.refill_fast();
            out0[i] = Self::decode_buffered_sym(entries, mb, &mut r0);
            out1[i] = Self::decode_buffered_sym(entries, mb, &mut r1);
            out2[i] = Self::decode_buffered_sym(entries, mb, &mut r2);
            out3[i] = Self::decode_buffered_sym(entries, mb, &mut r3);
            i += 1;
        }

        self.decode_into_slice(&mut r0, &mut out0[i..])?;
        self.decode_into_slice(&mut r1, &mut out1[i..])?;
        self.decode_into_slice(&mut r2, &mut out2[i..])?;
        self.decode_into_slice(&mut r3, &mut out3[i..])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fse::RevBitWriter;

    fn build_codes(table: &HuffTable) -> [(u16, u8); 256] {
        table.build_codes()
    }

    fn encode_stream(codes: &[(u16, u8); 256], syms: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut bw = RevBitWriter::new(&mut out);
        for &s in syms.iter().rev() {
            let (code, nb) = codes[usize::from(s)];
            bw.write_bits(u32::from(code), nb);
        }
        bw.finish();
        out
    }

    fn encode_four(codes: &[(u16, u8); 256], msg: &[u8]) -> Vec<u8> {
        let chunk = msg.len().div_ceil(4);
        let b0 = encode_stream(codes, &msg[..chunk]);
        let b1 = encode_stream(codes, &msg[chunk..chunk * 2]);
        let b2 = encode_stream(codes, &msg[chunk * 2..chunk * 3]);
        let b3 = encode_stream(codes, &msg[chunk * 3..]);
        let mut out = Vec::new();
        out.extend_from_slice(&(b0.len() as u16).to_le_bytes());
        out.extend_from_slice(&(b1.len() as u16).to_le_bytes());
        out.extend_from_slice(&(b2.len() as u16).to_le_bytes());
        out.extend_from_slice(&b0);
        out.extend_from_slice(&b1);
        out.extend_from_slice(&b2);
        out.extend_from_slice(&b3);
        out
    }

    #[test]
    fn huff_table_reuse_retains_capacity_and_reads_fse_header() {
        let mut table = HuffTable::new();
        assert!(table.is_empty());
        table
            .build_from_weights(&[1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10])
            .unwrap();
        let cap = table.capacity();
        let ptr = table.entries.as_ptr();
        assert_eq!(table.max_bits, 11);

        let used_direct = table.read_into(&[129, 0x11]).unwrap();
        assert_eq!(used_direct, 2);
        assert_eq!(table.max_bits, 2);
        assert_eq!(table.capacity(), cap);
        assert_eq!(table.entries.as_ptr(), ptr);
        let direct_entries = table.entries.clone();

        // Invalid rebuild preserves the existing valid tree.
        assert_eq!(table.build_from_weights(&[]), Err(ZstdError::InvalidHuffmanTable));
        assert_eq!(table.max_bits, 2);

        // FSE-compressed header encoding weights `[1, 1]` without heap allocation.
        let used_fse = table.read_into(&[0x04, 0x10, 0x3F, 0x63, 0x04]).unwrap();
        assert_eq!(used_fse, 5);
        assert_eq!(table.entries, direct_entries);
        assert_eq!(table.capacity(), cap);
        assert_eq!(table.entries.as_ptr(), ptr);
    }

    #[test]
    fn huff_single_and_four_stream_tail_boundaries() {
        let mut table = HuffTable::new();
        let weight_sets: &[&[u8]] = &[
            &[1, 1],
            &[1, 1, 2, 3, 4],
            &[1, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10],
        ];
        for weights in weight_sets {
            table.build_from_weights(weights).unwrap();
            let codes = build_codes(&table);
            let sym_count = (weights.len() + 1) as u8;
            let mut out = Vec::new();
            for len in [0usize, 1, 2, 3, 7, 8, 9, 15, 16, 17, 63, 64, 65, 257] {
                let msg: Vec<u8> = (0..len).map(|i| ((i * 7 + 3) % usize::from(sym_count)) as u8).collect();
                let enc = encode_stream(&codes, &msg);
                out.clear();
                table.decode_stream(&enc, &mut out, len).unwrap();
                assert_eq!(out, msg);
            }
            for regen in [6usize, 7, 8, 9, 10, 11, 12, 13, 31, 32, 33, 63, 64, 65, 200, 513] {
                let msg: Vec<u8> = (0..regen)
                    .map(|i| ((i * 11 + 5) % usize::from(sym_count)) as u8)
                    .collect();
                let enc = encode_four(&codes, &msg);
                out.clear();
                table.decode_four_streams(&enc, &mut out, regen).unwrap();
                assert_eq!(out, msg);
            }
        }
    }

    #[test]
    fn huff_rejects_corrupt_and_uninitialized_streams() {
        let empty = HuffTable::new();
        let mut out = Vec::new();
        assert_eq!(empty.decode_stream(&[0x01], &mut out, 0), Err(ZstdError::MissingHuffmanTable));
        assert_eq!(
            empty.decode_four_streams(&[0; 10], &mut out, 6),
            Err(ZstdError::MissingHuffmanTable)
        );

        let mut table = HuffTable::new();
        table.build_from_weights(&[1, 1]).unwrap();
        // Zero sentinel byte.
        assert_eq!(table.decode_stream(&[0x00], &mut out, 0), Err(ZstdError::MalformedBitstream));
        // Mid-code truncation: 1 remaining bit `0` needs a 2-bit symbol (`00` or `01`).
        assert_eq!(
            table.decode_stream(&[0x02], &mut out, 1),
            Err(ZstdError::InvalidHuffmanTable)
        );
        // Extra trailing symbol (two `1` bits below the sentinel bit = `0x07`).
        assert_eq!(
            table.decode_stream(&[0x07], &mut out, 1),
            Err(ZstdError::InvalidHuffmanTable)
        );
        // 4-stream jump-table bounds and zero sentinel in fourth stream.
        assert_eq!(
            table.decode_four_streams(&[1, 0, 1, 0, 1, 0, 1, 1, 1, 1], &mut out, 5),
            Err(ZstdError::InvalidLiterals)
        );
        assert_eq!(
            table.decode_four_streams(&[0, 0, 1, 0, 1, 0, 1, 1, 1, 1], &mut out, 6),
            Err(ZstdError::InvalidLiterals)
        );
        assert_eq!(
            table.decode_four_streams(&[1, 0, 1, 0, 1, 0, 0x07, 0x07, 0x07, 0x00], &mut out, 6),
            Err(ZstdError::MalformedBitstream)
        );
    }
}
