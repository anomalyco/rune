//! FSE, Huffman, and backwards-bitstream decoders for RFC 8878 Zstandard frames.

use crate::ImageError;

const MAX_FSE_LOG: u8 = 9;
const MAX_FSE_SIZE: usize = 1 << MAX_FSE_LOG;
const MAX_FSE_WEIGHT_LOG: u8 = 6;
const MAX_HUFF_BITS: u8 = 11;
const MAX_EXPLICIT_WEIGHTS: usize = 255;

pub(super) const PREDEF_LL: [i16; 36] = [
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1,
    1, -1, -1, -1, -1,
];
pub(super) const PREDEF_ML: [i16; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];
pub(super) const PREDEF_OF: [i16; 29] = [
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];

pub(super) static LL_BASE: [u32; 36] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28, 32, 40, 48, 64,
    128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536,
];
pub(super) const LL_BITS: [u8; 36] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11,
    12, 13, 14, 15, 16,
];

pub(super) static ML_BASE: [u32; 53] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27,
    28, 29, 30, 31, 32, 33, 34, 35, 37, 39, 41, 43, 47, 51, 59, 67, 83, 99, 131, 259, 515, 1027,
    2051, 4099, 8195, 16387, 32771, 65539,
];
pub(super) const ML_BITS: [u8; 53] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
];

pub(super) fn err(msg: &'static str) -> ImageError {
    ImageError(format!("KTX2 zstd: {msg}"))
}

#[derive(Clone, Copy, Default)]
pub(super) struct FseEntry {
    pub(super) symbol: u8,
    pub(super) nb_bits: u8,
    pub(super) baseline: u16,
}

#[derive(Clone)]
pub(super) struct FseTable {
    pub(super) accuracy_log: u8,
    pub(super) entries: Vec<FseEntry>,
}

impl FseTable {
    pub(super) const fn new() -> Self {
        Self { accuracy_log: 0, entries: Vec::new() }
    }

    pub(super) fn clear(&mut self) {
        self.accuracy_log = 0;
        self.entries.clear();
    }

    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn set_rle(&mut self, symbol: u8) {
        self.accuracy_log = 0;
        self.entries.clear();
        self.entries.push(FseEntry { symbol, nb_bits: 0, baseline: 0 });
    }

    fn fill_from_probs(probs: &[i16], accuracy_log: u8, out: &mut [FseEntry]) -> Result<(), ImageError> {
        if accuracy_log > MAX_FSE_LOG || probs.len() > 256 {
            return Err(err("FSE accuracy log out of range"));
        }
        let size = 1usize << accuracy_log;
        if out.len() < size {
            return Err(err("FSE table overflow"));
        }
        let mask = size - 1;
        let step = (size >> 1) + (size >> 3) + 3;
        let mut symbols = [0u8; MAX_FSE_SIZE];
        let mut next_state = [0u16; 256];
        let mut high = size;
        let mut total = 0usize;
        for (sym, &p) in probs.iter().enumerate() {
            if p == -1 {
                if high == 0 {
                    return Err(err("FSE table overflow"));
                }
                high -= 1;
                symbols[high] = sym as u8;
                next_state[sym] = 1;
                total += 1;
            } else if p > 0 {
                next_state[sym] = p as u16;
                total += p as usize;
            } else if p < -1 {
                return Err(err("invalid FSE probability"));
            }
        }
        if total != size {
            return Err(err("FSE probability sum mismatch"));
        }
        let mut pos = 0usize;
        for (sym, &p) in probs.iter().enumerate() {
            if p <= 0 {
                continue;
            }
            for _ in 0..p {
                while pos >= high {
                    pos = (pos + step) & mask;
                }
                symbols[pos] = sym as u8;
                pos = (pos + step) & mask;
                while pos >= high && high > 0 {
                    pos = (pos + step) & mask;
                }
            }
        }
        for (slot, &sym) in out[..size].iter_mut().zip(symbols[..size].iter()) {
            let state = usize::from(next_state[usize::from(sym)]);
            if state == 0 {
                return Err(err("corrupt FSE symbol state"));
            }
            next_state[usize::from(sym)] = (state + 1) as u16;
            let high_bit = (usize::BITS - 1 - state.leading_zeros()) as u8;
            let nb_bits = accuracy_log.saturating_sub(high_bit);
            let baseline = ((state << nb_bits).wrapping_sub(size)) as u16;
            *slot = FseEntry { symbol: sym, nb_bits, baseline };
        }
        Ok(())
    }

