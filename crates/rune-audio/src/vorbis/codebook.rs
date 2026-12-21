//! Vorbis I Huffman codebooks and VQ lookup unpacking (Vorbis I §3.2).

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::bits::{BitReader, alloc_zeroed, float32_unpack, ilog, lookup1_values, reserve_exact};
use super::{ByteBudget, MAX_CODEBOOK_ENTRIES, MAX_CODEBOOK_MULTIPLICANDS, VorbisError};

const CODEBOOK_SYNC: u32 = 0x564342;
const MAX_CODE_LEN: usize = 32;
const LUT_BITS: u32 = 8;
const LUT_SIZE: usize = 1 << LUT_BITS;
const LUT_SYM_MASK: u32 = 0x00FF_FFFF;

/// Compact representation of a codebook's optional vector-quantization lookup table.
#[derive(Clone, Debug)]
enum VqLookup {
    /// Scalar-only codebook (`lookup_type == 0`).
    None,
    /// Implicitly populated lattice (`lookup_type == 1`).
    Implicit {
        minimum: f32,
        delta: f32,
        sequence_p: bool,
        multiplicands: Vec<u16>,
    },
    /// Explicitly populated table (`lookup_type == 2`).
    Explicit {
        minimum: f32,
        delta: f32,
        sequence_p: bool,
        multiplicands: Vec<u16>,
    },
}

/// Canonical Vorbis I Huffman binary trie stored as `[left, right]` pairs.
///
/// Child slot encoding: `0` is unassigned, `> 0` is an internal node index, and `< 0` is a leaf
/// storing symbol `!slot as u32`.
#[derive(Clone, Debug)]
pub struct HuffmanTree {
    nodes: Vec<[i32; 2]>,
    /// 8-bit LSB-first root lookup table (`None` for empty codebooks).
    ///
    /// Entries with `(entry >> 24) != 0` decode directly to symbol `entry & LUT_SYM_MASK` with
    /// bit length `entry >> 24` (`1..=8`). Entries with `(entry >> 24) == 0` store the non-zero
    /// internal node index in `nodes` reached after consuming `LUT_BITS` bits.
    lut: Option<Box<[u32; LUT_SIZE]>>,
}

impl HuffmanTree {
    /// Constructs a validated Vorbis I Huffman tree from per-symbol codeword lengths (`0` marks
    /// an unused entry; `1..=32` gives the codeword bit length).
    ///
    /// Rejects oversubscribed, undersubscribed, and invalid single-entry (`length != 1`) trees.
    #[allow(dead_code)] // Used by #[path] integration tests.
    pub fn from_lengths(lengths: &[u8]) -> Result<Self, VorbisError> {
        let mut budget = ByteBudget::new(usize::MAX);
        Self::from_lengths_with_budget(lengths, &mut budget)
    }

    pub(super) fn from_lengths_with_budget(
        lengths: &[u8],
        budget: &mut ByteBudget,
    ) -> Result<Self, VorbisError> {
        if lengths.len() > MAX_CODEBOOK_ENTRIES {
            return Err(VorbisError::LimitExceeded);
        }
        let mut used = 0usize;
        let mut single_len = 0u8;
        let mut kraft = 0u64;
        for &len in lengths {
            if usize::from(len) > MAX_CODE_LEN {
                return Err(VorbisError::InvalidCodebook);
            }
            if len > 0 {
                used += 1;
                single_len = len;
                kraft = kraft.saturating_add(1u64 << (MAX_CODE_LEN - usize::from(len)));
            }
        }
        if used == 0 {
            return Ok(Self {
                nodes: Vec::new(),
                lut: None,
            });
        }
        if used == 1 {
            if single_len != 1 {
                return Err(VorbisError::InvalidCodebook);
            }
        } else if kraft != (1u64 << MAX_CODE_LEN) {
            return Err(VorbisError::InvalidCodebook);
        }

        let mut nodes = Vec::new();
        // A full binary tree with `used >= 2` leaves has `used - 1` internal nodes; a single-entry
        // tree holds only the root node.
        let node_count = used.saturating_sub(1).max(1);
        budget.charge_count::<[i32; 2]>(node_count)?;
        reserve_exact(&mut nodes, node_count)?;
        nodes.push([0, 0]);

        let mut marker = [0u64; MAX_CODE_LEN + 1];

        for (sym, &len_u8) in lengths.iter().enumerate() {
            if len_u8 == 0 {
                continue;
            }
            let len = usize::from(len_u8);
            let entry = marker[len];
            if entry >= (1u64 << len) {
                return Err(VorbisError::InvalidCodebook);
            }

            insert_codeword(&mut nodes, sym as u32, len, entry)?;

            // Advance the prefix marker for `len` and any newly shadowed ancestors.
            for j in (1..=len).rev() {
                if (marker[j] & 1) != 0 {
                    if j == 1 {
                        marker[1] += 1;
                    } else {
                        marker[j] = marker[j - 1] << 1;
                    }
                    break;
                }
                marker[j] += 1;
            }
            // Promote markers at deeper levels whose prefix was just consumed.
            let mut shadowed = entry;
            for j in (len + 1)..=MAX_CODE_LEN {
                if (marker[j] >> 1) == shadowed {
                    shadowed = marker[j];
                    marker[j] = marker[j - 1] << 1;
                } else {
                    break;
                }
            }
        }

        if used == 1 {
            // Per Xiph Vorbis errata 20150226, a single-entry tree consumes one bit and yields
            // its sole symbol for either `0` or `1`.
            nodes[0][1] = nodes[0][0];
        } else {
            for (bits, &val) in marker.iter().enumerate().skip(1) {
                if (val & ((1u64 << bits) - 1)) != 0 {
                    return Err(VorbisError::InvalidCodebook);
                }
            }
        }

        let lut = build_lut(&nodes, budget)?;
        Ok(Self {
            nodes,
            lut: Some(lut),
        })
    }

