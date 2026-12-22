//! RFC 7932 section 3.4–3.5 simple and complex canonical prefix-code decoding.

use alloc::vec::Vec;

use crate::bit::BitReader;
use crate::context::LITERAL_CONTEXT_BITS;
use crate::error::{BrotliError, try_vec_with_capacity};
use crate::tables::NUM_INSERT_AND_COPY_CODES;

const ROOT_BITS: u32 = 8;
const ROOT_BITS_USIZE: usize = ROOT_BITS as usize;
const ROOT_SIZE: usize = 1 << ROOT_BITS;
const ROOT_MASK: usize = ROOT_SIZE - 1;
const MAX_CODE_LEN: usize = 15;
const MAX_CODE_LEN_U32: u32 = MAX_CODE_LEN as u32;
const THREE_SYMBOL_BITS: u32 = MAX_CODE_LEN_U32 * 3;
const LITERAL_CONTEXT_SIZE: usize = 1 << LITERAL_CONTEXT_BITS;
const LITERAL_CONTEXT_MASK: usize = LITERAL_CONTEXT_SIZE - 1;
const MAX_CL_LEN: usize = 5;
const CL_TABLE_SIZE: usize = 1 << MAX_CL_LEN;
const CL_TABLE_MASK: usize = CL_TABLE_SIZE - 1;
const NUM_CL_CODES: usize = 18;
const DEFAULT_CODE_LEN: u8 = 8;

const CL_ORDER: [usize; NUM_CL_CODES] =
    [1, 2, 3, 4, 0, 5, 17, 6, 16, 7, 8, 9, 10, 11, 12, 13, 14, 15];
const CL_PREFIX_LEN: [u8; 16] = [2, 2, 2, 3, 2, 2, 2, 4, 2, 2, 2, 3, 2, 2, 2, 4];
const CL_PREFIX_VAL: [u8; 16] = [0, 4, 3, 2, 0, 4, 3, 1, 0, 4, 3, 2, 0, 4, 3, 5];

/// Lookup-table entry for an 8-bit root / 15-bit max two-level prefix table.
///
/// When `bits <= ROOT_BITS`, `value` is the decoded symbol and `bits` is its exact bit length.
/// When `bits > ROOT_BITS` (root table only), `bits - ROOT_BITS` is the second-level table width
/// and `value` is the offset of that subtable relative to the start of the owning tree.
#[derive(Clone, Copy, Default)]
struct Entry {
    bits: u8,
    value: u16,
}

/// Single two-level canonical prefix-code lookup table.
pub(crate) struct HuffmanTable {
    entries: Vec<Entry>,
}

impl HuffmanTable {
    pub(crate) fn read(
        bits: &mut BitReader<'_>,
        alphabet_size: usize,
    ) -> Result<Self, BrotliError> {
        let mut entries = try_vec_with_capacity(ROOT_SIZE)?;
        read_tree_into(bits, alphabet_size, &mut entries)?;
        Ok(Self { entries })
    }

    #[inline]
    pub(crate) fn decode(&self, bits: &mut BitReader<'_>) -> Result<u16, BrotliError> {
        decode_from(&self.entries, bits)
    }
}

/// Contiguous collection of prefix-code tables sharing one backing allocation.
pub(crate) struct HuffmanTreeGroup {
    entries: Vec<Entry>,
    offsets: Vec<usize>,
}

impl HuffmanTreeGroup {
    pub(crate) fn read(
        bits: &mut BitReader<'_>,
        num_trees: usize,
        alphabet_size: usize,
    ) -> Result<Self, BrotliError> {
        let mut entries = try_vec_with_capacity(num_trees.saturating_mul(ROOT_SIZE))?;
        let mut offsets = try_vec_with_capacity(num_trees)?;
        for _ in 0..num_trees {
            offsets.push(entries.len());
            read_tree_into(bits, alphabet_size, &mut entries)?;
        }
        Ok(Self { entries, offsets })
    }