    pub(super) fn from_probs_into(&mut self, probs: &[i16], accuracy_log: u8) -> Result<(), ImageError> {
        if accuracy_log > MAX_FSE_LOG || probs.len() > 256 {
            return Err(err("FSE accuracy log out of range"));
        }
        let size = 1usize << accuracy_log;
        self.entries.resize(size, FseEntry::default());
        if let Err(e) = Self::fill_from_probs(probs, accuracy_log, &mut self.entries) {
            self.clear();
            return Err(e);
        }
        self.accuracy_log = accuracy_log;
        Ok(())
    }

    fn read_into_slice(
        input: &[u8],
        max_symbol: usize,
        max_log: u8,
        out: &mut [FseEntry],
    ) -> Result<(u8, usize), ImageError> {
        let mut probs = [0i16; 256];
        let (accuracy_log, count, consumed) = Self::read_probs(input, max_symbol, max_log, &mut probs)?;
        Self::fill_from_probs(&probs[..count], accuracy_log, out)?;
        Ok((accuracy_log, consumed))
    }

    pub(super) fn read_into(
        &mut self,
        input: &[u8],
        max_symbol: usize,
        max_log: u8,
    ) -> Result<usize, ImageError> {
        let mut probs = [0i16; 256];
        let (accuracy_log, count, consumed) = Self::read_probs(input, max_symbol, max_log, &mut probs)?;
        self.from_probs_into(&probs[..count], accuracy_log)?;
        Ok(consumed)
    }

    fn read_probs(
        input: &[u8],
        max_symbol: usize,
        max_log: u8,
        probs: &mut [i16; 256],
    ) -> Result<(u8, usize, usize), ImageError> {
        if max_symbol >= 256 {
            return Err(err("FSE table overflow"));
        }
        let mut bit_pos = 0usize;
        let total_bits = input.len().saturating_mul(8);
        let peek = |bp: usize, n: u8| -> u32 {
            if n == 0 {
                return 0;
            }
            let byte = bp / 8;
            let shift = bp % 8;
            let mut v = 0u64;
            for i in 0..4 {
                if let Some(&b) = input.get(byte + i) {
                    v |= u64::from(b) << (i * 8);
                }
            }
            ((v >> shift) & ((1u64 << n) - 1)) as u32
        };
        if total_bits < 4 {
            return Err(err("truncated FSE header"));
        }
        let accuracy_log = (peek(bit_pos, 4) as u8) + 5;
        bit_pos += 4;
        if accuracy_log > max_log || accuracy_log > MAX_FSE_LOG {
            return Err(err("FSE accuracy log out of range"));
        }
        let mut remaining = (1i32 << accuracy_log) + 1;
        let mut threshold = 1i32 << accuracy_log;
        let mut nb_bits = accuracy_log + 1;
        let mut count = 0usize;
        let mut prev_zero = false;
        while remaining > 1 && count <= max_symbol {
            if prev_zero {
                loop {
                    if bit_pos + 2 > total_bits {
                        return Err(err("truncated FSE zero repeat"));
                    }
                    let rep = peek(bit_pos, 2) as usize;
                    bit_pos += 2;
                    for _ in 0..rep {
                        if count <= max_symbol {
                            probs[count] = 0;
                            count += 1;
                        }
                    }
                    if rep < 3 {
                        break;
                    }
                }
                if count > max_symbol {
                    break;
                }
            }
            let small = 2 * threshold - 1 - remaining;
            let low = peek(bit_pos, nb_bits - 1) as i32;
            let value = if low < small {
                bit_pos += (nb_bits - 1) as usize;
                low
            } else {
                let full = peek(bit_pos, nb_bits) as i32;
                bit_pos += nb_bits as usize;
                if full >= threshold { full - small } else { full }
            };
            if bit_pos > total_bits {
                return Err(err("truncated FSE probability table"));
            }
            let prob = value - 1;
            if prob == -1 {
                remaining -= 1;
            } else {
                remaining -= prob;
            }
            if remaining < 1 {
                return Err(err("FSE probability underflow"));
            }
            probs[count] = prob as i16;
            count += 1;
            prev_zero = prob == 0;
            while remaining < threshold && nb_bits > 1 {
                nb_bits -= 1;
                threshold >>= 1;
            }
        }
        if remaining != 1 {
            return Err(err("incomplete FSE probability table"));
        }
        let consumed = bit_pos.div_ceil(8);
        if consumed > input.len() {
            return Err(err("FSE table overran input"));
        }
        Ok((accuracy_log, count, consumed))
    }
}