    /// Decodes the next scalar symbol from `reader`, returning `Ok(None)` on end-of-packet.
    #[inline]
    pub fn decode_or_eof(&self, reader: &mut BitReader<'_>) -> Result<Option<u32>, VorbisError> {
        let Some(lut) = self.lut.as_deref() else {
            return Err(VorbisError::InvalidPacket);
        };
        let mut cursor = 0usize;
        if let Some(byte) = reader.peek_u8() {
            let entry = lut[usize::from(byte)];
            let len = entry >> 24;
            if len != 0 {
                reader.consume_buffered(len);
                return Ok(Some(entry & LUT_SYM_MASK));
            }
            if entry != 0 {
                reader.consume_buffered(LUT_BITS);
                cursor = entry as usize;
            }
        }
        loop {
            let Some(bit) = reader.read_bit_or_eof() else {
                return Ok(None);
            };
            let next = self.nodes[cursor][usize::from(bit)];
            if next < 0 {
                return Ok(Some(!next as u32));
            }
            if next == 0 {
                return Err(VorbisError::InvalidPacket);
            }
            cursor = next as usize;
        }
    }
}

fn build_lut(
    nodes: &[[i32; 2]],
    budget: &mut ByteBudget,
) -> Result<Box<[u32; LUT_SIZE]>, VorbisError> {
    budget.charge_count::<u32>(LUT_SIZE)?;
    let mut table = alloc_zeroed(LUT_SIZE, 0u32)?;
    for (idx, slot) in table.iter_mut().enumerate() {
        let mut cursor = 0usize;
        let mut step = 0u32;
        let mut packed = 0u32;
        while step < LUT_BITS {
            let bit = (idx >> step) & 1;
            let next = nodes[cursor][bit];
            step += 1;
            if next < 0 {
                packed = (!next as u32) | (step << 24);
                break;
            }
            if next == 0 {
                return Err(VorbisError::InvalidCodebook);
            }
            cursor = next as usize;
            if step == LUT_BITS {
                packed = cursor as u32;
            }
        }
        *slot = packed;
    }
    Box::<[u32; LUT_SIZE]>::try_from(table).map_err(|_| VorbisError::InvalidCodebook)
}

fn insert_codeword(
    nodes: &mut Vec<[i32; 2]>,
    symbol: u32,
    len: usize,
    codeword: u64,
) -> Result<(), VorbisError> {
    let mut cursor = 0usize;
    for shift in (0..len).rev() {
        let bit = ((codeword >> shift) & 1) as usize;
        if shift == 0 {
            if nodes[cursor][bit] != 0 {
                return Err(VorbisError::InvalidCodebook);
            }
            nodes[cursor][bit] = !(symbol as i32);
        } else {
            let next = nodes[cursor][bit];
            if next == 0 {
                let idx = i32::try_from(nodes.len()).map_err(|_| VorbisError::InvalidCodebook)?;
                nodes.try_reserve(1).map_err(|_| VorbisError::OutOfMemory)?;
                nodes.push([0, 0]);
                nodes[cursor][bit] = idx;
                cursor = idx as usize;
            } else if next < 0 {
                return Err(VorbisError::InvalidCodebook);
            } else {
                cursor = next as usize;
            }
        }
    }
    Ok(())
}

