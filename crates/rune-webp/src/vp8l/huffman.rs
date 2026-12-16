//! Canonical prefix-code tables for VP8L (RFC 9649 Section 3.4.2).

use alloc::vec::Vec;
use core::mem::size_of;

use crate::error::{ByteBudget, WebpError, try_alloc_filled, try_reserve_typed};
use crate::vp8l::bit::BitReader;

const MAX_CODE_LEN: usize = 15;
const ROOT_BITS: u32 = 8;
const ROOT_SIZE: usize = 1 << ROOT_BITS;
const NUM_CODE_LEN_CODES: usize = 19;
const CL_MAX_LEN: usize = 7;
const CL_TABLE_SIZE: usize = 1 << CL_MAX_LEN;
const DEFAULT_CODE_LEN: u8 = 8;

/// Maximum green + length + color-cache alphabet size (`256 + 24 + 2^11`).
const MAX_ALPHABET_SIZE: usize = 256 + 24 + (1 << 11);

const CODE_LEN_ORDER: [usize; NUM_CODE_LEN_CODES] =
    [17, 18, 0, 1, 2, 3, 4, 5, 16, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];

/// One decoded VP8L prefix-code tree.
#[derive(Clone, Debug)]
pub(crate) enum HuffmanCode {
    /// Degenerate single-symbol tree; consumes `0` bits on every decode.
    Single(u16),
    /// Simple 2-symbol tree; consumes `1` bit (`0 => first`, `1 => second`, unsorted per RFC 9649).
    Two(u16, u16),
    /// Full canonical tree with an 8-bit bit-reversed primary LUT and canonical fallback (`9..=15`).
    Table {
        /// Packed `(len << 16) | sym` entries; `0` denotes a code longer than 8 bits.
        root: Vec<u32>,
        max_bits: u32,
        count: [u16; MAX_CODE_LEN + 1],
        first_code: [u32; MAX_CODE_LEN + 1],
        first_sym: [u16; MAX_CODE_LEN + 1],
        symbols: Vec<u16>,
    },
}

/// Group of 5 prefix-code trees decoded for a VP8L image (or meta-prefix tile).
#[derive(Clone, Debug)]
pub(crate) struct HuffmanGroup {
    pub(crate) green: HuffmanCode,
    pub(crate) red: HuffmanCode,
    pub(crate) blue: HuffmanCode,
    pub(crate) alpha: HuffmanCode,
    pub(crate) dist: HuffmanCode,
}

impl HuffmanGroup {
    pub(crate) fn read(
        br: &mut BitReader<'_>,
        green_size: usize,
        budget: &mut ByteBudget,
    ) -> Result<Self, WebpError> {
        let green = HuffmanCode::read(br, green_size, budget)?;
        let red = HuffmanCode::read(br, 256, budget)?;
        let blue = HuffmanCode::read(br, 256, budget)?;
        let alpha = HuffmanCode::read(br, 256, budget)?;
        let dist = HuffmanCode::read(br, 40, budget)?;
        Ok(Self { green, red, blue, alpha, dist })
    }
}

impl HuffmanCode {
    /// Reads either a simple (1- or 2-symbol) or normal prefix code from `br`.
    pub(crate) fn read(
        br: &mut BitReader<'_>,
        alphabet_size: usize,
        budget: &mut ByteBudget,
    ) -> Result<Self, WebpError> {
        if alphabet_size == 0 || alphabet_size > MAX_ALPHABET_SIZE {
            return Err(WebpError::InvalidHuffmanTable);
        }
        if br.read_bit()? {
            read_simple(br, alphabet_size)
        } else {
            read_normal(br, alphabet_size, budget)
        }
    }

    /// Decodes the next symbol from `br`.
    #[inline]
    pub(crate) fn decode(&self, br: &mut BitReader<'_>) -> Result<u16, WebpError> {
        match self {
            Self::Single(sym) => Ok(*sym),
            Self::Two(s0, s1) => {
                let bit = br.read_bits(1)?;
                Ok(if bit == 0 { *s0 } else { *s1 })
            }
            Self::Table { root, max_bits, count, first_code, first_sym, symbols } => {
                if br.available() < *max_bits {
                    br.fill();
                }
                let entry = root[(br.peek() & ((ROOT_SIZE - 1) as u64)) as usize];
                let len = entry >> 16;
                if len != 0 {
                    if br.available() < len {
                        return Err(WebpError::UnexpectedEof);
                    }
                    br.consume(len);
                    return Ok((entry & 0xffff) as u16);
                }
                decode_long(br, *max_bits, count, first_code, first_sym, symbols)
            }
        }
    }
}

