//! Canonical prefix-code tables for VP8L (RFC 9649 Section 3.4.2).

use alloc::vec::Vec;
use core::mem::size_of;

use crate::error::{ByteBudget, WebpError, try_reserve_typed};
use crate::vp8l::bit::BitReader;

const MAX_CODE_LEN: usize = 15;
const ROOT_BITS: u32 = 8;
const ROOT_SIZE: usize = 1 << ROOT_BITS;
const FLAG_SUBTABLE: u32 = 1 << 31;
const SUB_OFFSET_MASK: u32 = 0x007f_ffff;
const NUM_CODE_LEN_CODES: usize = 19;
const CL_MAX_LEN: usize = 7;
const CL_TABLE_SIZE: usize = 1 << CL_MAX_LEN;
const DEFAULT_CODE_LEN: u8 = 8;

/// Maximum green + length + color-cache alphabet size (`256 + 24 + 2^11`).
const MAX_ALPHABET_SIZE: usize = 256 + 24 + (1 << 11);
/// Combined maximum code-length buffer for all 5 trees in a group (`green, R, B, A, dist`).
const MAX_GROUP_ALPHABET: usize = MAX_ALPHABET_SIZE + 256 * 3 + 40;

const CODE_LEN_ORDER: [usize; NUM_CODE_LEN_CODES] =
    [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

/// Descriptor locating one prefix-code tree packed inside [`HuffmanGroup::entries`].
#[derive(Clone, Copy, Debug)]
pub(super) struct HuffmanTree {
    pub(super) offset: u32,
    pub(super) mask: u32,
    pub(super) max_bits: u8,
}

/// Group of 5 prefix-code trees decoded for a VP8L image (or meta-prefix tile), packed
/// contiguously into a single two-level lookup table.
///
/// Leaf entries encode `(len << 16) | sym` (`len` in `0..=15`, bit 31 clear). Root slots covering
/// codes longer than 8 bits redirect via `FLAG_SUBTABLE | (sub_offset << 8) | sub_bits` where
/// `sub_bits` is in `1..=7` and `sub_offset` indexes from the start of `entries`. Each tree has at
/// most `256` root slots and `256 * 128` overflow slots (`33,024` unconditional; `<= 5,016` across
/// all 5 canonical trees), so `sub_offset` fits comfortably inside the 23-bit `[30:8]` field.
#[derive(Clone, Debug)]
pub(super) struct HuffmanGroup {
    pub(super) entries: Vec<u32>,
    pub(super) green: HuffmanTree,
    pub(super) red: HuffmanTree,
    pub(super) blue: HuffmanTree,
    pub(super) alpha: HuffmanTree,
    pub(super) dist: HuffmanTree,
    pub(super) literal_max_bits: u8,
}

#[derive(Clone, Copy)]
enum ParsedTree {
    Single(u16),
    Two(u16, u16),
    Normal {
        count: [u16; MAX_CODE_LEN + 1],
        max_bits: u8,
        total_entries: usize,
        sub_bits: [u8; ROOT_SIZE],
    },
}

impl ParsedTree {
    #[inline]
    const fn entry_count(&self) -> usize {
        match *self {
            Self::Single(_) => 1,
            Self::Two(_, _) => 2,
            Self::Normal { total_entries, .. } => total_entries,
        }
    }
}

impl HuffmanGroup {
    /// Reads all 5 prefix-code trees from `br` and packs them into one fallibly allocated table.
    pub(super) fn read(
        br: &mut BitReader<'_>,
        green_size: usize,
        budget: &mut ByteBudget,
    ) -> Result<Self, WebpError> {
        if green_size == 0 || green_size > MAX_ALPHABET_SIZE {
            return Err(WebpError::InvalidHuffmanTable);
        }
        let sizes = [green_size, 256, 256, 256, 40];
        let mut all_lengths = [0u8; MAX_GROUP_ALPHABET];
        let mut parsed = [ParsedTree::Single(0); 5];
        let mut len_off = 0usize;
        for i in 0..5 {
            let end = len_off + sizes[i];
            parsed[i] = read_tree(br, &mut all_lengths[len_off..end])?;
            len_off = end;
        }

        let mut total_entries = 0usize;
        for tree in &parsed {
            total_entries += tree.entry_count();
        }
        budget.charge(total_entries * size_of::<u32>())?;
        let mut entries = try_reserve_typed::<u32>(total_entries, budget.max())?;
        entries.resize(total_entries, 0);

        let mut trees = [HuffmanTree { offset: 0, mask: 0, max_bits: 0 }; 5];
        len_off = 0;
        let mut cursor = 0usize;
        for i in 0..5 {
            let end = len_off + sizes[i];
            trees[i] =
                write_tree(&parsed[i], &all_lengths[len_off..end], &mut entries, &mut cursor);
            len_off = end;
        }
        debug_assert_eq!(cursor, total_entries);

        let [green, red, blue, alpha, dist] = trees;
        let literal_max_bits = green.max_bits + red.max_bits + blue.max_bits + alpha.max_bits;
        Ok(Self { entries, green, red, blue, alpha, dist, literal_max_bits })
    }

    /// Decodes one symbol of `tree` from caller-buffered `(buf, bits)` without refilling.
    ///
    /// Callers must guarantee `*bits >= u32::from(tree.max_bits)`.
    #[inline]
    pub(super) fn decode_fast(
        entries: &[u32],
        tree: HuffmanTree,
        buf: &mut u64,
        bits: &mut u32,
    ) -> u16 {
        let peek = *buf;
        let entry = resolve_entry(entries, tree, peek);
        let len = entry >> 16;
        *buf = peek >> len;
        *bits -= len;
        (entry & 0xffff) as u16
    }

    /// Decodes the next symbol of `tree` from `br`, refilling once when fewer than `max_bits`
    /// bits remain buffered.
    #[inline]
    pub(super) fn decode(
        &self,
        tree: HuffmanTree,
        br: &mut BitReader<'_>,
    ) -> Result<u16, WebpError> {
        if br.available() < u32::from(tree.max_bits) {
            br.fill();
        }
        let entry = resolve_entry(&self.entries, tree, br.peek());
        let len = entry >> 16;
        if br.available() < len {
            return Err(WebpError::UnexpectedEof);
        }
        br.consume(len);
        Ok((entry & 0xffff) as u16)
    }
}

#[inline(always)]
fn resolve_entry(entries: &[u32], tree: HuffmanTree, peek: u64) -> u32 {
    let first = entries[tree.offset as usize + ((peek as u32) & tree.mask) as usize];
    if (first & FLAG_SUBTABLE) == 0 {
        return first;
    }
    let sub_offset = ((first >> 8) & SUB_OFFSET_MASK) as usize;
    let sub_mask = (1u32 << (first & 0xff)) - 1;
    entries[sub_offset + (((peek >> ROOT_BITS) as u32) & sub_mask) as usize]
}

fn read_tree(br: &mut BitReader<'_>, out: &mut [u8]) -> Result<ParsedTree, WebpError> {
    if br.read_bit()? { read_simple(br, out.len()) } else { read_normal(br, out) }
}

/// Reads a 1- or 2-symbol simple prefix code.
///
/// Although RFC 9649 Section 3.7.2.1.1's pseudocode writes `code_lengths[symbol0] = 1;
/// code_lengths[symbol1] = 1;`, real-world decoders — `libwebp` (`ReadHuffmanCode`), `ffmpeg`'s
/// `webp` decoder, and `image-webp` 0.2.4 (`src/huffman.rs` `build_two_node` called from
/// `src/lossless.rs` `read_huffman_code`) — assign bit `0 => symbol0` and bit `1 => symbol1`
/// directly in transmission order without sorting by symbol value. We match them verbatim.
fn read_simple(br: &mut BitReader<'_>, alphabet_size: usize) -> Result<ParsedTree, WebpError> {
    let num_symbols = br.read_bits(1)? + 1;
    let is_first_8bits = br.read_bits(1)?;
    let s0 = br.read_bits(if is_first_8bits == 1 { 8 } else { 1 })? as usize;
    if s0 >= alphabet_size {
        return Err(WebpError::InvalidHuffmanTable);
    }
    if num_symbols == 1 {
        return Ok(ParsedTree::Single(s0 as u16));
    }
    let s1 = br.read_bits(8)? as usize;
    if s1 >= alphabet_size {
        return Err(WebpError::InvalidHuffmanTable);
    }
    Ok(ParsedTree::Two(s0 as u16, s1 as u16))
}

/// Stack-allocated canonical prefix table for the 19-symbol code-length alphabet (max 7 bits).
enum CodeLenTable {
    Single(u8),
    Lut { table: [u16; CL_TABLE_SIZE], max_bits: u32 },
}

impl CodeLenTable {
    fn build(lengths: &[u8; NUM_CODE_LEN_CODES]) -> Result<Self, WebpError> {
        let mut count = [0u16; CL_MAX_LEN + 1];
        let mut present = 0usize;
        let mut single_sym = 0u8;
        let mut single_len = 0u8;
        let mut max_bits = 0usize;
        let mut left = 1u32 << CL_MAX_LEN;

        for (sym, &len) in lengths.iter().enumerate() {
            if len == 0 {
                continue;
            }
            let l = usize::from(len);
            if l > CL_MAX_LEN {
                return Err(WebpError::InvalidHuffmanTable);
            }
            let weight = 1u32 << (CL_MAX_LEN - l);
            if weight > left {
                return Err(WebpError::InvalidHuffmanTable);
            }
            left -= weight;
            count[l] += 1;
            present += 1;
            single_sym = sym as u8;
            single_len = len;
            if l > max_bits {
                max_bits = l;
            }
        }
        if present == 0 {
            return Err(WebpError::InvalidHuffmanTable);
        }
        if present == 1 {
            if single_len != 1 {
                return Err(WebpError::InvalidHuffmanTable);
            }
            return Ok(Self::Single(single_sym));
        }
        if left != 0 {
            return Err(WebpError::InvalidHuffmanTable);
        }

        let mut next_code = [0u32; CL_MAX_LEN + 1];
        let mut code = 0u32;
        for bits in 1..=max_bits {
            code = (code + u32::from(count[bits - 1])) << 1;
            next_code[bits] = code;
        }
        let mut table = [0u16; CL_TABLE_SIZE];
        for (sym, &len) in lengths.iter().enumerate() {
            if len == 0 {
                continue;
            }
            let l = usize::from(len);
            let c = next_code[l];
            next_code[l] += 1;
            let rev = ((c as u16).reverse_bits() >> (16 - l)) as usize;
            let step = 1usize << l;
            let packed = (u16::from(len) << 8) | (sym as u16);
            let mut idx = rev;
            while idx < CL_TABLE_SIZE {
                table[idx] = packed;
                idx += step;
            }
        }
        Ok(Self::Lut { table, max_bits: max_bits as u32 })
    }

    #[inline]
    fn decode(&self, br: &mut BitReader<'_>) -> Result<u8, WebpError> {
        match self {
            Self::Single(sym) => Ok(*sym),
            Self::Lut { table, max_bits } => {
                if br.available() < *max_bits {
                    br.fill();
                }
                let entry = table[(br.peek() & ((CL_TABLE_SIZE - 1) as u64)) as usize];
                let len = u32::from(entry >> 8);
                if len == 0 || br.available() < len {
                    return Err(if len == 0 {
                        WebpError::InvalidBitstream
                    } else {
                        WebpError::UnexpectedEof
                    });
                }
                br.consume(len);
                Ok((entry & 0xff) as u8)
            }
        }
    }
}

fn read_normal(br: &mut BitReader<'_>, out: &mut [u8]) -> Result<ParsedTree, WebpError> {
    let alphabet_size = out.len();
    let num_cl = 4 + br.read_bits(4)? as usize;
    let mut cl_lengths = [0u8; NUM_CODE_LEN_CODES];
    for &slot in &CODE_LEN_ORDER[..num_cl] {
        cl_lengths[slot] = br.read_bits(3)? as u8;
    }
    let cl_table = CodeLenTable::build(&cl_lengths)?;

    let mut max_symbol = if br.read_bit()? {
        let len_nbits = 2 + 2 * br.read_bits(3)?;
        let m = 2 + br.read_bits(len_nbits)? as usize;
        if m > alphabet_size {
            return Err(WebpError::InvalidHuffmanTable);
        }
        m
    } else {
        alphabet_size
    };

    let mut symbol = 0usize;
    let mut prev_len = DEFAULT_CODE_LEN;

    while symbol < alphabet_size {
        if max_symbol == 0 {
            break;
        }
        max_symbol -= 1;
        let code_len = cl_table.decode(br)?;
        if code_len < 16 {
            out[symbol] = code_len;
            symbol += 1;
            if code_len != 0 {
                prev_len = code_len;
            }
        } else {
            let (extra_bits, offset, fill_val) = match code_len {
                16 => (2, 3, prev_len),
                17 => (3, 3, 0),
                18 => (7, 11, 0),
                _ => return Err(WebpError::InvalidHuffmanTable),
            };
            let repeat = offset + br.read_bits(extra_bits)? as usize;
            if repeat > alphabet_size - symbol {
                return Err(WebpError::InvalidHuffmanTable);
            }
            out[symbol..symbol + repeat].fill(fill_val);
            symbol += repeat;
        }
    }

    parse_canonical(out)
}

fn compute_next_codes(count: &[u16; MAX_CODE_LEN + 1], max_bits: usize) -> [u32; MAX_CODE_LEN + 1] {
    let mut next_code = [0u32; MAX_CODE_LEN + 1];
    let mut code = 0u32;
    for bits in 1..=max_bits {
        code = (code + u32::from(count[bits - 1])) << 1;
        next_code[bits] = code;
    }
    next_code
}

fn parse_canonical(lengths: &[u8]) -> Result<ParsedTree, WebpError> {
    let mut count = [0u16; MAX_CODE_LEN + 1];
    let mut present = 0usize;
    let mut single_sym = 0u16;
    let mut single_len = 0u8;
    let mut max_bits = 0usize;
    let mut left = 1u32 << MAX_CODE_LEN;

    for (sym, &len) in lengths.iter().enumerate() {
        if len == 0 {
            continue;
        }
        let l = usize::from(len);
        if l > MAX_CODE_LEN {
            return Err(WebpError::InvalidHuffmanTable);
        }
        let weight = 1u32 << (MAX_CODE_LEN - l);
        if weight > left {
            return Err(WebpError::InvalidHuffmanTable);
        }
        left -= weight;
        count[l] += 1;
        present += 1;
        single_sym = sym as u16;
        single_len = len;
        if l > max_bits {
            max_bits = l;
        }
    }
    if present == 0 {
        return Err(WebpError::InvalidHuffmanTable);
    }
    if present == 1 {
        if single_len != 1 {
            return Err(WebpError::InvalidHuffmanTable);
        }
        return Ok(ParsedTree::Single(single_sym));
    }
    if left != 0 {
        return Err(WebpError::InvalidHuffmanTable);
    }

    let mut sub_bits = [0u8; ROOT_SIZE];
    let mut total_entries = ROOT_SIZE;
    if max_bits > ROOT_BITS as usize {
        let first_code = compute_next_codes(&count, max_bits);
        for bits in (ROOT_BITS as usize + 1)..=max_bits {
            let cnt = u32::from(count[bits]);
            if cnt == 0 {
                continue;
            }
            let shift = (bits - ROOT_BITS as usize) as u32;
            let first_prefix = first_code[bits] >> shift;
            let last_prefix = (first_code[bits] + cnt - 1) >> shift;
            let need = (bits - ROOT_BITS as usize) as u8;
            for prefix in first_prefix..=last_prefix {
                sub_bits[(prefix as u8).reverse_bits() as usize] = need;
            }
        }
        for &sb in &sub_bits {
            if sb != 0 {
                total_entries += 1usize << sb;
            }
        }
    }

    Ok(ParsedTree::Normal { count, max_bits: max_bits as u8, total_entries, sub_bits })
}

fn write_tree(
    parsed: &ParsedTree,
    lengths: &[u8],
    entries: &mut [u32],
    cursor: &mut usize,
) -> HuffmanTree {
    let offset = *cursor;
    match parsed {
        ParsedTree::Single(sym) => {
            entries[offset] = u32::from(*sym);
            *cursor = offset + 1;
            HuffmanTree { offset: offset as u32, mask: 0, max_bits: 0 }
        }
        ParsedTree::Two(s0, s1) => {
            entries[offset] = (1 << 16) | u32::from(*s0);
            entries[offset + 1] = (1 << 16) | u32::from(*s1);
            *cursor = offset + 2;
            HuffmanTree { offset: offset as u32, mask: 1, max_bits: 1 }
        }
        ParsedTree::Normal { count, max_bits, total_entries, sub_bits } => {
            let max_b = usize::from(*max_bits);
            let mut next_code = compute_next_codes(count, max_b);
            let mut sub_cursor = offset + ROOT_SIZE;
            if max_b > ROOT_BITS as usize {
                for (r, &sb) in sub_bits.iter().enumerate() {
                    if sb != 0 {
                        debug_assert!(sub_cursor <= SUB_OFFSET_MASK as usize);
                        entries[offset + r] =
                            FLAG_SUBTABLE | ((sub_cursor as u32) << 8) | u32::from(sb);
                        sub_cursor += 1usize << sb;
                    }
                }
            }
            debug_assert_eq!(sub_cursor, offset + *total_entries);

            for (sym, &len) in lengths.iter().enumerate() {
                if len == 0 {
                    continue;
                }
                let l = usize::from(len);
                let c = next_code[l];
                next_code[l] += 1;
                let rev = ((c as u16).reverse_bits() >> (16 - l)) as usize;
                let packed = (u32::from(len) << 16) | (sym as u32);
                if l <= ROOT_BITS as usize {
                    let step = 1usize << l;
                    let mut idx = rev;
                    while idx < ROOT_SIZE {
                        entries[offset + idx] = packed;
                        idx += step;
                    }
                } else {
                    let root_entry = entries[offset + (rev & (ROOT_SIZE - 1))];
                    let sub_offset = ((root_entry >> 8) & SUB_OFFSET_MASK) as usize;
                    let sub_size = 1usize << (root_entry & 0xff);
                    let step = 1usize << (l - ROOT_BITS as usize);
                    let mut idx = rev >> ROOT_BITS;
                    while idx < sub_size {
                        entries[sub_offset + idx] = packed;
                        idx += step;
                    }
                }
            }
            *cursor = sub_cursor;
            HuffmanTree { offset: offset as u32, mask: (ROOT_SIZE - 1) as u32, max_bits: *max_bits }
        }
    }
}