/// Parsed Vorbis I codebook combining a Huffman tree and optional VQ lookup table.
#[derive(Clone, Debug)]
pub struct Codebook {
    dimensions: usize,
    entries: usize,
    tree: HuffmanTree,
    vq: VqLookup,
}

impl Codebook {
    /// Parses one codebook from the Vorbis setup header while enforcing global DoS and byte
    /// budgets.
    pub(super) fn parse(
        reader: &mut BitReader<'_>,
        remaining_entries: &mut usize,
        remaining_multiplicands: &mut usize,
        budget: &mut ByteBudget,
    ) -> Result<Self, VorbisError> {
        if reader.read_bits(24)? != CODEBOOK_SYNC {
            return Err(VorbisError::InvalidCodebook);
        }
        let dimensions = reader.read_bits(16)? as usize;
        let entries = reader.read_bits(24)? as usize;
        if entries > MAX_CODEBOOK_ENTRIES {
            return Err(VorbisError::LimitExceeded);
        }
        *remaining_entries = remaining_entries
            .checked_sub(entries)
            .ok_or(VorbisError::LimitExceeded)?;

        budget.charge(entries)?;
        let mut lengths = alloc_zeroed(entries, 0u8)?;
        let ordered = reader.read_bit()?;
        if ordered {
            let mut current_entry = 0usize;
            let mut current_length = reader.read_bits(5)? + 1;
            while current_entry < entries {
                if current_length > MAX_CODE_LEN as u32 {
                    return Err(VorbisError::InvalidCodebook);
                }
                let remaining = entries - current_entry;
                let count = reader.read_bits(ilog(remaining as i32))? as usize;
                if count > remaining {
                    return Err(VorbisError::InvalidCodebook);
                }
                lengths[current_entry..current_entry + count].fill(current_length as u8);
                current_entry += count;
                current_length += 1;
            }
        } else {
            let sparse = reader.read_bit()?;
            for slot in &mut lengths {
                if sparse && !reader.read_bit()? {
                    continue;
                }
                *slot = (reader.read_bits(5)? + 1) as u8;
            }
        }

        let tree = HuffmanTree::from_lengths_with_budget(&lengths, budget)?;
        drop(lengths);
        budget.release(entries);
        let lookup_type = reader.read_bits(4)?;
        let vq = match lookup_type {
            0 => VqLookup::None,
            1 | 2 => {
                if dimensions == 0 {
                    return Err(VorbisError::InvalidCodebook);
                }
                let minimum = float32_unpack(reader.read_bits(32)?);
                let delta = float32_unpack(reader.read_bits(32)?);
                if !minimum.is_finite() || !delta.is_finite() {
                    return Err(VorbisError::InvalidCodebook);
                }
                let value_bits = reader.read_bits(4)? + 1;
                let sequence_p = reader.read_bit()?;
                let lookup_values = if lookup_type == 1 {
                    lookup1_values(entries as u32, dimensions as u32) as usize
                } else {
                    let total = entries
                        .checked_mul(dimensions)
                        .ok_or(VorbisError::LimitExceeded)?;
                    if total > MAX_CODEBOOK_MULTIPLICANDS {
                        return Err(VorbisError::LimitExceeded);
                    }
                    total
                };
                *remaining_multiplicands = remaining_multiplicands
                    .checked_sub(lookup_values)
                    .ok_or(VorbisError::LimitExceeded)?;

                budget.charge_count::<u16>(lookup_values)?;
                let mut multiplicands = Vec::new();
                reserve_exact(&mut multiplicands, lookup_values)?;
                for _ in 0..lookup_values {
                    multiplicands.push(reader.read_bits(value_bits)? as u16);
                }
                if lookup_type == 1 {
                    VqLookup::Implicit {
                        minimum,
                        delta,
                        sequence_p,
                        multiplicands,
                    }
                } else {
                    VqLookup::Explicit {
                        minimum,
                        delta,
                        sequence_p,
                        multiplicands,
                    }
                }
            }
            _ => return Err(VorbisError::InvalidCodebook),
        };

        Ok(Self {
            dimensions,
            entries,
            tree,
            vq,
        })
    }

    /// Returns the vector dimensionality declared by this codebook.
    #[inline]
    pub const fn dimensions(&self) -> usize {
        self.dimensions
    }

    /// Returns the total entry count declared by this codebook.
    #[inline]
    pub const fn entries(&self) -> usize {
        self.entries
    }

    /// Returns `true` if the codebook carries a VQ lookup table (`lookup_type` 1 or 2).
    #[inline]
    pub const fn has_vq(&self) -> bool {
        !matches!(self.vq, VqLookup::None)
    }