#[cold]
fn decode_long(
    br: &mut BitReader<'_>,
    max_bits: u32,
    count: &[u16; MAX_CODE_LEN + 1],
    first_code: &[u32; MAX_CODE_LEN + 1],
    first_sym: &[u16; MAX_CODE_LEN + 1],
    symbols: &[u16],
) -> Result<u16, WebpError> {
    // Reverse bottom 15 bits so the earliest bit read from the LSB stream sits at bit 14.
    let rev = (br.peek() as u16).reverse_bits() >> 1;
    let avail = br.available();
    for len in (ROOT_BITS + 1)..=max_bits {
        let li = len as usize;
        let cnt = u32::from(count[li]);
        if cnt == 0 {
            continue;
        }
        let code = u32::from(rev >> (MAX_CODE_LEN as u32 - len));
        if code < first_code[li] + cnt {
            if avail < len {
                return Err(WebpError::UnexpectedEof);
            }
            br.consume(len);
            let idx = usize::from(first_sym[li]) + (code - first_code[li]) as usize;
            return symbols.get(idx).copied().ok_or(WebpError::InvalidBitstream);
        }
    }
    Err(WebpError::InvalidBitstream)
}

/// Reads a 1- or 2-symbol simple prefix code.
///
/// Although RFC 9649 Section 3.7.2.1.1's pseudocode writes `code_lengths[symbol0] = 1;
/// code_lengths[symbol1] = 1;`, real-world decoders — `libwebp` (`ReadHuffmanCode`), `ffmpeg`'s
/// `webp` decoder, and `image-webp` 0.2.4 (`src/huffman.rs` `build_two_node` called from
/// `src/lossless.rs` `read_huffman_code`) — assign bit `0 => symbol0` and bit `1 => symbol1`
/// directly in transmission order without sorting by symbol value. We match them verbatim.
fn read_simple(br: &mut BitReader<'_>, alphabet_size: usize) -> Result<HuffmanCode, WebpError> {
    let num_symbols = br.read_bits(1)? + 1;
    let is_first_8bits = br.read_bits(1)?;
    let s0 = br.read_bits(if is_first_8bits == 1 { 8 } else { 1 })? as usize;
    if s0 >= alphabet_size {
        return Err(WebpError::InvalidHuffmanTable);
    }
    if num_symbols == 1 {
        return Ok(HuffmanCode::Single(s0 as u16));
    }
    let s1 = br.read_bits(8)? as usize;
    if s1 >= alphabet_size {
        return Err(WebpError::InvalidHuffmanTable);
    }
    Ok(HuffmanCode::Two(s0 as u16, s1 as u16))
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

fn read_normal(
    br: &mut BitReader<'_>,
    alphabet_size: usize,
    budget: &mut ByteBudget,
) -> Result<HuffmanCode, WebpError> {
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

    let mut lengths = [0u8; MAX_ALPHABET_SIZE];
    let out = &mut lengths[..alphabet_size];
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

    build_canonical(out, budget)
}

fn build_canonical(lengths: &[u8], budget: &mut ByteBudget) -> Result<HuffmanCode, WebpError> {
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
        return Ok(HuffmanCode::Single(single_sym));
    }
    if left != 0 {
        return Err(WebpError::InvalidHuffmanTable);
    }

    let mut first_code = [0u32; MAX_CODE_LEN + 1];
    let mut next_code = [0u32; MAX_CODE_LEN + 1];
    let mut code = 0u32;
    for bits in 1..=max_bits {
        code = (code + u32::from(count[bits - 1])) << 1;
        first_code[bits] = code;
        next_code[bits] = code;
    }

    let mut first_sym = [0u16; MAX_CODE_LEN + 1];
    let mut next_sym = [0u16; MAX_CODE_LEN + 1];
    let mut long_total = 0usize;
    for bits in (ROOT_BITS as usize + 1)..=max_bits {
        first_sym[bits] = long_total as u16;
        next_sym[bits] = long_total as u16;
        long_total += usize::from(count[bits]);
    }

    let root_bytes = ROOT_SIZE * size_of::<u32>();
    let sym_bytes = long_total * size_of::<u16>();
    budget.charge(root_bytes + sym_bytes)?;

    let mut root = try_alloc_filled(ROOT_SIZE, 0u32, budget.max())?;
    let mut symbols = try_reserve_typed::<u16>(long_total, budget.max())?;
    symbols.resize(long_total, 0);

    for (sym, &len) in lengths.iter().enumerate() {
        if len == 0 {
            continue;
        }
        let l = usize::from(len);
        let c = next_code[l];
        next_code[l] += 1;
        if l <= ROOT_BITS as usize {
            let rev = ((c as u16).reverse_bits() >> (16 - l)) as usize;
            let step = 1usize << l;
            let packed = (u32::from(len) << 16) | (sym as u32);
            let mut idx = rev;
            while idx < ROOT_SIZE {
                root[idx] = packed;
                idx += step;
            }
        } else {
            let slot = usize::from(next_sym[l]);
            next_sym[l] += 1;
            symbols[slot] = sym as u16;
        }
    }

    Ok(HuffmanCode::Table {
        root,
        max_bits: max_bits as u32,
        count,
        first_code,
        first_sym,
        symbols,
    })
}