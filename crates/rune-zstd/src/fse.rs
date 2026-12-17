//! Finite State Entropy (FSE / tANS) tables, RFC 8878 Appendix A predefined distributions,
//! sequence code tables, and reverse bitstream reader/writer.

use alloc::vec;
use alloc::vec::Vec;

use crate::error::{ZstdError, try_vec_elem};

/// Maximum FSE accuracy log permitted in RFC 8878 Zstandard streams.
pub(crate) const MAX_FSE_LOG: u8 = 9;
pub(crate) const PREDEF_LL_LOG: u8 = 6;
pub(crate) const PREDEF_OF_LOG: u8 = 5;
pub(crate) const PREDEF_ML_LOG: u8 = 6;
pub(crate) const MAX_LL_SYM: usize = 35;
pub(crate) const MAX_OF_SYM: usize = 31;
pub(crate) const MAX_ML_SYM: usize = 52;
pub(crate) const MAX_LL_LOG: u8 = 9;
pub(crate) const MAX_OF_LOG: u8 = 8;
pub(crate) const MAX_ML_LOG: u8 = 9;

/// RFC 8878 section 3.1.1.3.2.2.1 predefined literal-length distribution (accuracy log 6, sum 64).
pub(crate) const PREDEF_LL: [i16; 36] = [
    4, 3, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 1, 1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 2, 3, 2, 1, 1, 1, 1, 1,
    -1, -1, -1, -1,
];

/// RFC 8878 section 3.1.1.3.2.2.2 predefined offset-code distribution (accuracy log 5, sum 32).
pub(crate) const PREDEF_OF: [i16; 29] = [
    1, 1, 1, 1, 1, 1, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1,
];

/// RFC 8878 section 3.1.1.3.2.2.3 predefined match-length distribution (accuracy log 6, sum 64).
pub(crate) const PREDEF_ML: [i16; 53] = [
    1, 4, 3, 2, 2, 2, 2, 2, 2, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, 1, -1, -1, -1, -1, -1, -1, -1,
];

/// RFC 8878 Appendix A.1 literal-length baselines (`0..=65536`).
pub(crate) const LL_BASE: [u32; 36] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28, 32, 40, 48, 64,
    128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536,
];

/// RFC 8878 Appendix A.1 literal-length extra bit counts (`0..=16`).
pub(crate) const LL_BITS: [u8; 36] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11,
    12, 13, 14, 15, 16,
];

/// RFC 8878 Appendix A.2 match-length baselines (`3..=65539`).
pub(crate) const ML_BASE: [u32; 53] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27,
    28, 29, 30, 31, 32, 33, 34, 35, 37, 39, 41, 43, 47, 51, 59, 67, 83, 99, 131, 259, 515, 1027,
    2051, 4099, 8195, 16387, 32771, 65539,
];

/// RFC 8878 Appendix A.2 match-length extra bit counts (`0..=16`).
pub(crate) const ML_BITS: [u8; 53] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
    1, 1, 1, 1, 2, 2, 3, 3, 4, 4, 5, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
];

/// Maps a literal length (`0..=131_071`) to `(code, extra_value, extra_bits)`.
#[inline]
pub(crate) fn ll_code_and_extra(len: usize) -> (u8, u32, u8) {
    let v = len as u32;
    let code = LL_BASE.partition_point(|&b| b <= v).saturating_sub(1);
    (code as u8, v - LL_BASE[code], LL_BITS[code])
}

/// Maps a match length (`3..=131_074`) to `(code, extra_value, extra_bits)`.
#[inline]
pub(crate) fn ml_code_and_extra(len: usize) -> (u8, u32, u8) {
    let v = len as u32;
    let code = ML_BASE.partition_point(|&b| b <= v).saturating_sub(1);
    (code as u8, v - ML_BASE[code], ML_BITS[code])
}

/// Maps an encoded offset value (`>= 1`) to `(code, extra_value, extra_bits)`.
#[inline]
pub(crate) fn of_code_and_extra(of_val: usize) -> (u8, u32, u8) {
    let code = (usize::BITS - 1 - of_val.leading_zeros()) as u8;
    let extra = (of_val - (1usize << code)) as u32;
    (code, extra, code)
}

/// Single state entry in an FSE decoding table.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FseEntry {
    pub(crate) symbol: u8,
    pub(crate) nb_bits: u8,
    pub(crate) baseline: u16,
}

