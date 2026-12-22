//! RFC 7932 Brotli meta-block decoder.

use alloc::vec::Vec;

use crate::bit::BitReader;
use crate::context::{
    DISTANCE_CONTEXT_BITS, LITERAL_CONTEXT_BITS, context_lookup, decode_context_map,
};
use crate::dict::{DictCache, MAX_TRANSFORMED_WORD_LEN, MAX_WORD_LEN, MIN_WORD_LEN, decode_word};
use crate::error::{BrotliError, try_vec_with_capacity};
use crate::huffman::{HuffmanTable, HuffmanTreeGroup};
use crate::tables::{
    BLOCK_LEN_PREFIX, CMD_LUT, INITIAL_DIST_RB, MAX_ALLOWED_DISTANCE, NUM_BLOCK_LENGTH_CODES,
    NUM_DISTANCE_SHORT_CODES, NUM_INSERT_AND_COPY_CODES, NUM_LITERAL_CODES,
    SHORT_DIST_INDEX_OFFSET, SHORT_DIST_VALUE_OFFSET, WINDOW_GAP, decode_window_bits,
    distance_alphabet_size,
};

const LITERAL_CONTEXT_SIZE: usize = 1 << LITERAL_CONTEXT_BITS;
const MAX_BLOCK_TYPES: usize = 256;

/// Decompresses an RFC 7932 Brotli stream into a newly allocated `Vec<u8>` with no explicit
/// output limit (`usize::MAX`).
///
/// For untrusted input, prefer [`decompress_limit`].
pub fn decompress(input: &[u8]) -> Result<Vec<u8>, BrotliError> {
    decompress_limit(input, usize::MAX)
}

/// Decompresses an RFC 7932 Brotli stream, returning [`BrotliError::OutputLimitExceeded`] before
/// allocating or emitting beyond `max_output_bytes` and [`BrotliError::InvalidPadding`] if
/// trailing bytes follow the final meta-block.
pub fn decompress_limit(input: &[u8], max_output_bytes: usize) -> Result<Vec<u8>, BrotliError> {
    let mut out = Vec::new();
    let consumed = decompress_into(input, &mut out, max_output_bytes)?;
    if consumed != input.len() {
        return Err(BrotliError::InvalidPadding);
    }
    Ok(out)
}

/// Appends the decompressed bytes of an RFC 7932 Brotli stream from `input` into `out`, capping
/// total `out.len()` at `max_output_bytes`.
///
/// Returns the number of input bytes consumed up to the byte-aligned end of the final meta-block.
/// Back-references and literal contexts are confined to bytes written by this call.
pub fn decompress_into(
    input: &[u8],
    out: &mut Vec<u8>,
    max_output_bytes: usize,
) -> Result<usize, BrotliError> {
    let mut dict = DictCache::new();
    decompress_into_inner(input, out, max_output_bytes, Some(&mut dict))
}

/// Appends the decompressed bytes of an RFC 7932 Brotli stream into `out` while rejecting any
/// static-dictionary reference with [`BrotliError::InvalidDistance`].
///
/// Used to inflate the embedded static dictionary itself so a payload containing a dictionary
/// reference fails immediately instead of recursing into dictionary initialization.
pub(crate) fn decompress_into_no_dict(
    input: &[u8],
    out: &mut Vec<u8>,
    max_output_bytes: usize,
) -> Result<usize, BrotliError> {
    decompress_into_inner(input, out, max_output_bytes, None)
}

fn decompress_into_inner(
    input: &[u8],
    out: &mut Vec<u8>,
    max_output_bytes: usize,
    mut dict: Option<&mut DictCache>,
) -> Result<usize, BrotliError> {
    if out.len() > max_output_bytes {
        return Err(BrotliError::OutputLimitExceeded {
            needed: Some(out.len()),
        });
    }
    let out_base = out.len();
    let mut bits = BitReader::new(input);
    let wbits = decode_window_bits(&mut bits)?;
    let max_backward = (1usize << wbits) - WINDOW_GAP;
    let mut dist_ring = DistRing::new();

    loop {
        let header = read_metablock_header(&mut bits)?;
        match header.kind {
            MetaBlockKind::LastEmpty => {
                bits.align_byte()?;
                break;
            }
            MetaBlockKind::Metadata { skip_bytes } => {
                bits.align_byte()?;
                let _skipped = bits.read_aligned_slice(skip_bytes)?;
            }
            MetaBlockKind::Uncompressed { len } => {
                let _target = check_output_limit(out.len(), len, max_output_bytes)?;
                bits.align_byte()?;
                let slice = bits.read_aligned_slice(len)?;
                out.try_reserve_exact(len)
                    .map_err(|_| BrotliError::OutOfMemory)?;
                out.extend_from_slice(slice);
            }
            MetaBlockKind::Compressed { len } => {
                let target_len = check_output_limit(out.len(), len, max_output_bytes)?;
                decode_compressed_metablock(
                    &mut bits,
                    out,
                    out_base,
                    max_backward,
                    len,
                    target_len,
                    &mut dist_ring,
                    dict.as_deref_mut(),
                )?;
            }
        }
        if header.is_last {
            bits.align_byte()?;
            break;
        }
    }

    Ok(bits.byte_pos())
}