    #[inline]
    pub(crate) fn tree(&self, tree_idx: usize) -> HuffmanTreeRef<'_> {
        HuffmanTreeRef {
            entries: &self.entries[self.offsets[tree_idx]..],
        }
    }

    #[inline]
    pub(crate) fn decode(
        &self,
        tree_idx: usize,
        bits: &mut BitReader<'_>,
    ) -> Result<u16, BrotliError> {
        decode_from(&self.entries[self.offsets[tree_idx]..], bits)
    }

    /// Decodes `count` context-mapped literal bytes into `out`, starting from the two preceding
    /// output bytes (`p1` is most recent, `p2` precedes `p1`).
    ///
    /// Callers must reserve at least `count` spare bytes in `out` and pass a literal tree group
    /// whose symbols lie in `0..=255` with every `ctx_map` entry in `0..self.offsets.len()`.
    /// Decodes three literals per refill check and `extend_from_slice` while at least
    /// `THREE_SYMBOL_BITS` (45) buffered bits remain (covering three worst-case 15-bit codes;
    /// `BitReader::refill` supplies 57..=64 bits while input remains), then falls back to
    /// single-symbol decoding for the final `0..=2` literals or `< 45`-bit tail so errors and
    /// partial output match byte-for-byte.
    #[inline]
    pub(crate) fn decode_context_literals(
        &self,
        count: usize,
        ctx_lut: &[u8; 512],
        ctx_map: &[u8; LITERAL_CONTEXT_SIZE],
        mut p1: u8,
        mut p2: u8,
        bits: &mut BitReader<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), BrotliError> {
        let mut remaining = count;
        while remaining >= 3 {
            if bits.available() < THREE_SYMBOL_BITS {
                bits.refill();
                if bits.available() < THREE_SYMBOL_BITS {
                    break;
                }
            }
            let peek = bits.peek_raw();
            let (l0, len0) = self.decode_context_ready(ctx_lut, ctx_map, p1, p2, peek);
            let (l1, len1) = self.decode_context_ready(ctx_lut, ctx_map, l0, p1, peek >> len0);
            let consumed01 = len0 + len1;
            let (l2, len2) =
                self.decode_context_ready(ctx_lut, ctx_map, l1, l0, peek >> consumed01);
            bits.drop_bits(consumed01 + len2);
            out.extend_from_slice(&[l0, l1, l2]);
            p2 = l1;
            p1 = l2;
            remaining -= 3;
        }
        for _ in 0..remaining {
            let ctx = usize::from(ctx_lut[usize::from(p1)] | ctx_lut[usize::from(p2) | 256]);
            let tree_idx = usize::from(ctx_map[ctx & LITERAL_CONTEXT_MASK]);
            let lit = self.decode(tree_idx, bits)? as u8;
            out.push(lit);
            p2 = p1;
            p1 = lit;
        }
        Ok(())
    }

    #[inline]
    fn decode_context_ready(
        &self,
        ctx_lut: &[u8; 512],
        ctx_map: &[u8; LITERAL_CONTEXT_SIZE],
        p1: u8,
        p2: u8,
        peek: u64,
    ) -> (u8, u32) {
        let ctx = usize::from(ctx_lut[usize::from(p1)] | ctx_lut[usize::from(p2) | 256]);
        let tree_idx = usize::from(ctx_map[ctx & LITERAL_CONTEXT_MASK]);
        let entries = &self.entries[self.offsets[tree_idx]..];
        let Some(root) = entries.first_chunk::<ROOT_SIZE>() else {
            unreachable!("read_tree_into always appends at least ROOT_SIZE entries");
        };
        let (sym, len) = decode_symbol_ready(root, entries, peek);
        (sym as u8, len)
    }
}

/// Borrowed handle to a single prefix-code table inside a [`HuffmanTreeGroup`].
#[derive(Clone, Copy)]
pub(crate) struct HuffmanTreeRef<'a> {
    entries: &'a [Entry],
}

impl HuffmanTreeRef<'_> {
    #[inline]
    pub(crate) fn decode(self, bits: &mut BitReader<'_>) -> Result<u16, BrotliError> {
        decode_from(self.entries, bits)
    }

    /// Decodes `count` literal bytes from this tree into `out`.
    ///
    /// Callers must reserve at least `count` spare bytes in `out` and pass a literal tree whose
    /// symbols lie in `0..=255`. Single-symbol trees (`bits == 0`) fill directly without reading
    /// bits; multi-symbol trees decode three literals per refill check and `extend_from_slice`
    /// while at least `THREE_SYMBOL_BITS` (45) buffered bits remain (covering three worst-case
    /// 15-bit codes), then fall back to single-symbol decoding for the final `0..=2` trailing
    /// literals or the `< 45`-bit tail.
    #[inline]
    pub(crate) fn decode_literals(
        self,
        count: usize,
        bits: &mut BitReader<'_>,
        out: &mut Vec<u8>,
    ) -> Result<(), BrotliError> {
        let mut remaining = count;
        if let Some(root) = self.entries.first_chunk::<ROOT_SIZE>() {
            if root[0].bits == 0 {
                debug_assert!(root[0].value <= u16::from(u8::MAX));
                out.resize(out.len() + remaining, root[0].value as u8);
                return Ok(());
            }
            while remaining >= 3 {
                if bits.available() < THREE_SYMBOL_BITS {
                    bits.refill();
                    if bits.available() < THREE_SYMBOL_BITS {
                        break;
                    }
                }
                let peek = bits.peek_raw();
                let (sym0, len0) = decode_symbol_ready(root, self.entries, peek);
                let (sym1, len1) = decode_symbol_ready(root, self.entries, peek >> len0);
                let consumed01 = len0 + len1;
                let (sym2, len2) = decode_symbol_ready(root, self.entries, peek >> consumed01);
                bits.drop_bits(consumed01 + len2);
                out.extend_from_slice(&[sym0 as u8, sym1 as u8, sym2 as u8]);
                remaining -= 3;
            }
        }
        for _ in 0..remaining {
            out.push(decode_from(self.entries, bits)? as u8);
        }
        Ok(())
    }
}