/// Spreads symbols across `1 << accuracy_log` slots using the RFC 8878 section 4.1.2 permutation.
fn spread_symbols(probs: &[i16], accuracy_log: u8) -> Result<Vec<u8>, ZstdError> {
    if accuracy_log > MAX_FSE_LOG || probs.len() > 256 {
        return Err(ZstdError::InvalidFseTable);
    }
    let size = 1usize << accuracy_log;
    let mask = size - 1;
    let step = (size >> 1) + (size >> 3) + 3;
    let mut symbols = try_vec_elem(0u8, size)?;
    let mut high = size;
    let mut total = 0usize;
    for (sym, &p) in probs.iter().enumerate() {
        if p == -1 {
            if high == 0 {
                return Err(ZstdError::InvalidFseTable);
            }
            high -= 1;
            symbols[high] = sym as u8;
            total += 1;
        } else if p > 0 {
            total = total.saturating_add(p as usize);
        } else if p < -1 {
            return Err(ZstdError::InvalidFseTable);
        }
    }
    if total != size {
        return Err(ZstdError::InvalidFseTable);
    }
    let mut pos = 0usize;
    for (sym, &p) in probs.iter().enumerate() {
        if p <= 0 {
            continue;
        }
        for _ in 0..p {
            symbols[pos] = sym as u8;
            pos = (pos + step) & mask;
            while pos >= high {
                pos = (pos + step) & mask;
            }
        }
    }
    if pos != 0 {
        return Err(ZstdError::InvalidFseTable);
    }
    Ok(symbols)
}

/// Decoded FSE state-transition table.
#[derive(Clone, Debug)]
pub(crate) struct FseTable {
    pub(crate) accuracy_log: u8,
    pub(crate) entries: Vec<FseEntry>,
}

impl FseTable {
    /// Builds an FSE decoding table from normalized counts summing (with `-1` as `1`) to
    /// `1 << accuracy_log`.
    pub(crate) fn from_probs(probs: &[i16], accuracy_log: u8) -> Result<Self, ZstdError> {
        let size = 1usize << accuracy_log.min(MAX_FSE_LOG);
        let symbols = spread_symbols(probs, accuracy_log)?;
        let mut next_state = [0u16; 256];
        for (sym, &p) in probs.iter().enumerate() {
            if p == -1 {
                next_state[sym] = 1;
            } else if p > 0 {
                next_state[sym] = p as u16;
            }
        }
        let mut entries = try_vec_elem(FseEntry::default(), size)?;
        for (slot, &sym) in entries.iter_mut().zip(symbols.iter()) {
            let state = usize::from(next_state[usize::from(sym)]);
            if state == 0 {
                return Err(ZstdError::InvalidFseTable);
            }
            next_state[usize::from(sym)] = (state + 1) as u16;
            let high_bit = (usize::BITS - 1 - state.leading_zeros()) as u8;
            let nb_bits = accuracy_log.saturating_sub(high_bit);
            let baseline = ((state << nb_bits) - size) as u16;
            *slot = FseEntry {
                symbol: sym,
                nb_bits,
                baseline,
            };
        }
        Ok(Self {
            accuracy_log,
            entries,
        })
    }