#[inline]
fn check_output_limit(
    current: usize,
    add: usize,
    max_output_bytes: usize,
) -> Result<usize, BrotliError> {
    let target = current
        .checked_add(add)
        .ok_or(BrotliError::OutputLimitExceeded { needed: None })?;
    if target > max_output_bytes {
        return Err(BrotliError::OutputLimitExceeded {
            needed: Some(target),
        });
    }
    Ok(target)
}

#[inline]
fn ensure_capacity(out: &mut Vec<u8>, extra: usize, target_len: usize) -> Result<(), BrotliError> {
    if out.capacity() - out.len() >= extra {
        return Ok(());
    }
    let remaining = target_len - out.len();
    let grow = out.capacity().max(64).max(extra).min(remaining);
    out.try_reserve_exact(grow)
        .map_err(|_| BrotliError::OutOfMemory)
}

enum MetaBlockKind {
    LastEmpty,
    Metadata { skip_bytes: usize },
    Uncompressed { len: usize },
    Compressed { len: usize },
}

struct MetaBlockHeader {
    is_last: bool,
    kind: MetaBlockKind,
}

fn read_metablock_header(bits: &mut BitReader<'_>) -> Result<MetaBlockHeader, BrotliError> {
    let is_last = bits.read_bits(1)? != 0;
    if is_last && bits.read_bits(1)? != 0 {
        return Ok(MetaBlockHeader {
            is_last: true,
            kind: MetaBlockKind::LastEmpty,
        });
    }
    let mnibbles_code = bits.read_bits(2)? as usize;
    if mnibbles_code == 3 {
        if bits.read_bits(1)? != 0 {
            return Err(BrotliError::InvalidHeader);
        }
        let mskiplen = bits.read_bits(2)? as usize;
        let mut skip_bytes = 0usize;
        if mskiplen != 0 {
            for i in 0..mskiplen {
                let byte = bits.read_bits(8)? as usize;
                if i + 1 == mskiplen && mskiplen > 1 && byte == 0 {
                    return Err(BrotliError::InvalidHeader);
                }
                skip_bytes |= byte << (i * 8);
            }
            skip_bytes += 1;
        }
        return Ok(MetaBlockHeader {
            is_last,
            kind: MetaBlockKind::Metadata { skip_bytes },
        });
    }

    let mnibbles = mnibbles_code + 4;
    let mut mlen = 0usize;
    for i in 0..mnibbles {
        let nibble = bits.read_bits(4)? as usize;
        if i + 1 == mnibbles && mnibbles > 4 && nibble == 0 {
            return Err(BrotliError::InvalidHeader);
        }
        mlen |= nibble << (i * 4);
    }
    mlen += 1;

    let is_uncompressed = !is_last && bits.read_bits(1)? != 0;
    let kind = if is_uncompressed {
        MetaBlockKind::Uncompressed { len: mlen }
    } else {
        MetaBlockKind::Compressed { len: mlen }
    };
    Ok(MetaBlockHeader { is_last, kind })
}

struct DistRing {
    rb: [u64; 4],
    idx: usize,
}

impl DistRing {
    fn new() -> Self {
        Self {
            rb: INITIAL_DIST_RB,
            idx: 0,
        }
    }

    #[inline]
    fn last(&self) -> u64 {
        self.rb[self.idx.wrapping_sub(1) & 3]
    }