#[inline]
fn decode_sub(entries: &[Entry], peek: u64, entry: Entry, ebits: u32) -> (u16, u32) {
    let sub_bits = ebits - ROOT_BITS;
    let sub_mask = (1usize << sub_bits) - 1;
    let sub_off = usize::from(entry.value);
    let sub = entries[sub_off + (((peek >> ROOT_BITS) as usize) & sub_mask)];
    (sub.value, ROOT_BITS + u32::from(sub.bits))
}

#[inline]
fn decode_symbol_ready(root: &[Entry; ROOT_SIZE], entries: &[Entry], peek: u64) -> (u16, u32) {
    let entry = root[(peek as usize) & ROOT_MASK];
    let ebits = u32::from(entry.bits);
    if ebits <= ROOT_BITS {
        (entry.value, ebits)
    } else {
        decode_sub(entries, peek, entry, ebits)
    }
}

#[inline]
fn decode_from(entries: &[Entry], bits: &mut BitReader<'_>) -> Result<u16, BrotliError> {
    if bits.available() < MAX_CODE_LEN_U32 {
        bits.refill();
    }
    let peek = bits.peek_raw();
    let entry = entries[(peek as usize) & ROOT_MASK];
    let ebits = u32::from(entry.bits);
    let (value, total_bits) = if ebits <= ROOT_BITS {
        (entry.value, ebits)
    } else {
        decode_sub(entries, peek, entry, ebits)
    };
    if bits.available() < total_bits {
        return Err(BrotliError::UnexpectedEof);
    }
    bits.drop_bits(total_bits);
    Ok(value)
}

fn read_tree_into(
    bits: &mut BitReader<'_>,
    alphabet_size: usize,
    entries: &mut Vec<Entry>,
) -> Result<(), BrotliError> {
    if alphabet_size < 2 || alphabet_size > NUM_INSERT_AND_COPY_CODES {
        return Err(BrotliError::InvalidHuffmanTree);
    }
    let base = entries.len();
    entries
        .try_reserve_exact(ROOT_SIZE)
        .map_err(|_| BrotliError::OutOfMemory)?;
    entries.resize(base + ROOT_SIZE, Entry::default());

    let hskip = bits.read_bits(2)? as usize;
    if hskip == 1 {
        read_simple_tree(bits, alphabet_size, &mut entries[base..base + ROOT_SIZE])
    } else {
        read_complex_tree(bits, hskip, alphabet_size, base, entries)
    }
}