    /// Reads an RFC 8878 section 4.1.1 FSE normalized-count header and returns the decoded table
    /// alongside the byte count consumed (rounded up to a full byte).
    pub(crate) fn read(
        input: &[u8],
        max_symbol: usize,
        max_log: u8,
    ) -> Result<(Self, usize), ZstdError> {
        let total_bits = input.len().saturating_mul(8);
        let peek = |bp: usize, n: u8| -> u32 {
            if n == 0 {
                return 0;
            }
            let byte = bp / 8;
            let shift = bp % 8;
            let mut v = 0u64;
            let take = input.len().saturating_sub(byte).min(4);
            for i in 0..take {
                v |= u64::from(input[byte + i]) << (i * 8);
            }
            ((v >> shift) & ((1u64 << n) - 1)) as u32
        };
        if total_bits < 4 {
            return Err(ZstdError::InvalidFseTable);
        }
        let mut bit_pos = 0usize;
        let accuracy_log = (peek(bit_pos, 4) as u8) + 5;
        bit_pos += 4;
        if accuracy_log > max_log || accuracy_log > MAX_FSE_LOG || max_symbol >= 256 {
            return Err(ZstdError::InvalidFseTable);
        }
        let mut remaining = (1i32 << accuracy_log) + 1;
        let mut threshold = 1i32 << accuracy_log;
        let mut nb_bits = accuracy_log + 1;
        let mut probs = [0i16; 256];
        let mut count = 0usize;
        let mut prev_zero = false;
        while remaining > 1 && count <= max_symbol {
            if prev_zero {
                loop {
                    if bit_pos + 2 > total_bits {
                        return Err(ZstdError::InvalidFseTable);
                    }
                    let rep = peek(bit_pos, 2) as usize;
                    bit_pos += 2;
                    for _ in 0..rep {
                        if count > max_symbol {
                            return Err(ZstdError::InvalidFseTable);
                        }
                        probs[count] = 0;
                        count += 1;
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
                bit_pos += usize::from(nb_bits - 1);
                low
            } else {
                let full = peek(bit_pos, nb_bits) as i32;
                bit_pos += usize::from(nb_bits);
                if full >= threshold {
                    full - small
                } else {
                    full
                }
            };
            if bit_pos > total_bits {
                return Err(ZstdError::InvalidFseTable);
            }
            let prob = value - 1;
            remaining -= if prob == -1 { 1 } else { prob };
            if remaining < 1 {
                return Err(ZstdError::InvalidFseTable);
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
            return Err(ZstdError::InvalidFseTable);
        }
        let consumed = bit_pos.div_ceil(8);
        if consumed > input.len() {
            return Err(ZstdError::InvalidFseTable);
        }
        Ok((Self::from_probs(&probs[..count], accuracy_log)?, consumed))
    }
}

/// Cached predefined decoding tables for LL, OF, and ML sequence codes.
#[derive(Clone, Debug)]
pub(crate) struct PredefDecTables {
    pub(crate) ll: FseTable,
    pub(crate) of: FseTable,
    pub(crate) ml: FseTable,
}

impl PredefDecTables {
    pub(crate) fn new() -> Result<Self, ZstdError> {
        Ok(Self {
            ll: FseTable::from_probs(&PREDEF_LL, PREDEF_LL_LOG)?,
            of: FseTable::from_probs(&PREDEF_OF, PREDEF_OF_LOG)?,
            ml: FseTable::from_probs(&PREDEF_ML, PREDEF_ML_LOG)?,
        })
    }
}

#[derive(Clone, Copy, Debug, Default)]
struct FseEncSym {
    cumul: u16,
    norm: u16,
    max_bits_out: u8,
    min_state_plus: u16,
}

/// Exact inverse of [`FseTable`] for O(1) tANS encoding of predefined distributions.
#[derive(Clone, Debug)]
pub(crate) struct FseEncTable {
    pub(crate) accuracy_log: u8,
    size: usize,
    syms: Vec<FseEncSym>,
    state_table: Vec<u16>,
}

impl FseEncTable {
    /// Builds an FSE encoding table matching [`FseTable::from_probs`] for `probs`.
    pub(crate) fn from_probs(probs: &[i16], accuracy_log: u8) -> Result<Self, ZstdError> {
        let size = 1usize << accuracy_log.min(MAX_FSE_LOG);
        let symbols = spread_symbols(probs, accuracy_log)?;
        let mut syms = vec![FseEncSym::default(); probs.len()];
        let mut cursor = vec![0usize; probs.len()];
        let mut cumul = 0u16;
        for (sym, &p) in probs.iter().enumerate() {
            if p == 0 {
                continue;
            }
            let norm = if p == -1 { 1u16 } else { p as u16 };
            let high_bit = (u16::BITS - 1 - norm.leading_zeros()) as u8;
            let max_bits_out = accuracy_log - high_bit;
            syms[sym] = FseEncSym {
                cumul,
                norm,
                max_bits_out,
                min_state_plus: norm << max_bits_out,
            };
            cursor[sym] = usize::from(cumul);
            cumul += norm;
        }
        let mut state_table = vec![0u16; size];
        for (table_idx, &sym) in symbols.iter().enumerate() {
            let s = usize::from(sym);
            state_table[cursor[s]] = table_idx as u16;
            cursor[s] += 1;
        }
        Ok(Self {
            accuracy_log,
            size,
            syms,
            state_table,
        })
    }

    /// Returns a valid terminal decoding-table state that emits `sym`.
    #[inline]
    pub(crate) fn init_state(&self, sym: u8) -> u16 {
        self.state_table[usize::from(self.syms[usize::from(sym)].cumul)]
    }

    /// Transitions backward from desired successor `state` through `sym`, returning
    /// `(predecessor_state, bits_to_write, bit_count)`.
    #[inline]
    pub(crate) fn encode(&self, state: u16, sym: u8) -> (u16, u32, u8) {
        let info = self.syms[usize::from(sym)];
        let shifted = usize::from(state) + self.size;
        let nb_bits = if shifted < usize::from(info.min_state_plus) {
            info.max_bits_out - 1
        } else {
            info.max_bits_out
        };
        let u = shifted >> nb_bits;
        let bits = (shifted & ((1usize << nb_bits) - 1)) as u32;
        let prev = self.state_table[usize::from(info.cumul) + (u - usize::from(info.norm))];
        (prev, bits, nb_bits)
    }
}

/// Cached predefined encoding tables for LL, OF, and ML sequence codes.
#[derive(Clone, Debug)]
pub(crate) struct PredefEncTables {
    pub(crate) ll: FseEncTable,
    pub(crate) of: FseEncTable,
    pub(crate) ml: FseEncTable,
}

impl PredefEncTables {
    pub(crate) fn new() -> Self {
        Self {
            ll: FseEncTable::from_probs(&PREDEF_LL, PREDEF_LL_LOG)
                .expect("predefined LL FSE table is valid"),
            of: FseEncTable::from_probs(&PREDEF_OF, PREDEF_OF_LOG)
                .expect("predefined OF FSE table is valid"),
            ml: FseEncTable::from_probs(&PREDEF_ML, PREDEF_ML_LOG)
                .expect("predefined ML FSE table is valid"),
        }
    }
}

/// Reads an RFC 8878 backwards-encoded bitstream starting just below the highest `1` sentinel bit
/// of the final byte.
pub(crate) struct RevBitReader<'a> {
    data: &'a [u8],
    bit_pos: usize,
}

impl<'a> RevBitReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Result<Self, ZstdError> {
        let Some(&last) = data.last() else {
            return Err(ZstdError::MalformedBitstream);
        };
        if last == 0 {
            return Err(ZstdError::MalformedBitstream);
        }
        let sentinel = 7 - last.leading_zeros() as usize;
        Ok(Self {
            data,
            bit_pos: (data.len() - 1) * 8 + sentinel,
        })
    }