/// Flat prefix-lookup table for an RFC 8878 canonical Huffman literal tree.
///
/// Each entry packs `(symbol << 8) | nb_bits` into a single `u16`. An uninitialized table has
/// `max_bits == 0`; valid RFC 8878 tables always satisfy `1 <= max_bits <= MAX_HUFF_BITS`.
#[derive(Clone)]
pub(super) struct HuffTable {
    max_bits: u8,
    entries: Vec<u16>,
}

impl HuffTable {
    pub(super) const fn new() -> Self {
        Self { max_bits: 0, entries: Vec::new() }
    }

    pub(super) fn clear(&mut self) {
        self.max_bits = 0;
        self.entries.clear();
    }

    pub(super) fn is_empty(&self) -> bool {
        self.max_bits == 0
    }

    fn build_from_weights(&mut self, weights: &[u8]) -> Result<(), ImageError> {
        if weights.is_empty() || weights.len() > MAX_EXPLICIT_WEIGHTS {
            return Err(err("invalid Huffman weight count"));
        }
        let mut weight_sum = 0u32;
        for &w in weights {
            if w > MAX_HUFF_BITS {
                return Err(err("Huffman weight exceeds 11"));
            }
            if w > 0 {
                weight_sum += 1u32 << (w - 1);
            }
        }
        if weight_sum == 0 {
            return Err(err("empty Huffman table"));
        }
        let next_pow2 = weight_sum.next_power_of_two();
        let last_pow = if next_pow2 == weight_sum { weight_sum } else { next_pow2 - weight_sum };
        if !last_pow.is_power_of_two() {
            return Err(err("non-power-of-two final Huffman weight"));
        }
        let last_weight = (last_pow.trailing_zeros() as u8) + 1;
        let total = weight_sum + last_pow;
        let max_bits = total.trailing_zeros() as u8;
        if max_bits == 0 || max_bits > MAX_HUFF_BITS {
            return Err(err("Huffman max_bits out of range"));
        }
        let mut all_weights = [0u8; MAX_EXPLICIT_WEIGHTS + 1];
        all_weights[..weights.len()].copy_from_slice(weights);
        all_weights[weights.len()] = last_weight;
        let count = weights.len() + 1;
        let mut rank_count = [0usize; 13];
        for &w in &all_weights[..count] {
            rank_count[usize::from(w)] += 1;
        }
        let mut rank_idx = [0usize; 13];
        let mut idx = 0usize;
        for w in 1..=usize::from(max_bits) {
            rank_idx[w] = idx;
            idx += rank_count[w] << (w - 1);
        }
        let size = 1usize << max_bits;
        if idx != size {
            return Err(err("Huffman canonical table size mismatch"));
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

    pub(super) fn read_into(&mut self, input: &[u8]) -> Result<usize, ImageError> {
        let &header = input.first().ok_or_else(|| err("empty Huffman header"))?;
        if header >= 128 {
            let count = usize::from(header - 127);
            let byte_len = count.div_ceil(2);
            let body = input.get(1..1 + byte_len).ok_or_else(|| err("truncated direct Huffman weights"))?;
            let mut weights = [0u8; MAX_EXPLICIT_WEIGHTS];
            for i in 0..count {
                let b = body[i / 2];
                weights[i] = if i & 1 == 0 { b >> 4 } else { b & 0xF };
            }
            self.build_from_weights(&weights[..count])?;
            return Ok(1 + byte_len);
        }
        let comp_len = usize::from(header);
        let body = input.get(1..1 + comp_len).ok_or_else(|| err("truncated FSE Huffman weights"))?;
        let mut fse_buf = [FseEntry::default(); 1 << MAX_FSE_WEIGHT_LOG];
        let (fse_log, used) = FseTable::read_into_slice(body, 12, MAX_FSE_WEIGHT_LOG, &mut fse_buf)?;
        let fse = &fse_buf[..1usize << fse_log];
        let stream = body.get(used..).ok_or_else(|| err("missing FSE weight stream"))?;
        let mut br = RevBitReader::new(stream)?;
        let mut s1 = br.read_bits(fse_log)? as usize;
        let mut s2 = br.read_bits(fse_log)? as usize;
        let mut weights = [0u8; MAX_EXPLICIT_WEIGHTS];
        let mut len = 0usize;
        loop {
            let e1 = *fse.get(s1).ok_or_else(|| err("FSE weight state out of bounds"))?;
            if len >= MAX_EXPLICIT_WEIGHTS {
                return Err(err("too many Huffman weights"));
            }
            weights[len] = e1.symbol;
            len += 1;
            if br.remaining() < usize::from(e1.nb_bits) {
                let e2 = *fse.get(s2).ok_or_else(|| err("FSE weight state out of bounds"))?;
                if len >= MAX_EXPLICIT_WEIGHTS {
                    return Err(err("too many Huffman weights"));
                }
                weights[len] = e2.symbol;
                len += 1;
                break;
            }
            s1 = usize::from(e1.baseline) + br.read_bits(e1.nb_bits)? as usize;

            let e2 = *fse.get(s2).ok_or_else(|| err("FSE weight state out of bounds"))?;
            if len >= MAX_EXPLICIT_WEIGHTS {
                return Err(err("too many Huffman weights"));
            }
            weights[len] = e2.symbol;
            len += 1;
            if br.remaining() < usize::from(e2.nb_bits) {
                let e1_last = *fse.get(s1).ok_or_else(|| err("FSE weight state out of bounds"))?;
                if len >= MAX_EXPLICIT_WEIGHTS {
                    return Err(err("too many Huffman weights"));
                }
                weights[len] = e1_last.symbol;
                len += 1;
                break;
            }
            s2 = usize::from(e2.baseline) + br.read_bits(e2.nb_bits)? as usize;
        }
        self.build_from_weights(&weights[..len])?;
        Ok(1 + comp_len)
    }

    fn decode_into_slice(&self, br: &mut RevBitReader<'_>, dst: &mut [u8]) -> Result<(), ImageError> {
        let mb = self.max_bits;
        if mb == 0 {
            return Err(err("treeless literals without previous Huffman table"));
        }
        let entries = self.entries.as_slice();
        let mut decoded = 0usize;
        while decoded < dst.len() && br.can_fast_refill() {
            br.refill_fast();
            let entry = entries[br.peek_buffered(mb) as usize];
            br.consume_buffered(entry as u8);
            dst[decoded] = (entry >> 8) as u8;
            decoded += 1;
        }
        while !br.is_empty() {
            if decoded >= dst.len() {
                return Err(err("Huffman stream exceeded regenerated size"));
            }
            let entry = entries[br.peek_padded(mb) as usize];
            let nb = entry as u8;
            if nb == 0 || br.consume(nb).is_err() {
                return Err(err("invalid Huffman code"));
            }
            dst[decoded] = (entry >> 8) as u8;
            decoded += 1;
        }
        if decoded != dst.len() {
            return Err(err("Huffman stream size mismatch"));
        }
        Ok(())
    }

    pub(super) fn decode_stream(&self, stream: &[u8], out: &mut Vec<u8>, expected: usize) -> Result<(), ImageError> {
        if self.max_bits == 0 {
            return Err(err("treeless literals without previous Huffman table"));
        }
        let mut br = RevBitReader::new(stream)?;
        let base = out.len();
        out.resize(base + expected, 0);
        self.decode_into_slice(&mut br, &mut out[base..base + expected])
    }

    pub(super) fn decode_four_streams(&self, streams: &[u8], out: &mut Vec<u8>, regen: usize) -> Result<(), ImageError> {
        let mb = self.max_bits;
        if mb == 0 {
            return Err(err("treeless literals without previous Huffman table"));
        }
        if streams.len() < 6 {
            return Err(err("truncated 4-stream jump table"));
        }
        let s1 = u16::from_le_bytes([streams[0], streams[1]]) as usize;
        let s2 = u16::from_le_bytes([streams[2], streams[3]]) as usize;
        let s3 = u16::from_le_bytes([streams[4], streams[5]]) as usize;
        let p0 = 6usize;
        let p1 = p0.checked_add(s1).ok_or_else(|| err("jump table overflow"))?;
        let p2 = p1.checked_add(s2).ok_or_else(|| err("jump table overflow"))?;
        let p3 = p2.checked_add(s3).ok_or_else(|| err("jump table overflow"))?;
        if p3 > streams.len() {
            return Err(err("4-stream jump table out of bounds"));
        }
        let chunk = regen.div_ceil(4);
        let last = regen.checked_sub(chunk * 3).ok_or_else(|| err("invalid 4-stream literal length"))?;
        let mut r0 = RevBitReader::new(&streams[p0..p1])?;
        let mut r1 = RevBitReader::new(&streams[p1..p2])?;
        let mut r2 = RevBitReader::new(&streams[p2..p3])?;
        let mut r3 = RevBitReader::new(&streams[p3..])?;
        let base = out.len();
        out.resize(base + regen, 0);
        let (out0, rest) = out[base..base + regen].split_at_mut(chunk);
        let (out1, rest) = rest.split_at_mut(chunk);
        let (out2, out3) = rest.split_at_mut(chunk);
        let entries = self.entries.as_slice();
        let mut i = 0usize;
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
            let e0 = entries[r0.peek_buffered(mb) as usize];
            let e1 = entries[r1.peek_buffered(mb) as usize];
            let e2 = entries[r2.peek_buffered(mb) as usize];
            let e3 = entries[r3.peek_buffered(mb) as usize];
            r0.consume_buffered(e0 as u8);
            r1.consume_buffered(e1 as u8);
            r2.consume_buffered(e2 as u8);
            r3.consume_buffered(e3 as u8);
            out0[i] = (e0 >> 8) as u8;
            out1[i] = (e1 >> 8) as u8;
            out2[i] = (e2 >> 8) as u8;
            out3[i] = (e3 >> 8) as u8;
            i += 1;
        }
        self.decode_into_slice(&mut r0, &mut out0[i..])?;
        self.decode_into_slice(&mut r1, &mut out1[i..])?;
        self.decode_into_slice(&mut r2, &mut out2[i..])?;
        self.decode_into_slice(&mut r3, &mut out3[i..])
    }
}

/// Reads an RFC 8878 backwards-encoded bitstream starting just below the highest `1` sentinel bit
/// of the final byte, backed by an MSB-aligned 64-bit buffer.
pub(super) struct RevBitReader<'a> {
    data: &'a [u8],
    /// Exclusive upper index of unread bytes in `data` not yet loaded into `buf`.
    byte_pos: usize,
    /// Buffered unread bits aligned to the MSB (`64 - bits..64`); lower bits are zero.
    buf: u64,
    /// Number of valid unread bits currently in `buf` (`0..=64`).
    bits: u32,
}