fn read_simple_tree(
    bits: &mut BitReader<'_>,
    alphabet_size: usize,
    table: &mut [Entry],
) -> Result<(), BrotliError> {
    let nsym = bits.read_bits(2)? as usize + 1;
    let alphabet_bits = u32::BITS - (alphabet_size as u32 - 1).leading_zeros();
    let mut syms = [0u16; 4];
    for i in 0..nsym {
        let sym = bits.read_bits(alphabet_bits)? as usize;
        if sym >= alphabet_size {
            return Err(BrotliError::InvalidHuffmanTree);
        }
        let sym_u16 = sym as u16;
        if syms[..i].contains(&sym_u16) {
            return Err(BrotliError::InvalidHuffmanTree);
        }
        syms[i] = sym_u16;
    }

    let mut fill = match nsym {
        1 => {
            table[0] = Entry {
                bits: 0,
                value: syms[0],
            };
            1
        }
        2 => {
            if syms[0] > syms[1] {
                syms.swap(0, 1);
            }
            table[0] = Entry {
                bits: 1,
                value: syms[0],
            };
            table[1] = Entry {
                bits: 1,
                value: syms[1],
            };
            2
        }
        3 => {
            if syms[1] > syms[2] {
                syms.swap(1, 2);
            }
            table[0] = Entry {
                bits: 1,
                value: syms[0],
            };
            table[2] = Entry {
                bits: 1,
                value: syms[0],
            };
            table[1] = Entry {
                bits: 2,
                value: syms[1],
            };
            table[3] = Entry {
                bits: 2,
                value: syms[2],
            };
            4
        }
        4 => {
            if bits.read_bits(1)? == 0 {
                syms.sort_unstable();
                table[0] = Entry {
                    bits: 2,
                    value: syms[0],
                };
                table[2] = Entry {
                    bits: 2,
                    value: syms[1],
                };
                table[1] = Entry {
                    bits: 2,
                    value: syms[2],
                };
                table[3] = Entry {
                    bits: 2,
                    value: syms[3],
                };
                4
            } else {
                if syms[2] > syms[3] {
                    syms.swap(2, 3);
                }
                let e0 = Entry {
                    bits: 1,
                    value: syms[0],
                };
                let e1 = Entry {
                    bits: 2,
                    value: syms[1],
                };
                table[0] = e0;
                table[2] = e0;
                table[4] = e0;
                table[6] = e0;
                table[1] = e1;
                table[5] = e1;
                table[3] = Entry {
                    bits: 3,
                    value: syms[2],
                };
                table[7] = Entry {
                    bits: 3,
                    value: syms[3],
                };
                8
            }
        }
        _ => unreachable!(),
    };

    while fill < ROOT_SIZE {
        table.copy_within(0..fill, fill);
        fill <<= 1;
    }
    Ok(())
}

fn read_code_length_table(
    bits: &mut BitReader<'_>,
    hskip: usize,
) -> Result<[Entry; CL_TABLE_SIZE], BrotliError> {
    let mut cl_lens = [0u8; NUM_CL_CODES];
    let mut cl_count = [0u16; MAX_CL_LEN + 1];
    let mut space = CL_TABLE_SIZE as i32;
    let mut num_codes = 0u32;

    for &order_idx in &CL_ORDER[hskip..] {
        if bits.available() < 4 {
            bits.refill();
        }
        let ix = (bits.peek_raw() as usize) & 15;
        let plen = u32::from(CL_PREFIX_LEN[ix]);
        if bits.available() < plen {
            return Err(BrotliError::UnexpectedEof);
        }
        let val = CL_PREFIX_VAL[ix];
        bits.drop_bits(plen);
        cl_lens[order_idx] = val;
        if val != 0 {
            space -= (CL_TABLE_SIZE as i32) >> val;
            num_codes += 1;
            cl_count[usize::from(val)] += 1;
            if space <= 0 {
                break;
            }
        }
    }

    if num_codes != 1 && space != 0 {
        return Err(BrotliError::InvalidHuffmanTree);
    }

    let mut table = [Entry::default(); CL_TABLE_SIZE];
    if num_codes == 1 {
        let only = cl_lens
            .iter()
            .position(|&v| v != 0)
            .ok_or(BrotliError::InvalidHuffmanTree)?;
        table.fill(Entry {
            bits: 0,
            value: only as u16,
        });
        return Ok(table);
    }

    let mut next_code = [0u16; MAX_CL_LEN + 1];
    for b in 2..=MAX_CL_LEN {
        next_code[b] = (next_code[b - 1] + cl_count[b - 1]) << 1;
    }
    for (sym, &len_u8) in cl_lens.iter().enumerate() {
        let len = usize::from(len_u8);
        if len != 0 {
            let code = next_code[len];
            next_code[len] += 1;
            let rev = usize::from(code.reverse_bits() >> (16 - len));
            let step = 1usize << len;
            let entry = Entry {
                bits: len_u8,
                value: sym as u16,
            };
            let mut idx = rev;
            while idx < CL_TABLE_SIZE {
                table[idx] = entry;
                idx += step;
            }
        }
    }
    Ok(table)
}

