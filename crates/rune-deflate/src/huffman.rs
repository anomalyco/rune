//! Canonical RFC 1951 Huffman decode tables (two-level lookup) and length-limited code builder.

use alloc::vec::Vec;

use crate::error::DeflateError;
use crate::tables::{
    FIXED_DIST_LENGTHS, FIXED_LITLEN_LENGTHS, FIXED_LITLEN_SYMS, MAX_BITS, MAX_CL_SYMS,
    MAX_DIST_SYMS, MAX_LITLEN_SYMS,
};

/// Marks a root lookup entry as a redirect to a second-level overflow subtable.
///
/// Entry encoding (`u32`):
/// - `0`: invalid/unused slot (only possible in a single-symbol incomplete table).
/// - Leaf (`entry & FLAG_SUBTABLE == 0`): `(symbol << 8) | bit_length`.
/// - Redirect (`entry & FLAG_SUBTABLE != 0`): `FLAG_SUBTABLE | (sub_offset << 8) | sub_bits`.
pub(crate) const FLAG_SUBTABLE: u32 = 1 << 31;

/// Validation rules for each RFC 1951 canonical Huffman alphabet.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TableKind {
    /// Code-length alphabet (`0..=18`, `max_bits = 7`): must be non-empty and strictly complete.
    CodeLength,
    /// Literal/length alphabet (`0..=285`, `max_bits = 15`): complete, or 1 symbol of length 1.
    LitLen,
    /// Distance alphabet (`0..=31`, `max_bits = 15`): complete, empty, or 1 symbol of length 1.
    Dist,
}

/// Reusable two-level canonical Huffman decode table backed by a single `Vec<u32>`.
///
/// After warmup on [`crate::InflateScratch`], rebuilding a table reuses the existing allocation
/// without heap churn.
#[derive(Clone, Debug, Default)]
pub(crate) struct HuffmanTable {
    entries: Vec<u32>,
    table_bits: u8,
}

/// Borrowed view of either a dynamic [`HuffmanTable`] or a compile-time fixed table.
#[derive(Clone, Copy)]
pub(crate) struct HuffmanView<'a> {
    pub(crate) entries: &'a [u32],
    pub(crate) table_bits: u8,
}

impl HuffmanTable {
    #[inline]
    pub(crate) fn clear(&mut self) {
        self.entries.clear();
        self.table_bits = 0;
    }