    #[inline]
    fn short_code(&self, code: usize) -> Result<u64, BrotliError> {
        let slot = self.idx.wrapping_add(SHORT_DIST_INDEX_OFFSET[code]) & 3;
        let dist = (self.rb[slot] as i64) + i64::from(SHORT_DIST_VALUE_OFFSET[code]);
        if dist <= 0 {
            return Err(BrotliError::InvalidDistance);
        }
        Ok(dist as u64)
    }

    #[inline]
    fn push(&mut self, dist: u64) {
        self.rb[self.idx & 3] = dist;
        self.idx = self.idx.wrapping_add(1);
    }
}

enum BlockSwitch {
    Single,
    Multi {
        num_types: usize,
        prev_type: usize,
        type_tree: HuffmanTable,
        len_tree: HuffmanTable,
    },
}

struct BlockStream {
    curr_type: usize,
    remaining: u32,
    switch: BlockSwitch,
}

impl BlockStream {
    fn read(bits: &mut BitReader<'_>) -> Result<Self, BrotliError> {
        let num_types = bits.decode_var_len_uint8()? + 1;
        if num_types == 1 {
            return Ok(Self {
                curr_type: 0,
                remaining: 0,
                switch: BlockSwitch::Single,
            });
        }
        let type_tree = HuffmanTable::read(bits, num_types + 2)?;
        let len_tree = HuffmanTable::read(bits, NUM_BLOCK_LENGTH_CODES)?;
        let remaining = read_block_length(bits, &len_tree)?;
        Ok(Self {
            curr_type: 0,
            remaining,
            switch: BlockSwitch::Multi {
                num_types,
                prev_type: 1,
                type_tree,
                len_tree,
            },
        })
    }

    #[inline]
    fn num_types(&self) -> usize {
        match &self.switch {
            BlockSwitch::Single => 1,
            BlockSwitch::Multi { num_types, .. } => *num_types,
        }
    }

    #[inline]
    fn is_multi(&self) -> bool {
        matches!(self.switch, BlockSwitch::Multi { .. })
    }

    #[inline]
    fn next_type(&mut self, bits: &mut BitReader<'_>) -> Result<usize, BrotliError> {
        if self.is_multi() {
            if self.remaining == 0 {
                self.advance_block(bits)?;
            }
            self.remaining -= 1;
        }
        Ok(self.curr_type)
    }

    /// Consumes up to `want` (`>= 1`) symbols from the active block in one step, switching blocks
    /// first when a multi-block stream has `remaining == 0`.
    ///
    /// Returns `(block_type, run)` with `1 <= run <= want`.
    #[inline]
    fn take_run(
        &mut self,
        want: usize,
        bits: &mut BitReader<'_>,
    ) -> Result<(usize, usize), BrotliError> {
        debug_assert!(want >= 1);
        if !self.is_multi() {
            return Ok((self.curr_type, want));
        }
        if self.remaining == 0 {
            self.advance_block(bits)?;
        }
        let run = want.min(self.remaining as usize);
        self.remaining -= run as u32;
        Ok((self.curr_type, run))
    }

    #[cold]
    #[inline(never)]
    fn advance_block(&mut self, bits: &mut BitReader<'_>) -> Result<(), BrotliError> {
        let BlockSwitch::Multi {
            num_types,
            prev_type,
            type_tree,
            len_tree,
        } = &mut self.switch
        else {
            return Err(BrotliError::InvalidBlockLength);
        };
        let code = usize::from(type_tree.decode(bits)?);
        let mut next = match code {
            0 => *prev_type,
            1 => self.curr_type + 1,
            _ => code - 2,
        };
        if next >= *num_types {
            next -= *num_types;
        }
        *prev_type = self.curr_type;
        self.curr_type = next;
        self.remaining = read_block_length(bits, len_tree)?;
        Ok(())
    }
}

#[inline]
fn uniform_context_tree(block: &[u8; LITERAL_CONTEXT_SIZE]) -> Option<u8> {
    let first = block[0];
    block[1..]
        .iter()
        .all(|&entry| entry == first)
        .then_some(first)
}

#[inline]
fn read_block_length(bits: &mut BitReader<'_>, tree: &HuffmanTable) -> Result<u32, BrotliError> {
    let code = usize::from(tree.decode(bits)?);
    let range = BLOCK_LEN_PREFIX[code];
    let extra = bits.read_bits(u32::from(range.nbits))?;
    Ok(u32::from(range.offset) + extra)
}