fn read_complex_tree(
    bits: &mut BitReader<'_>,
    hskip: usize,
    alphabet_size: usize,
    base: usize,
    entries: &mut Vec<Entry>,
) -> Result<(), BrotliError> {
    let cl_table = read_code_length_table(bits, hskip)?;
    let mut sym_lens = [0u8; NUM_INSERT_AND_COPY_CODES];
    let mut bl_count = [0u16; MAX_CODE_LEN + 1];
    let mut sym = 0usize;
    let mut prev_len = DEFAULT_CODE_LEN;
    let mut repeat = 0usize;
    let mut repeat_len = 0u8;
    let mut space = 1i32 << MAX_CODE_LEN;

    while sym < alphabet_size && space > 0 {
        if bits.available() < MAX_CL_LEN as u32 {
            bits.refill();
        }
        let entry = cl_table[(bits.peek_raw() as usize) & CL_TABLE_MASK];
        let ebits = u32::from(entry.bits);
        if bits.available() < ebits {
            return Err(BrotliError::UnexpectedEof);
        }
        bits.drop_bits(ebits);
        let code_len = entry.value as u8;
        if code_len < 16 {
            repeat = 0;
            if code_len != 0 {
                sym_lens[sym] = code_len;
                prev_len = code_len;
                space -= (1i32 << MAX_CODE_LEN) >> code_len;
                bl_count[usize::from(code_len)] += 1;
            }
            sym += 1;
        } else {
            let (extra_bits, new_len) = if code_len == 16 {
                (2u32, prev_len)
            } else {
                (3u32, 0u8)
            };
            let delta = bits.read_bits(extra_bits)? as usize;
            if repeat_len != new_len {
                repeat = 0;
                repeat_len = new_len;
            }
            let old_repeat = repeat;
            if repeat > 0 {
                repeat = (repeat - 2) << extra_bits;
            }
            repeat += delta + 3;
            let rdelta = repeat - old_repeat;
            if rdelta > alphabet_size - sym {
                return Err(BrotliError::InvalidHuffmanTree);
            }
            if repeat_len != 0 {
                sym_lens[sym..sym + rdelta].fill(repeat_len);
                space -= (rdelta as i32) << (MAX_CODE_LEN - usize::from(repeat_len));
                bl_count[usize::from(repeat_len)] += rdelta as u16;
            }
            sym += rdelta;
        }
    }

    if space != 0 {
        return Err(BrotliError::InvalidHuffmanTree);
    }

    build_two_level_table(&sym_lens[..alphabet_size], &bl_count, base, entries)
}

fn build_two_level_table(
    sym_lens: &[u8],
    bl_count: &[u16; MAX_CODE_LEN + 1],
    base: usize,
    entries: &mut Vec<Entry>,
) -> Result<(), BrotliError> {
    let mut next_code = [0u16; MAX_CODE_LEN + 1];
    for b in 2..=MAX_CODE_LEN {
        next_code[b] = (next_code[b - 1] + bl_count[b - 1]) << 1;
    }

    let mut sub_max = [0u8; ROOT_SIZE];
    for b in (ROOT_BITS_USIZE + 1)..=MAX_CODE_LEN {
        let mut code = next_code[b];
        let shift = b - ROOT_BITS_USIZE;
        for _ in 0..bl_count[b] {
            let root = usize::from(((code >> shift) as u8).reverse_bits());
            sub_max[root] = b as u8;
            code += 1;
        }
    }

    let mut total = ROOT_SIZE;
    for (root, &max_len) in sub_max.iter().enumerate() {
        if max_len > ROOT_BITS as u8 {
            entries[base + root] = Entry {
                bits: max_len,
                value: total as u16,
            };
            total += 1usize << (max_len - ROOT_BITS as u8);
        }
    }
    if total > ROOT_SIZE {
        entries
            .try_reserve_exact(total - ROOT_SIZE)
            .map_err(|_| BrotliError::OutOfMemory)?;
        entries.resize(base + total, Entry::default());
    }

    let table = &mut entries[base..base + total];
    for (sym, &len_u8) in sym_lens.iter().enumerate() {
        let len = usize::from(len_u8);
        if len == 0 {
            continue;
        }
        let code = next_code[len];
        next_code[len] += 1;
        if len <= ROOT_BITS_USIZE {
            let rev = usize::from(code.reverse_bits() >> (16 - len));
            let step = 1usize << len;
            let entry = Entry {
                bits: len_u8,
                value: sym as u16,
            };
            let mut idx = rev;
            while idx < ROOT_SIZE {
                table[idx] = entry;
                idx += step;
            }
        } else {
            let suffix_len = len - ROOT_BITS_USIZE;
            let root = usize::from(((code >> suffix_len) as u8).reverse_bits());
            let sub_bits = usize::from(table[root].bits) - ROOT_BITS_USIZE;
            let sub_off = usize::from(table[root].value);
            let suffix = code & ((1u16 << suffix_len) - 1);
            let rev_suffix = usize::from(suffix.reverse_bits() >> (16 - suffix_len));
            let step = 1usize << suffix_len;
            let sub_size = 1usize << sub_bits;
            let entry = Entry {
                bits: suffix_len as u8,
                value: sym as u16,
            };
            let mut idx = rev_suffix;
            while idx < sub_size {
                table[sub_off + idx] = entry;
                idx += step;
            }
        }
    }
    Ok(())
}