    #[inline]
    pub(crate) fn as_view(&self) -> HuffmanView<'_> {
        HuffmanView {
            entries: &self.entries,
            table_bits: self.table_bits,
        }
    }

    /// Rebuilds the table from canonical RFC 1951 bit `lengths`.
    pub(crate) fn build(
        &mut self,
        lengths: &[u8],
        max_bits: usize,
        root_bits: usize,
        kind: TableKind,
    ) -> Result<(), DeflateError> {
        debug_assert!(max_bits <= MAX_BITS);
        debug_assert!(lengths.len() <= FIXED_LITLEN_SYMS);

        let mut counts = [0u16; MAX_BITS + 1];
        let mut max_len = 0usize;
        for &len in lengths {
            let l = usize::from(len);
            if l > max_bits {
                return Err(DeflateError::InvalidHuffmanTree);
            }
            if l > 0 {
                counts[l] += 1;
                if l > max_len {
                    max_len = l;
                }
            }
        }

        if max_len == 0 {
            self.entries.clear();
            self.table_bits = 0;
            return match kind {
                TableKind::Dist => Ok(()),
                TableKind::CodeLength | TableKind::LitLen => Err(DeflateError::InvalidHuffmanTree),
            };
        }

        // Check Kraft inequality: reject oversubscribed trees and incomplete trees except the
        // RFC 1951 single-symbol (`max_len == 1`) case for literal/length and distance tables.
        let mut left = 1i32;
        for &c in &counts[1..=max_len] {
            left = (left << 1) - i32::from(c);
            if left < 0 {
                return Err(DeflateError::InvalidHuffmanTree);
            }
        }
        if left > 0 {
            let allow_single = matches!(kind, TableKind::LitLen | TableKind::Dist) && max_len == 1;
            if !allow_single {
                return Err(DeflateError::InvalidHuffmanTree);
            }
        }

        let mut offsets = [0usize; MAX_BITS + 1];
        let mut total = 0usize;
        for len in 1..=max_len {
            offsets[len] = total;
            total += usize::from(counts[len]);
        }
        let mut sorted = [0u16; FIXED_LITLEN_SYMS];
        for (sym, &len) in lengths.iter().enumerate() {
            let l = usize::from(len);
            if l > 0 {
                sorted[offsets[l]] = sym as u16;
                offsets[l] += 1;
            }
        }

        let table_bits = root_bits.min(max_len);
        let root_size = 1usize << table_bits;
        let root_mask = root_size - 1;
        self.entries.clear();
        self.entries.resize(root_size, 0);
        self.table_bits = table_bits as u8;

        // Pass 1: populate direct root entries (`len <= table_bits`) and record the maximum
        // overflow bit width per root prefix (`len > table_bits`).
        let mut huff = 0u32;
        let mut sym_idx = 0usize;
        let mut overflow_start_huff = 0u32;
        let mut overflow_start_idx = 0usize;
        for len in 1..=max_len {
            if len == table_bits + 1 {
                overflow_start_huff = huff;
                overflow_start_idx = sym_idx;
            }
            let count = usize::from(counts[len]);
            for _ in 0..count {
                let sym = sorted[sym_idx];
                sym_idx += 1;
                let rev = (huff.reverse_bits() >> (32 - len)) as usize;
                if len <= table_bits {
                    let entry = (u32::from(sym) << 8) | (len as u32);
                    let step = 1usize << len;
                    let mut idx = rev;
                    while idx < root_size {
                        self.entries[idx] = entry;
                        idx += step;
                    }
                } else {
                    let root_idx = rev & root_mask;
                    let sub_len = (len - table_bits) as u32;
                    let prev = self.entries[root_idx] & 0xff;
                    if sub_len > prev {
                        self.entries[root_idx] = FLAG_SUBTABLE | sub_len;
                    }
                }
                huff += 1;
            }
            huff <<= 1;
        }

        if max_len <= table_bits {
            return Ok(());
        }

        // Allocate second-level subtables in the same backing buffer.
        for root_idx in 0..root_size {
            let slot = self.entries[root_idx];
            if slot & FLAG_SUBTABLE != 0 {
                let sub_bits = (slot & 0xff) as usize;
                let sub_offset = self.entries.len();
                self.entries.resize(sub_offset + (1usize << sub_bits), 0);
                self.entries[root_idx] = FLAG_SUBTABLE | ((sub_offset as u32) << 8) | (sub_bits as u32);
            }
        }

        // Pass 2: fill second-level overflow subtables.
        let mut huff = overflow_start_huff;
        let mut sym_idx = overflow_start_idx;
        for len in (table_bits + 1)..=max_len {
            let count = usize::from(counts[len]);
            let sub_len = len - table_bits;
            let step = 1usize << sub_len;
            for _ in 0..count {
                let sym = sorted[sym_idx];
                sym_idx += 1;
                let rev = (huff.reverse_bits() >> (32 - len)) as usize;
                let root_slot = self.entries[rev & root_mask];
                let sub_offset = ((root_slot & !FLAG_SUBTABLE) >> 8) as usize;
                let sub_size = 1usize << (root_slot & 0xff);
                let entry = (u32::from(sym) << 8) | (sub_len as u32);
                let mut idx = rev >> table_bits;
                while idx < sub_size {
                    self.entries[sub_offset + idx] = entry;
                    idx += step;
                }
                huff += 1;
            }
            huff <<= 1;
        }
        Ok(())
    }
}

const fn build_fixed_table<const N: usize, const S: usize>(lengths: &[u8; S], max_len: usize) -> [u32; N] {
    let mut counts = [0u16; MAX_BITS + 1];
    let mut i = 0;
    while i < S {
        counts[lengths[i] as usize] += 1;
        i += 1;
    }
    let mut next_code = [0u32; MAX_BITS + 1];
    let mut code = 0u32;
    let mut bits = 1;
    while bits <= max_len {
        code = (code + counts[bits - 1] as u32) << 1;
        next_code[bits] = code;
        bits += 1;
    }
    let mut table = [0u32; N];
    let mut sym = 0;
    while sym < S {
        let len = lengths[sym] as usize;
        if len > 0 {
            let c = next_code[len];
            next_code[len] = c + 1;
            let rev = (c.reverse_bits() >> (32 - len)) as usize;
            let entry = ((sym as u32) << 8) | (len as u32);
            let step = 1usize << len;
            let mut idx = rev;
            while idx < N {
                table[idx] = entry;
                idx += step;
            }
        }
        sym += 1;
    }
    table
}