#[inline]
fn decode_distance(
    bits: &mut BitReader<'_>,
    dcode: usize,
    npostfix: u32,
    ndirect: usize,
    dist_ring: &DistRing,
) -> Result<(u64, bool), BrotliError> {
    if dcode < NUM_DISTANCE_SHORT_CODES {
        return Ok((dist_ring.short_code(dcode)?, dcode == 0));
    }
    if dcode < NUM_DISTANCE_SHORT_CODES + ndirect {
        return Ok(((dcode - NUM_DISTANCE_SHORT_CODES + 1) as u64, false));
    }
    let adjusted = dcode - NUM_DISTANCE_SHORT_CODES - ndirect;
    let postfix = adjusted & ((1usize << npostfix) - 1);
    let shifted = adjusted >> npostfix;
    let nbits = (shifted as u32 >> 1) + 1;
    let extra = u64::from(bits.read_bits(nbits)?);
    let offset = (((2 + (shifted & 1)) as u64) << nbits) - 4;
    let dist = 1 + (ndirect as u64) + ((offset + extra) << npostfix) + (postfix as u64);
    Ok((dist, false))
}

fn decode_compressed_metablock(
    bits: &mut BitReader<'_>,
    out: &mut Vec<u8>,
    out_base: usize,
    max_backward: usize,
    mlen: usize,
    target_len: usize,
    dist_ring: &mut DistRing,
    mut dict: Option<&mut DictCache>,
) -> Result<(), BrotliError> {
    let mut lit_block = BlockStream::read(bits)?;
    let mut cmd_block = BlockStream::read(bits)?;
    let mut dist_block = BlockStream::read(bits)?;

    let dist_params = bits.read_bits(6)?;
    let npostfix = dist_params & 3;
    let ndirect = ((dist_params >> 2) << npostfix) as usize;

    let num_lit_types = lit_block.num_types();
    let mut ctx_modes = try_vec_with_capacity(num_lit_types)?;
    for _ in 0..num_lit_types {
        ctx_modes.push(bits.read_bits(2)? as u8);
    }

    let (num_lit_trees, lit_cmap) = decode_context_map(bits, num_lit_types << LITERAL_CONTEXT_BITS)?;
    let (num_dist_trees, dist_cmap) =
        decode_context_map(bits, dist_block.num_types() << DISTANCE_CONTEXT_BITS)?;
    let num_dist_syms = distance_alphabet_size(npostfix, ndirect);

    let lit_trees = HuffmanTreeGroup::read(bits, num_lit_trees, NUM_LITERAL_CODES)?;
    let cmd_trees = HuffmanTreeGroup::read(bits, cmd_block.num_types(), NUM_INSERT_AND_COPY_CODES)?;
    let dist_trees = HuffmanTreeGroup::read(bits, num_dist_trees, num_dist_syms)?;

    let lit_cmap_blocks = lit_cmap.as_chunks::<LITERAL_CONTEXT_SIZE>().0;
    debug_assert_eq!(lit_cmap_blocks.len(), num_lit_types);
    let mut uniform_lit_trees: [Option<u8>; MAX_BLOCK_TYPES] = [None; MAX_BLOCK_TYPES];
    if num_lit_trees == 1 {
        uniform_lit_trees[..num_lit_types].fill(Some(0));
    } else {
        for (slot, block) in uniform_lit_trees[..num_lit_types]
            .iter_mut()
            .zip(lit_cmap_blocks)
        {
            *slot = uniform_context_tree(block);
        }
    }
    let mut lit_type = lit_block.curr_type;
    let mut ctx_lut = context_lookup(ctx_modes[lit_type]);
    let mut lit_cmap_block = &lit_cmap_blocks[lit_type];
    let mut lit_uniform = uniform_lit_trees[lit_type].map(|id| lit_trees.tree(usize::from(id)));
    let mut cmd_type = cmd_block.curr_type;
    let mut cmd_tree = cmd_trees.tree(cmd_type);

    let mut word_buf = [0u8; MAX_TRANSFORMED_WORD_LEN];
    let mut meta_remaining = mlen;

    while meta_remaining > 0 {
        let bit_start = bits.bit_pos();
        let next_cmd_type = cmd_block.next_type(bits)?;
        if next_cmd_type != cmd_type {
            cmd_type = next_cmd_type;
            cmd_tree = cmd_trees.tree(cmd_type);
        }
        let cmd_code = usize::from(cmd_tree.decode(bits)?);

        let cmd = CMD_LUT[cmd_code];
        let insert_len =
            usize::from(cmd.insert_offset) + bits.read_bits(u32::from(cmd.insert_extra))? as usize;
        let copy_len =
            usize::from(cmd.copy_offset) + bits.read_bits(u32::from(cmd.copy_extra))? as usize;

        if insert_len > meta_remaining {
            return Err(BrotliError::InvalidBlockLength);
        }
        if insert_len != 0 {
            ensure_capacity(out, insert_len, target_len)?;
            let mut lit_remaining = insert_len;
            while lit_remaining > 0 {
                let (next_lit_type, run) = lit_block.take_run(lit_remaining, bits)?;
                if next_lit_type != lit_type {
                    lit_type = next_lit_type;
                    ctx_lut = context_lookup(ctx_modes[lit_type]);
                    lit_cmap_block = &lit_cmap_blocks[lit_type];
                    lit_uniform =
                        uniform_lit_trees[lit_type].map(|id| lit_trees.tree(usize::from(id)));
                }
                if let Some(tree) = lit_uniform {
                    tree.decode_literals(run, bits, out)?;
                } else {
                    // Reload `p1`/`p2` from `out` so a preceding uniform run or copy preserves the
                    // exact RFC 7932 literal context without reading before `out_base`.
                    let emitted = out.len() - out_base;
                    let mut p1 = if emitted >= 1 { out[out.len() - 1] } else { 0 };
                    let mut p2 = if emitted >= 2 { out[out.len() - 2] } else { 0 };
                    for _ in 0..run {
                        let ctx =
                            usize::from(ctx_lut[usize::from(p1)] | ctx_lut[usize::from(p2) | 256]);
                        let tree_idx =
                            usize::from(lit_cmap_block[ctx & (LITERAL_CONTEXT_SIZE - 1)]);
                        let lit = lit_trees.decode(tree_idx, bits)? as u8;
                        out.push(lit);
                        p2 = p1;
                        p1 = lit;
                    }
                }
                lit_remaining -= run;
            }
            meta_remaining -= insert_len;
            if meta_remaining == 0 {
                break;
            }
        }

        let (dist, is_code0) = if cmd.implicit_distance {
            (dist_ring.last(), true)
        } else {
            let dist_type = dist_block.next_type(bits)?;
            let dctx = usize::from(cmd.dist_context);
            let dtree_idx = usize::from(dist_cmap[(dist_type << DISTANCE_CONTEXT_BITS) + dctx]);
            let dcode = usize::from(dist_trees.decode(dtree_idx, bits)?);
            decode_distance(bits, dcode, npostfix, ndirect, dist_ring)?
        };

        let max_dist = (out.len() - out_base).min(max_backward);
        if dist <= max_dist as u64 {
            if copy_len > meta_remaining {
                return Err(BrotliError::InvalidBlockLength);
            }
            if !is_code0 {
                dist_ring.push(dist);
            }
            ensure_capacity(out, copy_len, target_len)?;
            let dist_usize = dist as usize;
            let start = out.len() - dist_usize;
            if dist_usize >= copy_len {
                out.extend_from_within(start..start + copy_len);
            } else if dist_usize == 1 {
                let byte = out[start];
                out.resize(out.len() + copy_len, byte);
            } else {
                let mut avail = dist_usize;
                let mut remaining = copy_len;
                while remaining > avail {
                    out.extend_from_within(start..start + avail);
                    remaining -= avail;
                    avail <<= 1;
                }
                out.extend_from_within(start..start + remaining);
            }
            meta_remaining -= copy_len;
        } else {
            if dist > MAX_ALLOWED_DISTANCE || !(MIN_WORD_LEN..=MAX_WORD_LEN).contains(&copy_len) {
                return Err(BrotliError::InvalidDistance);
            }
            let Some(dict_cache) = dict.as_deref_mut() else {
                return Err(BrotliError::InvalidDistance);
            };
            let word_id = (dist - (max_dist as u64) - 1) as usize;
            let word_len = decode_word(copy_len, word_id, &mut word_buf, dict_cache)?;
            if word_len == 0 && insert_len == 0 && bits.bit_pos() == bit_start {
                return Err(BrotliError::InvalidBlockLength);
            }
            if word_len > meta_remaining {
                return Err(BrotliError::InvalidBlockLength);
            }
            ensure_capacity(out, word_len, target_len)?;
            out.extend_from_slice(&word_buf[..word_len]);
            meta_remaining -= word_len;
        }
    }

    Ok(())
}
