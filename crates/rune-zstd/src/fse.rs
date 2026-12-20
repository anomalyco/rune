//! Finite State Entropy (FSE / tANS) tables, RFC 8878 Appendix A predefined distributions,
//! sequence code tables, and reverse bitstream reader/writer.

use alloc::vec;
use alloc::vec::Vec;

use crate::error::{ZstdError, try_vec_elem};

/// Maximum FSE accuracy log permitted in RFC 8878 Zstandard streams.
pub(crate) const MAX_FSE_LOG: u8 = 9;
const MAX_FSE_SIZE: usize = 1 << MAX_FSE_LOG;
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
pub(crate) static LL_BASE: [u32; 36] = [
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 18, 20, 22, 24, 28, 32, 40, 48, 64,
    128, 256, 512, 1024, 2048, 4096, 8192, 16384, 32768, 65536,
];

/// RFC 8878 Appendix A.1 literal-length extra bit counts (`0..=16`).
pub(crate) const LL_BITS: [u8; 36] = [
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 3, 3, 4, 6, 7, 8, 9, 10, 11,
    12, 13, 14, 15, 16,
];

/// RFC 8878 Appendix A.2 match-length baselines (`3..=65539`).
pub(crate) static ML_BASE: [u32; 53] = [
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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct FseEntry {
    pub(crate) symbol: u8,
    pub(crate) nb_bits: u8,
    pub(crate) baseline: u16,
}

const EMPTY_FSE_ENTRY: FseEntry = FseEntry {
    symbol: 0,
    nb_bits: 0,
    baseline: 0,
};

/// Spreads symbols across `1 << accuracy_log` slots of `symbols` using the RFC 8878 section 4.1.2
/// permutation, returning the populated slot count without heap allocation.
fn spread_symbols(
    probs: &[i16],
    accuracy_log: u8,
    symbols: &mut [u8; MAX_FSE_SIZE],
) -> Result<usize, ZstdError> {
    if accuracy_log > MAX_FSE_LOG || probs.len() > 256 {
        return Err(ZstdError::InvalidFseTable);
    }
    let size = 1usize << accuracy_log;
    let mask = size - 1;
    let step = (size >> 1) + (size >> 3) + 3;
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
    Ok(size)
}

/// Decoded FSE state-transition table.
#[derive(Clone, Debug)]
pub(crate) struct FseTable {
    pub(crate) accuracy_log: u8,
    pub(crate) entries: Vec<FseEntry>,
}

impl FseTable {
    fn fill_from_probs(
        probs: &[i16],
        accuracy_log: u8,
        out: &mut [FseEntry],
    ) -> Result<(), ZstdError> {
        let mut symbols = [0u8; MAX_FSE_SIZE];
        let size = spread_symbols(probs, accuracy_log, &mut symbols)?;
        if out.len() < size {
            return Err(ZstdError::InvalidFseTable);
        }
        let mut next_state = [0u16; 256];
        for (sym, &p) in probs.iter().enumerate() {
            if p == -1 {
                next_state[sym] = 1;
            } else if p > 0 {
                next_state[sym] = p as u16;
            }
        }
        for (slot, &sym) in out[..size].iter_mut().zip(symbols[..size].iter()) {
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
        Ok(())
    }

    /// Builds an FSE decoding table from normalized counts summing (with `-1` as `1`) to
    /// `1 << accuracy_log`.
    pub(crate) fn from_probs(probs: &[i16], accuracy_log: u8) -> Result<Self, ZstdError> {
        if accuracy_log > MAX_FSE_LOG || probs.len() > 256 {
            return Err(ZstdError::InvalidFseTable);
        }
        let size = 1usize << accuracy_log;
        let mut entries = try_vec_elem(FseEntry::default(), size)?;
        Self::fill_from_probs(probs, accuracy_log, &mut entries)?;
        Ok(Self {
            accuracy_log,
            entries,
        })
    }

    /// Reads an RFC 8878 section 4.1.1 FSE normalized-count header into `out` without allocating,
    /// returning `(accuracy_log, consumed_bytes)`.
    pub(crate) fn read_into(
        input: &[u8],
        max_symbol: usize,
        max_log: u8,
        out: &mut [FseEntry],
    ) -> Result<(u8, usize), ZstdError> {
        let mut probs = [0i16; 256];
        let (accuracy_log, count, consumed) =
            Self::read_probs(input, max_symbol, max_log, &mut probs)?;
        Self::fill_from_probs(&probs[..count], accuracy_log, out)?;
        Ok((accuracy_log, consumed))
    }

    /// Reads an RFC 8878 section 4.1.1 FSE normalized-count header and returns the decoded table
    /// alongside the byte count consumed (rounded up to a full byte).
    pub(crate) fn read(
        input: &[u8],
        max_symbol: usize,
        max_log: u8,
    ) -> Result<(Self, usize), ZstdError> {
        let mut probs = [0i16; 256];
        let (accuracy_log, count, consumed) =
            Self::read_probs(input, max_symbol, max_log, &mut probs)?;
        Ok((Self::from_probs(&probs[..count], accuracy_log)?, consumed))
    }

    fn read_probs(
        input: &[u8],
        max_symbol: usize,
        max_log: u8,
        probs: &mut [i16; 256],
    ) -> Result<(u8, usize, usize), ZstdError> {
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
        Ok((accuracy_log, count, consumed))
    }
}

const fn build_predef_table<const N: usize>(probs: &[i16], accuracy_log: u8) -> [FseEntry; N] {
    let size = 1usize << accuracy_log;
    assert!(N == size);
    assert!(accuracy_log <= MAX_FSE_LOG);
    assert!(probs.len() <= 256);
    let mask = size - 1;
    let step = (size >> 1) + (size >> 3) + 3;
    let mut symbols = [0u8; N];
    let mut high = size;
    let mut total = 0usize;
    let mut sym = 0usize;
    while sym < probs.len() {
        let p = probs[sym];
        if p == -1 {
            assert!(high > 0);
            high -= 1;
            symbols[high] = sym as u8;
            total += 1;
        } else if p > 0 {
            total += p as usize;
        } else {
            assert!(p == 0);
        }
        sym += 1;
    }
    assert!(total == size);
    let mut pos = 0usize;
    sym = 0;
    while sym < probs.len() {
        let p = probs[sym];
        if p > 0 {
            let mut k = 0i16;
            while k < p {
                symbols[pos] = sym as u8;
                pos = (pos + step) & mask;
                while pos >= high {
                    pos = (pos + step) & mask;
                }
                k += 1;
            }
        }
        sym += 1;
    }
    assert!(pos == 0);

    let mut next_state = [0u16; 256];
    sym = 0;
    while sym < probs.len() {
        let p = probs[sym];
        if p == -1 {
            next_state[sym] = 1;
        } else if p > 0 {
            next_state[sym] = p as u16;
        }
        sym += 1;
    }

    let mut entries = [EMPTY_FSE_ENTRY; N];
    let mut i = 0usize;
    while i < size {
        let s = symbols[i];
        let state = next_state[s as usize] as usize;
        assert!(state != 0);
        next_state[s as usize] = (state + 1) as u16;
        let high_bit = (usize::BITS - 1 - state.leading_zeros()) as u8;
        let nb_bits = accuracy_log.saturating_sub(high_bit);
        let baseline = ((state << nb_bits) - size) as u16;
        entries[i] = FseEntry {
            symbol: s,
            nb_bits,
            baseline,
        };
        i += 1;
    }
    entries
}

static PREDEF_LL_ENTRIES: [FseEntry; 1 << PREDEF_LL_LOG] =
    build_predef_table(&PREDEF_LL, PREDEF_LL_LOG);
static PREDEF_OF_ENTRIES: [FseEntry; 1 << PREDEF_OF_LOG] =
    build_predef_table(&PREDEF_OF, PREDEF_OF_LOG);
static PREDEF_ML_ENTRIES: [FseEntry; 1 << PREDEF_ML_LOG] =
    build_predef_table(&PREDEF_ML, PREDEF_ML_LOG);

/// Compile-time predefined FSE decoding tables for LL, OF, and ML sequence codes (zero heap
/// allocation). Kept as a zero-sized marker in [`crate::DecodeScratch`] so internal callers keep
/// their existing signature.
#[derive(Clone, Copy, Debug)]
pub(crate) struct PredefDecTables;

impl PredefDecTables {
    pub(crate) const LL: &'static [FseEntry] = &PREDEF_LL_ENTRIES;
    pub(crate) const OF: &'static [FseEntry] = &PREDEF_OF_ENTRIES;
    pub(crate) const ML: &'static [FseEntry] = &PREDEF_ML_ENTRIES;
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
        let mut symbols_buf = [0u8; MAX_FSE_SIZE];
        let size = spread_symbols(probs, accuracy_log, &mut symbols_buf)?;
        let symbols = &symbols_buf[..size];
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
/// of the final byte, backed by an MSB-aligned 64-bit buffer.
pub(crate) struct RevBitReader<'a> {
    data: &'a [u8],
    /// Exclusive upper index of unread bytes in `data` not yet loaded into `buf`.
    byte_pos: usize,
    /// Buffered unread bits aligned to the MSB (`64 - bits_in_buf..64`); lower bits are zero.
    buf: u64,
    /// Number of valid unread bits currently in `buf` (`0..=64`).
    bits_in_buf: u32,
}

impl<'a> RevBitReader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Result<Self, ZstdError> {
        let Some(&last) = data.last() else {
            return Err(ZstdError::MalformedBitstream);
        };
        if last == 0 {
            return Err(ZstdError::MalformedBitstream);
        }
        let sentinel = 7 - last.leading_zeros();
        let buf = if sentinel == 0 {
            0
        } else {
            u64::from(last) << (64 - sentinel)
        };
        let mut reader = Self {
            data,
            byte_pos: data.len() - 1,
            buf,
            bits_in_buf: sentinel,
        };
        reader.refill();
        Ok(reader)
    }

    #[inline(always)]
    pub(crate) fn remaining(&self) -> usize {
        self.byte_pos
            .saturating_mul(8)
            .saturating_add(self.bits_in_buf as usize)
    }

    #[inline(always)]
    pub(crate) fn is_empty(&self) -> bool {
        self.byte_pos == 0 && self.bits_in_buf == 0
    }

    #[inline(always)]
    pub(crate) fn can_fast_refill(&self) -> bool {
        self.byte_pos >= 8
    }

    #[inline(always)]
    pub(crate) fn refill_fast(&mut self) {
        if self.bits_in_buf <= 32 {
            self.refill_8();
        }
    }

    #[inline(always)]
    fn refill_8(&mut self) {
        let chunk = &self.data[self.byte_pos - 8..self.byte_pos];
        let raw = u64::from_le_bytes([
            chunk[0], chunk[1], chunk[2], chunk[3], chunk[4], chunk[5], chunk[6], chunk[7],
        ]);
        let take = (64 - self.bits_in_buf) >> 3;
        let added = take << 3;
        self.buf |= (raw >> (64 - added)) << (64 - self.bits_in_buf - added);
        self.byte_pos -= take as usize;
        self.bits_in_buf += added;
    }

    #[inline(never)]
    fn refill_slow(&mut self) {
        while self.bits_in_buf <= 56 && self.byte_pos > 0 {
            self.byte_pos -= 1;
            self.bits_in_buf += 8;
            self.buf |= u64::from(self.data[self.byte_pos]) << (64 - self.bits_in_buf);
        }
    }

    #[inline(always)]
    pub(crate) fn refill(&mut self) {
        if self.bits_in_buf <= 32 {
            if self.byte_pos >= 8 {
                self.refill_8();
            } else {
                self.refill_slow();
            }
        }
    }

    #[inline(always)]
    pub(crate) fn read_bits(&mut self, n: u8) -> Result<u32, ZstdError> {
        if n == 0 {
            return Ok(0);
        }
        let n_u32 = u32::from(n);
        if n_u32 > 32 {
            return Err(ZstdError::MalformedBitstream);
        }
        if self.bits_in_buf < n_u32 {
            self.refill();
            if self.bits_in_buf < n_u32 {
                return Err(ZstdError::MalformedBitstream);
            }
        }
        let val = (self.buf >> (64 - n_u32)) as u32;
        self.buf <<= n_u32;
        self.bits_in_buf -= n_u32;
        Ok(val)
    }

    /// Peeks the next `n` (`0..=32`) bits already guaranteed to be buffered.
    #[inline(always)]
    pub(crate) fn peek_buffered(&self, n: u8) -> u32 {
        if n == 0 {
            return 0;
        }
        (self.buf >> (64 - u32::from(n))) as u32
    }

    /// Peeks the next `n` (`0..=32`) bits, refilling if needed and zero-padding on the right past
    /// end-of-stream.
    #[inline(always)]
    pub(crate) fn peek_padded(&mut self, n: u8) -> u32 {
        if n == 0 {
            return 0;
        }
        let n_u32 = u32::from(n);
        if self.bits_in_buf < n_u32 {
            self.refill();
        }
        (self.buf >> (64 - n_u32)) as u32
    }

    /// Consumes `n` (`0..=32`) bits already guaranteed to be buffered (`n <= self.bits_in_buf`).
    #[inline(always)]
    pub(crate) fn consume_buffered(&mut self, n: u8) {
        let n_u32 = u32::from(n);
        self.buf <<= n_u32;
        self.bits_in_buf -= n_u32;
    }

    /// Consumes `n` (`0..=32`) bits, refilling if needed and rejecting overshoot past end-of-stream.
    #[inline(always)]
    pub(crate) fn consume(&mut self, n: u8) -> Result<(), ZstdError> {
        if n == 0 {
            return Ok(());
        }
        let n_u32 = u32::from(n);
        if n_u32 > 32 {
            return Err(ZstdError::MalformedBitstream);
        }
        if n_u32 > self.bits_in_buf {
            self.refill();
            if n_u32 > self.bits_in_buf {
                return Err(ZstdError::MalformedBitstream);
            }
        }
        self.buf <<= n_u32;
        self.bits_in_buf -= n_u32;
        Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;

    fn extract_ref(data: &[u8], lo: usize, n: u8) -> u32 {
        let byte = lo / 8;
        let shift = lo % 8;
        let mut v = 0u64;
        let take = (data.len() - byte).min(8);
        for i in 0..take {
            v |= u64::from(data[byte + i]) << (i * 8);
        }
        ((v >> shift) & ((1u64 << n) - 1)) as u32
    }

    #[test]
    fn rev_bit_reader_rejects_empty_and_zero_sentinel() {
        let cases: &[&[u8]] = &[&[], &[0x00], &[0xFF, 0x00], &[1, 2, 3, 4, 5, 6, 7, 8, 0]];
        for bad in cases {
            assert_eq!(RevBitReader::new(bad).err(), Some(ZstdError::MalformedBitstream));
        }
    }

    #[test]
    fn rev_bit_reader_all_sentinels_and_refill_boundaries() {
        let widths: [u8; 10] = [0, 1, 2, 5, 8, 11, 16, 24, 31, 32];
        for len in 1..=24usize {
            for shift in 0..8u8 {
                let mut data = vec![0u8; len];
                for (i, b) in data[..len - 1].iter_mut().enumerate() {
                    *b = (i as u8).wrapping_mul(53).wrapping_add(shift.wrapping_mul(17));
                }
                let sentinel = 1u8 << shift;
                data[len - 1] = sentinel | ((len as u8).wrapping_mul(29) & (sentinel - 1));
                let mut br = RevBitReader::new(&data).unwrap();
                let mut pos = (len - 1) * 8 + usize::from(shift);
                assert_eq!(br.remaining(), pos);
                assert_eq!(br.is_empty(), pos == 0);
                assert_eq!(br.peek_padded(0), 0);
                assert_eq!(br.read_bits(0), Ok(0));
                assert_eq!(br.consume(0), Ok(()));
                for &w in widths.iter().cycle().take(48) {
                    let w_usize = usize::from(w);
                    if w_usize == 0 {
                        assert_eq!(br.read_bits(0), Ok(0));
                        continue;
                    }
                    let expected_peek = if pos >= w_usize {
                        extract_ref(&data, pos - w_usize, w)
                    } else if pos == 0 {
                        0
                    } else {
                        extract_ref(&data, 0, pos as u8) << (w - pos as u8)
                    };
                    assert_eq!(br.peek_padded(w), expected_peek);
                    if w_usize <= pos {
                        pos -= w_usize;
                        assert_eq!(br.read_bits(w), Ok(extract_ref(&data, pos, w)));
                    } else {
                        assert_eq!(br.read_bits(w), Err(ZstdError::MalformedBitstream));
                        assert_eq!(br.consume(w), Err(ZstdError::MalformedBitstream));
                    }
                    assert_eq!(br.remaining(), pos);
                }
                while pos > 0 {
                    let step = pos.min(32) as u8;
                    pos -= usize::from(step);
                    assert_eq!(br.read_bits(step), Ok(extract_ref(&data, pos, step)));
                }
                assert!(br.is_empty());
                assert_eq!(br.peek_padded(11), 0);
                assert_eq!(br.read_bits(1), Err(ZstdError::MalformedBitstream));
                assert_eq!(br.consume(1), Err(ZstdError::MalformedBitstream));
            }
        }
    }

    #[test]
    fn predef_dec_tables_and_read_into_match_runtime() {
        assert_eq!(
            PredefDecTables::LL,
            FseTable::from_probs(&PREDEF_LL, PREDEF_LL_LOG)
                .unwrap()
                .entries
                .as_slice()
        );
        assert_eq!(
            PredefDecTables::OF,
            FseTable::from_probs(&PREDEF_OF, PREDEF_OF_LOG)
                .unwrap()
                .entries
                .as_slice()
        );
        assert_eq!(
            PredefDecTables::ML,
            FseTable::from_probs(&PREDEF_ML, PREDEF_ML_LOG)
                .unwrap()
                .entries
                .as_slice()
        );
        let hdr = [0x10u8, 0x3F];
        let (owned, used_owned) = FseTable::read(&hdr, 12, 6).unwrap();
        let mut stack = [FseEntry::default(); 64];
        let (log, used_stack) = FseTable::read_into(&hdr, 12, 6, &mut stack).unwrap();
        assert_eq!(log, owned.accuracy_log);
        assert_eq!(used_stack, used_owned);
        assert_eq!(&stack[..1usize << log], owned.entries.as_slice());
    }
}