static FIXED_LITLEN_TABLE: [u32; 512] = build_fixed_table(&FIXED_LITLEN_LENGTHS, 9);
static FIXED_DIST_TABLE: [u32; 32] = build_fixed_table(&FIXED_DIST_LENGTHS, 5);

pub(crate) const FIXED_LITLEN_VIEW: HuffmanView<'static> = HuffmanView {
    entries: &FIXED_LITLEN_TABLE,
    table_bits: 9,
};

pub(crate) const FIXED_DIST_VIEW: HuffmanView<'static> = HuffmanView {
    entries: &FIXED_DIST_TABLE,
    table_bits: 5,
};

const fn build_fixed_enc<const S: usize, const OUT: usize>(
    lengths: &[u8; S],
    max_bits: usize,
) -> [u16; OUT] {
    let mut counts = [0u16; MAX_BITS + 1];
    let mut i = 0;
    while i < S {
        counts[lengths[i] as usize] += 1;
        i += 1;
    }
    let mut next_code = [0u32; MAX_BITS + 1];
    let mut code = 0u32;
    let mut b = 1;
    while b <= max_bits {
        code = (code + counts[b - 1] as u32) << 1;
        next_code[b] = code;
        b += 1;
    }
    let mut out = [0u16; OUT];
    let mut sym = 0;
    while sym < OUT {
        let len = lengths[sym] as usize;
        if len > 0 {
            let c = next_code[len];
            next_code[len] = c + 1;
            out[sym] = (c.reverse_bits() >> (32 - len)) as u16;
        }
        sym += 1;
    }
    out
}

pub(crate) static FIXED_ENC_LITLEN: [u16; MAX_LITLEN_SYMS] =
    build_fixed_enc(&FIXED_LITLEN_LENGTHS, 9);
pub(crate) const FIXED_ENC_DIST: [u16; MAX_DIST_SYMS] = build_fixed_enc(&FIXED_DIST_LENGTHS, 5);

/// Computes length-limited canonical Huffman bit lengths for `freqs` into `out` (`<= max_bits`).
///
/// Guarantees a strictly complete tree (`sum 2^-l == 1`) whenever `active >= 2`, a single 1-bit
/// code when `active == 1`, and all zeros when `active == 0`. Returns the number of active symbols.
pub(crate) fn build_code_lengths(freqs: &[u32], max_bits: usize, out: &mut [u8]) -> usize {
    debug_assert!(freqs.len() == out.len() && freqs.len() <= FIXED_LITLEN_SYMS);
    debug_assert!((1..=MAX_BITS).contains(&max_bits));

    out.fill(0);
    let mut leaves = [(0u64, 0u16); FIXED_LITLEN_SYMS];
    let mut n = 0usize;
    for (sym, &f) in freqs.iter().enumerate() {
        if f > 0 {
            leaves[n] = (u64::from(f), sym as u16);
            n += 1;
        }
    }
    if n == 0 {
        return 0;
    }
    if n == 1 {
        out[usize::from(leaves[0].1)] = 1;
        return 1;
    }
    if n == 2 {
        out[usize::from(leaves[0].1)] = 1;
        out[usize::from(leaves[1].1)] = 1;
        return 2;
    }

    leaves[..n].sort_unstable();

    // Two-queue O(n) Huffman tree construction (leaves: `0..n`, internal: `n..2*n-1`).
    let mut internal_weight = [0u64; FIXED_LITLEN_SYMS];
    let mut parent = [0u16; FIXED_LITLEN_SYMS * 2];
    let mut li = 0usize;
    let mut ii = 0usize;

    let take_min = |li: &mut usize, ii: &mut usize, icount: usize, iw: &[u64]| -> (usize, u64) {
        if *li < n && (*ii >= icount || leaves[*li].0 <= iw[*ii]) {
            let idx = *li;
            let w = leaves[idx].0;
            *li += 1;
            (idx, w)
        } else {
            let idx = *ii;
            let w = iw[idx];
            *ii += 1;
            (n + idx, w)
        }
    };

    for icount in 0..(n - 1) {
        let (a, wa) = take_min(&mut li, &mut ii, icount, &internal_weight);
        let (b, wb) = take_min(&mut li, &mut ii, icount, &internal_weight);
        let new_node = n + icount;
        internal_weight[icount] = wa.saturating_add(wb);
        parent[a] = new_node as u16;
        parent[b] = new_node as u16;
    }

    let root = 2 * n - 2;
    let mut depth = [0u8; FIXED_LITLEN_SYMS * 2];
    for i in (0..root).rev() {
        depth[i] = depth[usize::from(parent[i])].saturating_add(1);
    }

    let mut bl_count = [0u16; MAX_BITS + 1];
    let mut kraft = 0u32;
    let target = 1u32 << max_bits;
    for &d in &depth[..n] {
        let l = usize::from(d).min(max_bits).max(1);
        bl_count[l] += 1;
        kraft += 1u32 << (max_bits - l);
    }

    // Resolve oversubscription caused by clamping depths to `max_bits`.
    while kraft > target {
        let mut l = max_bits - 1;
        while l > 1 && bl_count[l] == 0 {
            l -= 1;
        }
        bl_count[l] -= 1;
        bl_count[l + 1] += 1;
        kraft -= 1u32 << (max_bits - l - 1);
    }

    // Restore exact Kraft completeness if reducing a shorter code slightly undershot `target`.
    while kraft < target {
        let deficit = target - kraft;
        for l in 2..=max_bits {
            let gain = 1u32 << (max_bits - l);
            if bl_count[l] > 0 && gain <= deficit {
                bl_count[l] -= 1;
                bl_count[l - 1] += 1;
                kraft += gain;
                break;
            }
        }
    }

    // Assign longest codes to lowest-frequency leaves so frequent symbols get the shortest codes.
    let mut leaf_idx = 0usize;
    for l in (1..=max_bits).rev() {
        for _ in 0..bl_count[l] {
            out[usize::from(leaves[leaf_idx].1)] = l as u8;
            leaf_idx += 1;
        }
    }
    n
}