    #[inline]
    pub(crate) fn remaining(&self) -> usize {
        self.bit_pos
    }

    #[inline]
    pub(crate) fn read_bits(&mut self, n: u8) -> Result<u32, ZstdError> {
        let n_usize = usize::from(n);
        if n_usize == 0 {
            return Ok(0);
        }
        if n_usize > self.bit_pos {
            return Err(ZstdError::MalformedBitstream);
        }
        let lo = self.bit_pos - n_usize;
        self.bit_pos = lo;
        Ok(self.extract(lo, n))
    }

    #[inline]
    pub(crate) fn peek_padded(&self, n: u8) -> u32 {
        let n_usize = usize::from(n);
        if self.bit_pos >= n_usize {
            self.extract(self.bit_pos - n_usize, n)
        } else {
            let rem = self.bit_pos as u8;
            let v = if rem == 0 { 0 } else { self.extract(0, rem) };
            v << (n - rem)
        }
    }

    #[inline]
    pub(crate) fn consume(&mut self, n: u8) {
        self.bit_pos -= usize::from(n);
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

/// Appends bits LSB-first for subsequent reverse reading by [`RevBitReader`], terminating with the
/// mandatory sentinel `1` bit in [`Self::finish`].
pub(crate) struct RevBitWriter<'a> {
    out: &'a mut Vec<u8>,
    acc: u64,
    bits: u32,
}

impl<'a> RevBitWriter<'a> {
    #[inline]
    pub(crate) fn new(out: &'a mut Vec<u8>) -> Self {
        Self {
            out,
            acc: 0,
            bits: 0,
        }
    }

    /// Writes the lowest `n` (`0..=32`) bits of `value`.
    #[inline]
    pub(crate) fn write_bits(&mut self, value: u32, n: u8) {
        if n == 0 {
            return;
        }
        let mask = (1u64 << n) - 1;
        self.acc |= (u64::from(value) & mask) << self.bits;
        self.bits += u32::from(n);
        while self.bits >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.bits -= 8;
        }
    }

    /// Emits the terminating sentinel `1` bit and flushes the final partial byte if non-empty.
    #[inline]
    pub(crate) fn finish(mut self) {
        self.write_bits(1, 1);
        if self.bits > 0 {
            self.out.push(self.acc as u8);
        }
    }
}