    /// Decodes one scalar entry, returning `Ok(None)` on end-of-packet.
    #[inline]
    pub fn decode_scalar_or_eof(
        &self,
        reader: &mut BitReader<'_>,
    ) -> Result<Option<u32>, VorbisError> {
        self.tree.decode_or_eof(reader)
    }

    /// Decodes one VQ entry and accumulates `count` elements (`<= self.dimensions`) into `dst`
    /// spaced by `stride`. Returns `Ok(false)` on end-of-packet.
    pub fn decode_vq_add(
        &self,
        reader: &mut BitReader<'_>,
        dst: &mut [f32],
        count: usize,
        stride: usize,
    ) -> Result<bool, VorbisError> {
        let Some(entry) = self.tree.decode_or_eof(reader)? else {
            return Ok(false);
        };
        let n = count.min(self.dimensions);
        match &self.vq {
            VqLookup::None => return Err(VorbisError::InvalidPacket),
            VqLookup::Implicit {
                minimum,
                delta,
                sequence_p,
                multiplicands,
            } => {
                let lv = multiplicands.len();
                if lv == 0 {
                    return Err(VorbisError::InvalidPacket);
                }
                let mut idx = entry as usize;
                let mut last = 0.0f32;
                if stride == 1 && dst.len() >= n {
                    for slot in &mut dst[..n] {
                        let mult = f32::from(multiplicands[idx % lv]);
                        idx /= lv;
                        let val = mult * *delta + *minimum + last;
                        if *sequence_p {
                            last = val;
                        }
                        *slot += val;
                    }
                    return Ok(true);
                }
                for k in 0..n {
                    let mult = f32::from(multiplicands[idx % lv]);
                    idx /= lv;
                    let val = mult * *delta + *minimum + last;
                    if *sequence_p {
                        last = val;
                    }
                    if let Some(slot) = dst.get_mut(k * stride) {
                        *slot += val;
                    }
                }
            }
            VqLookup::Explicit {
                minimum,
                delta,
                sequence_p,
                multiplicands,
            } => {
                let base = (entry as usize)
                    .checked_mul(self.dimensions)
                    .ok_or(VorbisError::InvalidPacket)?;
                let mut last = 0.0f32;
                if stride == 1 && dst.len() >= n {
                    if let Some(row) = base
                        .checked_add(n)
                        .and_then(|end| multiplicands.get(base..end))
                    {
                        for (slot, &raw) in dst[..n].iter_mut().zip(row) {
                            let val = f32::from(raw) * *delta + *minimum + last;
                            if *sequence_p {
                                last = val;
                            }
                            *slot += val;
                        }
                        return Ok(true);
                    }
                }
                for k in 0..n {
                    let mult = f32::from(
                        *multiplicands
                            .get(base + k)
                            .ok_or(VorbisError::InvalidPacket)?,
                    );
                    let val = mult * *delta + *minimum + last;
                    if *sequence_p {
                        last = val;
                    }
                    if let Some(slot) = dst.get_mut(k * stride) {
                        *slot += val;
                    }
                }
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::super::bits::BitReader;
    use super::HuffmanTree;

    fn walk_ref(nodes: &[[i32; 2]], reader: &mut BitReader<'_>) -> Option<u32> {
        let mut cursor = 0usize;
        loop {
            let bit = reader.read_bit_or_eof()?;
            let next = nodes[cursor][usize::from(bit)];
            if next < 0 {
                return Some(!next as u32);
            }
            cursor = next as usize;
        }
    }

    #[test]
    fn huffman_lut_matches_trie_walk_for_deep_and_single_trees() {
        let lengths = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 16];
        let tree = HuffmanTree::from_lengths(&lengths).unwrap();
        let data = [
            0x00u8, 0x80, 0x00, 0xFF, 0x55, 0xAA, 0x01, 0x00, 0x00, 0x00, 0x80, 0x7F, 0x3C, 0xC3,
            0x0F, 0xF0, 0x12,
        ];
        let mut r_fast = BitReader::new(&data, 0);
        let mut r_ref = BitReader::new(&data, 0);
        loop {
            let got = tree.decode_or_eof(&mut r_fast).unwrap();
            let exp = walk_ref(&tree.nodes, &mut r_ref);
            assert_eq!(got, exp);
            if got.is_none() {
                break;
            }
        }

        let single = HuffmanTree::from_lengths(&[0, 0, 1, 0]).unwrap();
        let mut rs = BitReader::new(&[0x5A, 0xC3], 0);
        for _ in 0..16 {
            assert_eq!(single.decode_or_eof(&mut rs), Ok(Some(2)));
        }
        assert_eq!(single.decode_or_eof(&mut rs), Ok(None));
    }
}