/// Builds bit-reversed canonical Huffman codewords (ready for LSB-first emission) from `lengths`.
pub(crate) fn build_enc_codes(lengths: &[u8], max_bits: usize, codes: &mut [u16]) {
    let mut counts = [0u16; MAX_BITS + 1];
    for &l in lengths {
        counts[usize::from(l)] += 1;
    }
    counts[0] = 0;
    let mut next_code = [0u32; MAX_BITS + 1];
    let mut code = 0u32;
    for bits in 1..=max_bits {
        code = (code + u32::from(counts[bits - 1])) << 1;
        next_code[bits] = code;
    }
    for (sym, &l) in lengths.iter().enumerate() {
        let len = usize::from(l);
        if len > 0 {
            let c = next_code[len];
            next_code[len] = c + 1;
            codes[sym] = (c.reverse_bits() >> (32 - len)) as u16;
        } else {
            codes[sym] = 0;
        }
    }
}

/// Run-length encodes canonical Huffman bit lengths using RFC 1951 symbols `16`/`17`/`18`.
pub(crate) fn rle_code_lengths(
    lens: &[u8],
    rle: &mut Vec<u8>,
    extra: &mut Vec<u8>,
    freq: &mut [u32; MAX_CL_SYMS],
) {
    rle.clear();
    extra.clear();
    let mut i = 0usize;
    while i < lens.len() {
        let val = lens[i];
        let mut run = 1usize;
        while i + run < lens.len() && lens[i + run] == val {
            run += 1;
        }
        i += run;
        if val == 0 {
            while run >= 11 {
                let take = run.min(138);
                rle.push(18);
                extra.push((take - 11) as u8);
                freq[18] += 1;
                run -= take;
            }
            if run >= 3 {
                rle.push(17);
                extra.push((run - 3) as u8);
                freq[17] += 1;
                run = 0;
            }
            for _ in 0..run {
                rle.push(0);
                extra.push(0);
                freq[0] += 1;
            }
        } else {
            rle.push(val);
            extra.push(0);
            freq[usize::from(val)] += 1;
            run -= 1;
            while run >= 3 {
                let take = run.min(6);
                rle.push(16);
                extra.push((take - 3) as u8);
                freq[16] += 1;
                run -= take;
            }
            for _ in 0..run {
                rle.push(val);
                extra.push(0);
                freq[usize::from(val)] += 1;
            }
        }
    }
}