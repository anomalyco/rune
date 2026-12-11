//! FSE, Huffman, and backwards-bitstream decoders for RFC 8878 Zstandard frames.

use crate::ImageError;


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

pub(super) const LL_BASE: [u32; 36] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28, 32, 40, 48, 64,
    128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536,
];
pub(super) const LL_BITS: [u8; 36] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11,
    12, 13, 14, 15, 16,
];

pub(super) const ML_BASE: [u32; 53] = [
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

#[derive(Clone, Copy)]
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
    pub(super) fn rle(symbol: u8) -> Self {
        Self { accuracy_log: 0, entries: vec![FseEntry { symbol, nb_bits: 0, baseline: 0 }] }
    }

    pub(super) fn from_probs(probs: &[i16], accuracy_log: u8) -> Result<Self, ImageError> {
        let size = 1usize << accuracy_log;
        let mask = size - 1;
        let step = (size >> 1) + (size >> 3) + 3;
        let mut symbols = vec![0u8; size];
        let mut next_state = vec![0u16; probs.len()];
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
        let mut entries = Vec::with_capacity(size);
        for &sym in &symbols {
            let state = next_state[sym as usize] as usize;
            if state == 0 {
                return Err(err("corrupt FSE symbol state"));
            }
            next_state[sym as usize] = (state + 1) as u16;
            let high_bit = (usize::BITS - 1 - state.leading_zeros()) as u8;
            let nb_bits = accuracy_log.saturating_sub(high_bit);
            let baseline = ((state << nb_bits).wrapping_sub(size)) as u16;
            entries.push(FseEntry { symbol: sym, nb_bits, baseline });
        }
        Ok(Self { accuracy_log, entries })
    }

    pub(super) fn read(input: &[u8], max_symbol: usize, max_log: u8) -> Result<(Self, usize), ImageError> {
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
        if accuracy_log > max_log {
            return Err(err("FSE accuracy log out of range"));
        }
        let mut remaining = (1i32 << accuracy_log) + 1;
        let mut threshold = 1i32 << accuracy_log;
        let mut nb_bits = accuracy_log + 1;
        let mut probs = Vec::with_capacity(max_symbol + 1);
        let mut prev_zero = false;
        while remaining > 1 && probs.len() <= max_symbol {
            if prev_zero {
                loop {
                    if bit_pos + 2 > total_bits {
                        return Err(err("truncated FSE zero repeat"));
                    }
                    let rep = peek(bit_pos, 2) as usize;
                    bit_pos += 2;
                    for _ in 0..rep {
                        if probs.len() <= max_symbol {
                            probs.push(0);
                        }
                    }
                    if rep < 3 {
                        break;
                    }
                }
                prev_zero = false;
                if probs.len() > max_symbol {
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
            probs.push(prob as i16);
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
        Ok((Self::from_probs(&probs, accuracy_log)?, consumed))
    }
}

#[derive(Clone)]
pub(super) struct HuffTable {
    max_bits: u8,
    symbols: Vec<u8>,
    bits: Vec<u8>,
}

impl HuffTable {
    fn from_weights(weights: &[u8]) -> Result<Self, ImageError> {
        if weights.is_empty() || weights.len() > 255 {
            return Err(err("invalid Huffman weight count"));
        }
        let mut weight_sum = 0u32;
        for &w in weights {
            if w > 11 {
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
        if max_bits == 0 || max_bits > 11 {
            return Err(err("Huffman max_bits out of range"));
        }
        let mut all_weights = Vec::with_capacity(weights.len() + 1);
        all_weights.extend_from_slice(weights);
        all_weights.push(last_weight);
        let mut rank_count = [0usize; 13];
        for &w in &all_weights {
            rank_count[w as usize] += 1;
        }
        let mut rank_idx = [0usize; 13];
        let mut idx = 0usize;
        for w in 1..=max_bits as usize {
            rank_idx[w] = idx;
            idx += rank_count[w] << (w - 1);
        }
        let size = 1usize << max_bits;
        if idx != size {
            return Err(err("Huffman canonical table size mismatch"));
        }
        let mut symbols = vec![0u8; size];
        let mut bits = vec![0u8; size];
        for (sym, &w) in all_weights.iter().enumerate() {
            if w == 0 {
                continue;
            }
            let len = 1usize << (w - 1);
            let nb = max_bits + 1 - w;
            let start = rank_idx[w as usize];
            symbols[start..start + len].fill(sym as u8);
            bits[start..start + len].fill(nb);
            rank_idx[w as usize] = start + len;
        }
        Ok(Self { max_bits, symbols, bits })
    }

    pub(super) fn read(input: &[u8]) -> Result<(Self, usize), ImageError> {
        let &header = input.first().ok_or_else(|| err("empty Huffman header"))?;
        if header >= 128 {
            let count = (header - 127) as usize;
            let byte_len = count.div_ceil(2);
            let body = input.get(1..1 + byte_len).ok_or_else(|| err("truncated direct Huffman weights"))?;
            let mut weights = Vec::with_capacity(count);
            for i in 0..count {
                let b = body[i / 2];
                weights.push(if i % 2 == 0 { b >> 4 } else { b & 0xF });
            }
            return Ok((Self::from_weights(&weights)?, 1 + byte_len));
        }
        let comp_len = header as usize;
        let body = input.get(1..1 + comp_len).ok_or_else(|| err("truncated FSE Huffman weights"))?;
        let (fse, used) = FseTable::read(body, 12, 6)?;
        let stream = body.get(used..).ok_or_else(|| err("missing FSE weight stream"))?;
        let mut br = RevBitReader::new(stream)?;
        let mut s1 = br.read_bits(fse.accuracy_log)? as usize;
        let mut s2 = br.read_bits(fse.accuracy_log)? as usize;
        let mut weights = Vec::with_capacity(255);
        loop {
            let e1 = *fse.entries.get(s1).ok_or_else(|| err("FSE weight state out of bounds"))?;
            weights.push(e1.symbol);
            if br.remaining() < e1.nb_bits as usize {
                let e2 = *fse.entries.get(s2).ok_or_else(|| err("FSE weight state out of bounds"))?;
                weights.push(e2.symbol);
                break;
            }
            s1 = e1.baseline as usize + br.read_bits(e1.nb_bits)? as usize;

            let e2 = *fse.entries.get(s2).ok_or_else(|| err("FSE weight state out of bounds"))?;
            weights.push(e2.symbol);
            if br.remaining() < e2.nb_bits as usize {
                let e1_last = *fse.entries.get(s1).ok_or_else(|| err("FSE weight state out of bounds"))?;
                weights.push(e1_last.symbol);
                break;
            }
            s2 = e2.baseline as usize + br.read_bits(e2.nb_bits)? as usize;
            if weights.len() > 255 {
                return Err(err("too many Huffman weights"));
            }
        }
        Ok((Self::from_weights(&weights)?, 1 + comp_len))
    }

    pub(super) fn decode_stream(&self, stream: &[u8], out: &mut Vec<u8>, expected: usize) -> Result<(), ImageError> {
        let mut br = RevBitReader::new(stream)?;
        let start_len = out.len();
        let mb = self.max_bits;
        while br.remaining() > 0 {
            if out.len() - start_len >= expected {
                return Err(err("Huffman stream exceeded regenerated size"));
            }
            let idx = br.peek_padded(mb) as usize;
            let nb = self.bits[idx];
            if nb == 0 || (nb as usize) > br.remaining() {
                return Err(err("invalid Huffman code"));
            }
            br.consume(nb);
            out.push(self.symbols[idx]);
        }
        if out.len() - start_len != expected {
            return Err(err("Huffman stream size mismatch"));
        }
        Ok(())
    }
}

pub(super) struct RevBitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> RevBitReader<'a> {
    pub(super) fn new(data: &'a [u8]) -> Result<Self, ImageError> {
        let &last = data.last().ok_or_else(|| err("empty backwards bitstream"))?;
        if last == 0 {
            return Err(err("backwards bitstream missing sentinel bit"));
        }
        let sentinel = 7 - last.leading_zeros() as usize;
        Ok(Self { data, bit_pos: (data.len() - 1) * 8 + sentinel })
    }

    #[inline]
    pub(super) fn remaining(&self) -> usize {
        self.bit_pos
    }

    #[inline]
    pub(super) fn read_bits(&mut self, n: u8) -> Result<u32, ImageError> {
        let n_usize = n as usize;
        if n_usize == 0 {
            return Ok(0);
        }
        if n_usize > self.bit_pos {
            return Err(err("bitstream underflow"));
        }
        let lo = self.bit_pos - n_usize;
        self.bit_pos = lo;
        Ok(self.extract(lo, n))
    }

    #[inline]
    fn peek_padded(&self, n: u8) -> u32 {
        let n_usize = n as usize;
        if self.bit_pos >= n_usize {
            self.extract(self.bit_pos - n_usize, n)
        } else {
            let rem = self.bit_pos as u8;
            let v = if rem == 0 { 0 } else { self.extract(0, rem) };
            v << (n - rem)
        }
    }

    #[inline]
    fn consume(&mut self, n: u8) {
        self.bit_pos -= n as usize;
    }

    #[inline]
    fn extract(&self, lo: usize, n: u8) -> u32 {
        let byte = lo / 8;
        let shift = lo % 8;
        let mut v = 0u64;
        let take = (self.data.len() - byte).min(8);
        for i in 0..take {
            v |= u64::from(self.data[byte + i]) << (i * 8);
        }
        ((v >> shift) & ((1u64 << n) - 1)) as u32
    }
}