impl<'a> RevBitReader<'a> {
    pub(super) fn new(data: &'a [u8]) -> Result<Self, ImageError> {
        let &last = data.last().ok_or_else(|| err("empty backwards bitstream"))?;
        if last == 0 {
            return Err(err("backwards bitstream missing sentinel bit"));
        }
        let sentinel = 7 - last.leading_zeros();
        let buf = if sentinel == 0 { 0 } else { u64::from(last) << (64 - sentinel) };
        let mut reader = Self { data, byte_pos: data.len() - 1, buf, bits: sentinel };
        reader.refill();
        Ok(reader)
    }

    #[inline(always)]
    fn remaining(&self) -> usize {
        self.byte_pos.saturating_mul(8).saturating_add(self.bits as usize)
    }

    #[inline(always)]
    pub(super) fn is_empty(&self) -> bool {
        self.byte_pos == 0 && self.bits == 0
    }

    #[inline(always)]
    fn can_fast_refill(&self) -> bool {
        self.byte_pos >= 8
    }

    #[inline(always)]
    fn refill_fast(&mut self) {
        if self.bits <= 32 {
            self.refill_8();
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn refill_8(&mut self) {
        let chunk = &self.data[self.byte_pos - 8..self.byte_pos];
        let raw = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        let take = (64 - self.bits) >> 3;
        let added = take << 3;
        self.buf |= (raw >> (64 - added)) << (64 - self.bits - added);
        self.byte_pos -= take as usize;
        self.bits += added;
    }

    #[inline(never)]
    fn refill_slow(&mut self) {
        while self.bits <= 56 && self.byte_pos > 0 {
            self.byte_pos -= 1;
            self.bits += 8;
            self.buf |= u64::from(self.data[self.byte_pos]) << (64 - self.bits);
        }
    }

    #[inline(always)]
    fn refill(&mut self) {
        if self.bits <= 32 {
            if self.byte_pos >= 8 {
                self.refill_8();
            } else {
                self.refill_slow();
            }
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    pub(super) fn read_bits(&mut self, n: u8) -> Result<u32, ImageError> {
        if n == 0 {
            return Ok(0);
        }
        let n_u32 = u32::from(n);
        if n_u32 > 32 {
            return Err(err("bitstream underflow"));
        }
        if self.bits < n_u32 {
            self.refill();
            if self.bits < n_u32 {
                return Err(err("bitstream underflow"));
            }
        }
        let val = (self.buf >> (64 - n_u32)) as u32;
        self.buf <<= n_u32;
        self.bits -= n_u32;
        Ok(val)
    }

    #[inline(always)]
    fn peek_buffered(&self, n: u8) -> u32 {
        (self.buf >> (64 - u32::from(n))) as u32
    }

    #[inline(always)]
    fn peek_padded(&mut self, n: u8) -> u32 {
        let n_u32 = u32::from(n);
        if self.bits < n_u32 {
            self.refill();
        }
        (self.buf >> (64 - n_u32)) as u32
    }

    #[inline(always)]
    fn consume_buffered(&mut self, n: u8) {
        let n_u32 = u32::from(n);
        self.buf <<= n_u32;
        self.bits -= n_u32;
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn consume(&mut self, n: u8) -> Result<(), ImageError> {
        if n == 0 {
            return Ok(());
        }
        let n_u32 = u32::from(n);
        if n_u32 > 32 {
            return Err(err("bitstream underflow"));
        }
        if n_u32 > self.bits {
            self.refill();
            if n_u32 > self.bits {
                return Err(err("bitstream underflow"));
            }
        }
        self.buf <<= n_u32;
        self.bits -= n_u32;
        Ok(())
    }
}
