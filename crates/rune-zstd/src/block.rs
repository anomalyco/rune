//! RFC 8878 block decoding (Raw, RLE, and Compressed: literals, sequences, and repeat offsets).

use alloc::vec::Vec;

use crate::error::{ZstdError, try_reserve_exact_cap, try_reserve_exact_len};
use crate::fse::{
    FseEntry, FseTable, LL_BASE, LL_BITS, MAX_LL_LOG, MAX_LL_SYM, MAX_ML_LOG, MAX_ML_SYM,
    MAX_OF_LOG, MAX_OF_SYM, ML_BASE, ML_BITS, PredefDecTables, RevBitReader,
};
use crate::huffman::HuffTable;

/// RFC 8878 section 3.1.1.2 block type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BlockType {
    Raw,
    Rle,
    Compressed,
}

/// Parsed 3-byte RFC 8878 block header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct BlockHeader {
    pub(crate) last: bool,
    pub(crate) kind: BlockType,
    pub(crate) size: usize,
}

impl BlockHeader {
    pub(crate) fn parse(bytes: [u8; 3], max_block_size: usize) -> Result<Self, ZstdError> {
        let bh = u32::from(bytes[0]) | (u32::from(bytes[1]) << 8) | (u32::from(bytes[2]) << 16);
        let last = (bh & 1) != 0;
        let kind = match (bh >> 1) & 3 {
            0 => BlockType::Raw,
            1 => BlockType::Rle,
            2 => BlockType::Compressed,
            _ => return Err(ZstdError::InvalidBlockType),
        };
        let size = (bh >> 3) as usize;
        if size > max_block_size {
            return Err(ZstdError::BlockSizeTooLarge {
                block_size: size,
                max_block_size,
            });
        }
        Ok(Self { last, kind, size })
    }

    /// Number of compressed payload bytes immediately following this header.
    #[inline]
    pub(crate) fn payload_len(self) -> usize {
        match self.kind {
            BlockType::Rle => 1,
            BlockType::Raw | BlockType::Compressed => self.size,
        }
    }
}

#[derive(Clone, Debug)]
enum SeqTable {
    Predef,
    Rle(u8),
    Custom(FseTable),
}

#[derive(Clone, Copy)]
enum TableView<'a> {
    Rle(u8),
    Table { log: u8, entries: &'a [FseEntry] },
}

impl<'a> TableView<'a> {
    fn from_slot(
        slot: Option<&'a SeqTable>,
        predef: Option<&'a FseTable>,
    ) -> Result<Self, ZstdError> {
        match slot {
            Some(SeqTable::Rle(sym)) => Ok(Self::Rle(*sym)),
            Some(SeqTable::Custom(t)) => Ok(Self::Table {
                log: t.accuracy_log,
                entries: &t.entries,
            }),
            Some(SeqTable::Predef) => {
                let t = predef.ok_or(ZstdError::MissingSequenceTable)?;
                Ok(Self::Table {
                    log: t.accuracy_log,
                    entries: &t.entries,
                })
            }
            None => Err(ZstdError::MissingSequenceTable),
        }
    }

    #[inline]
    fn accuracy_log(self) -> u8 {
        match self {
            Self::Rle(_) => 0,
            Self::Table { log, .. } => log,
        }
    }

    #[inline]
    fn entry(self, idx: usize) -> Option<FseEntry> {
        match self {
            Self::Rle(symbol) => Some(FseEntry {
                symbol,
                nb_bits: 0,
                baseline: 0,
            }),
            Self::Table { entries, .. } => entries.get(idx).copied(),
        }
    }
}

/// Per-frame decoder entropy tables and repeat offsets (persisted across blocks, reset per frame).
#[derive(Clone, Debug)]
pub(crate) struct FrameState {
    huff: Option<HuffTable>,
    ll: Option<SeqTable>,
    of: Option<SeqTable>,
    ml: Option<SeqTable>,
    rep: [usize; 3],
}

impl FrameState {
    pub(crate) const fn new() -> Self {
        Self {
            huff: None,
            ll: None,
            of: None,
            ml: None,
            rep: [1, 4, 8],
        }
    }
}

/// Decodes one RFC 8878 block whose exact [`BlockHeader::payload_len`] bytes are in `payload`.
///
/// Appends decoded bytes to `out`, enforcing both `max_block_size` and `max_output_bytes`
/// (relative to `prior_total` bytes already emitted across the stream). Back-references are
/// restricted to `out[frame_start..]` and `<= window_size`. Returns the byte count emitted.
pub(crate) fn decode_block(
    header: BlockHeader,
    payload: &[u8],
    window_size: u64,
    max_block_size: usize,
    frame_start: usize,
    prior_total: usize,
    max_output_bytes: usize,
    state: &mut FrameState,
    literals: &mut Vec<u8>,
    predef: &mut Option<PredefDecTables>,
    out: &mut Vec<u8>,
) -> Result<usize, ZstdError> {
    match header.kind {
        BlockType::Raw => {
            if payload.len() < header.size {
                return Err(ZstdError::UnexpectedEof);
            }
            reserve_emit(out, 0, header.size, max_block_size, prior_total, max_output_bytes)?;
            out.extend_from_slice(&payload[..header.size]);
            Ok(header.size)
        }
        BlockType::Rle => {
            let Some(&byte) = payload.first() else {
                return Err(ZstdError::UnexpectedEof);
            };
            reserve_emit(out, 0, header.size, max_block_size, prior_total, max_output_bytes)?;
            out.resize(out.len() + header.size, byte);
            Ok(header.size)
        }
        BlockType::Compressed => {
            if payload.len() < header.size {
                return Err(ZstdError::UnexpectedEof);
            }
            let block = &payload[..header.size];
            let lit_used = decode_literals(block, max_block_size, &mut state.huff, literals)?;
            let Some(seq_section) = block.get(lit_used..) else {
                return Err(ZstdError::InvalidLiterals);
            };
            decode_sequences(
                seq_section,
                literals,
                state,
                predef,
                frame_start,
                window_size,
                max_block_size,
                prior_total,
                max_output_bytes,
                out,
            )
        }
    }
}

#[inline]
fn reserve_emit(
    out: &mut Vec<u8>,
    block_emitted: usize,
    add: usize,
    max_block_size: usize,
    prior_total: usize,
    max_output_bytes: usize,
) -> Result<usize, ZstdError> {
    let new_block = block_emitted
        .checked_add(add)
        .ok_or(ZstdError::BlockSizeTooLarge {
            block_size: usize::MAX,
            max_block_size,
        })?;
    if new_block > max_block_size {
        return Err(ZstdError::BlockSizeTooLarge {
            block_size: new_block,
            max_block_size,
        });
    }
    let new_total = prior_total
        .checked_add(new_block)
        .ok_or(ZstdError::OutputLimitExceeded { needed: None })?;
    if new_total > max_output_bytes {
        return Err(ZstdError::OutputLimitExceeded {
            needed: Some(new_total),
        });
    }
    let rem_block = max_block_size - block_emitted;
    let rem_total = max_output_bytes - prior_total - block_emitted;
    let cap = out.len().saturating_add(rem_block.min(rem_total));
    try_reserve_exact_cap(out, add, cap)?;
    Ok(new_block)
}

fn decode_literals(
    block: &[u8],
    max_block_size: usize,
    huff_slot: &mut Option<HuffTable>,
    literals: &mut Vec<u8>,
) -> Result<usize, ZstdError> {
    literals.clear();
    let Some(&h0) = block.first() else {
        return Err(ZstdError::InvalidLiterals);
    };
    let lit_type = h0 & 3;
    let size_fmt = (h0 >> 2) & 3;
    if lit_type <= 1 {
        let (regen, hdr_len): (usize, usize) = match size_fmt {
            0 | 2 => (usize::from(h0 >> 3), 1usize),
            1 => {
                let b = block.get(..2).ok_or(ZstdError::InvalidLiterals)?;
                (usize::from((u16::from_le_bytes([b[0], b[1]]) >> 4) & 0x0FFF), 2usize)
            }
            _ => {
                let b = block.get(..3).ok_or(ZstdError::InvalidLiterals)?;
                let v = u32::from(b[0]) | (u32::from(b[1]) << 8) | (u32::from(b[2]) << 16);
                (((v >> 4) & 0x0F_FFFF) as usize, 3usize)
            }
        };
        if regen > max_block_size {
            return Err(ZstdError::BlockSizeTooLarge {
                block_size: regen,
                max_block_size,
            });
        }
        if lit_type == 0 {
            let end = hdr_len.checked_add(regen).ok_or(ZstdError::InvalidLiterals)?;
            let src = block.get(hdr_len..end).ok_or(ZstdError::InvalidLiterals)?;
            try_reserve_exact_len(literals, regen)?;
            literals.extend_from_slice(src);
            return Ok(end);
        }
        let &byte = block.get(hdr_len).ok_or(ZstdError::InvalidLiterals)?;
        try_reserve_exact_len(literals, regen)?;
        literals.resize(regen, byte);
        return Ok(hdr_len + 1);
    }

    let (single_stream, regen, comp, hdr_len): (bool, usize, usize, usize) = match size_fmt {
        0 | 1 => {
            let b = block.get(..3).ok_or(ZstdError::InvalidLiterals)?;
            let v = (u32::from(b[0]) | (u32::from(b[1]) << 8) | (u32::from(b[2]) << 16)) >> 4;
            (size_fmt == 0, (v & 0x3FF) as usize, ((v >> 10) & 0x3FF) as usize, 3usize)
        }
        2 => {
            let b = block.get(..4).ok_or(ZstdError::InvalidLiterals)?;
            let v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) >> 4;
            (false, (v & 0x3FFF) as usize, ((v >> 14) & 0x3FFF) as usize, 4usize)
        }
        _ => {
            let b = block.get(..5).ok_or(ZstdError::InvalidLiterals)?;
            let v = (u64::from(b[0])
                | (u64::from(b[1]) << 8)
                | (u64::from(b[2]) << 16)
                | (u64::from(b[3]) << 24)
                | (u64::from(b[4]) << 32))
                >> 4;
            (false, (v & 0x03_FFFF) as usize, ((v >> 18) & 0x03_FFFF) as usize, 5usize)
        }
    };
    if regen > max_block_size {
        return Err(ZstdError::BlockSizeTooLarge {
            block_size: regen,
            max_block_size,
        });
    }
    let end = hdr_len.checked_add(comp).ok_or(ZstdError::InvalidLiterals)?;
    let payload = block.get(hdr_len..end).ok_or(ZstdError::InvalidLiterals)?;
    let stream_start = if lit_type == 2 {
        let (table, used) = HuffTable::read(payload)?;
        *huff_slot = Some(table);
        used
    } else {
        if huff_slot.is_none() {
            return Err(ZstdError::MissingHuffmanTable);
        }
        0
    };
    let table = huff_slot.as_ref().ok_or(ZstdError::MissingHuffmanTable)?;
    let streams = payload
        .get(stream_start..)
        .ok_or(ZstdError::InvalidHuffmanTable)?;
    try_reserve_exact_len(literals, regen)?;
    if single_stream {
        table.decode_stream(streams, literals, regen)?;
    } else {
        table.decode_four_streams(streams, literals, regen)?;
    }
    Ok(end)
}

fn load_seq_table(
    mode: u8,
    input: &[u8],
    slot: &mut Option<SeqTable>,
    max_sym: usize,
    max_log: u8,
) -> Result<usize, ZstdError> {
    match mode {
        0 => {
            *slot = Some(SeqTable::Predef);
            Ok(0)
        }
        1 => {
            let &sym = input.first().ok_or(ZstdError::InvalidSequences)?;
            if usize::from(sym) > max_sym {
                return Err(ZstdError::InvalidSequences);
            }
            *slot = Some(SeqTable::Rle(sym));
            Ok(1)
        }
        2 => {
            let (table, used) = FseTable::read(input, max_sym, max_log)?;
            *slot = Some(SeqTable::Custom(table));
            Ok(used)
        }
        _ => {
            if slot.is_none() {
                return Err(ZstdError::MissingSequenceTable);
            }
            Ok(0)
        }
    }
}

/// Applies RFC 8878 section 3.1.1.5 repeat-offset rules and returns the resolved match offset.
#[inline]
fn resolve_offset(rep: &mut [usize; 3], of_val: usize, lit_len: usize) -> Result<usize, ZstdError> {
    if of_val > 3 {
        let off = of_val - 3;
        *rep = [off, rep[0], rep[1]];
        return Ok(off);
    }
    let idx = (of_val - 1) + usize::from(lit_len == 0);
    if idx == 3 {
        let Some(off) = rep[0].checked_sub(1).filter(|&v| v > 0) else {
            return Err(ZstdError::InvalidOffset);
        };
        *rep = [off, rep[0], rep[1]];
        Ok(off)
    } else {
        let off = rep[idx];
        if idx == 1 {
            rep.swap(0, 1);
        } else if idx == 2 {
            *rep = [rep[2], rep[0], rep[1]];
        }
        Ok(off)
    }
}

fn decode_sequences(
    section: &[u8],
    literals: &[u8],
    state: &mut FrameState,
    predef: &mut Option<PredefDecTables>,
    frame_start: usize,
    window_size: u64,
    max_block_size: usize,
    prior_total: usize,
    max_output_bytes: usize,
    out: &mut Vec<u8>,
) -> Result<usize, ZstdError> {
    let Some(&b0) = section.first() else {
        return Err(ZstdError::InvalidSequences);
    };
    let (num_seq, mut pos) = if b0 == 0 {
        (0usize, 1)
    } else if b0 < 128 {
        (usize::from(b0), 1)
    } else if b0 < 255 {
        let &b1 = section.get(1).ok_or(ZstdError::InvalidSequences)?;
        (((usize::from(b0) - 128) << 8) + usize::from(b1), 2)
    } else {
        let b = section.get(1..3).ok_or(ZstdError::InvalidSequences)?;
        (usize::from(b[0]) + (usize::from(b[1]) << 8) + 0x7F00, 3)
    };
    if num_seq == 0 {
        if section.len() != 1 {
            return Err(ZstdError::InvalidSequences);
        }
        let emitted = reserve_emit(
            out,
            0,
            literals.len(),
            max_block_size,
            prior_total,
            max_output_bytes,
        )?;
        out.extend_from_slice(literals);
        return Ok(emitted);
    }

    let &modes = section.get(pos).ok_or(ZstdError::InvalidSequences)?;
    pos += 1;
    if (modes & 3) != 0 {
        return Err(ZstdError::InvalidSequences);
    }
    pos += load_seq_table((modes >> 6) & 3, &section[pos..], &mut state.ll, MAX_LL_SYM, MAX_LL_LOG)?;
    pos += load_seq_table((modes >> 4) & 3, &section[pos..], &mut state.of, MAX_OF_SYM, MAX_OF_LOG)?;
    pos += load_seq_table((modes >> 2) & 3, &section[pos..], &mut state.ml, MAX_ML_SYM, MAX_ML_LOG)?;

    if (matches!(state.ll, Some(SeqTable::Predef))
        || matches!(state.of, Some(SeqTable::Predef))
        || matches!(state.ml, Some(SeqTable::Predef)))
        && predef.is_none()
    {
        *predef = Some(PredefDecTables::new()?);
    }
    let predef_ref = predef.as_ref();
    let ll_tbl = TableView::from_slot(state.ll.as_ref(), predef_ref.map(|t| &t.ll))?;
    let of_tbl = TableView::from_slot(state.of.as_ref(), predef_ref.map(|t| &t.of))?;
    let ml_tbl = TableView::from_slot(state.ml.as_ref(), predef_ref.map(|t| &t.ml))?;

    let bitstream = section.get(pos..).ok_or(ZstdError::InvalidSequences)?;
    let mut br = RevBitReader::new(bitstream)?;
    let mut ll_s = br.read_bits(ll_tbl.accuracy_log())? as usize;
    let mut of_s = br.read_bits(of_tbl.accuracy_log())? as usize;
    let mut ml_s = br.read_bits(ml_tbl.accuracy_log())? as usize;
    let mut lit_pos = 0usize;
    let mut block_emitted = 0usize;

    for i in 0..num_seq {
        let ll_e = ll_tbl.entry(ll_s).ok_or(ZstdError::InvalidSequences)?;
        let of_e = of_tbl.entry(of_s).ok_or(ZstdError::InvalidSequences)?;
        let ml_e = ml_tbl.entry(ml_s).ok_or(ZstdError::InvalidSequences)?;
        let of_code = of_e.symbol;
        let ml_code = usize::from(ml_e.symbol);
        let ll_code = usize::from(ll_e.symbol);
        if of_code > 31 || ml_code >= ML_BASE.len() || ll_code >= LL_BASE.len() {
            return Err(ZstdError::InvalidSequences);
        }
        let of_extra = br.read_bits(of_code)?;
        let ml_extra = br.read_bits(ML_BITS[ml_code])?;
        let ll_extra = br.read_bits(LL_BITS[ll_code])?;
        if i + 1 < num_seq {
            ll_s = usize::from(ll_e.baseline) + br.read_bits(ll_e.nb_bits)? as usize;
            ml_s = usize::from(ml_e.baseline) + br.read_bits(ml_e.nb_bits)? as usize;
            of_s = usize::from(of_e.baseline) + br.read_bits(of_e.nb_bits)? as usize;
        }
        let lit_len = (LL_BASE[ll_code] + ll_extra) as usize;
        let match_len = (ML_BASE[ml_code] + ml_extra) as usize;
        let of_val_u64 = (1u64 << of_code) + u64::from(of_extra);
        let of_val = usize::try_from(of_val_u64).map_err(|_| ZstdError::InvalidOffset)?;
        let offset = resolve_offset(&mut state.rep, of_val, lit_len)?;

        let lit_end = lit_pos.checked_add(lit_len).ok_or(ZstdError::InvalidSequences)?;
        let lit_slice = literals.get(lit_pos..lit_end).ok_or(ZstdError::InvalidSequences)?;
        lit_pos = lit_end;

        let step_emit = lit_len.checked_add(match_len).ok_or(ZstdError::BlockSizeTooLarge {
            block_size: usize::MAX,
            max_block_size,
        })?;
        block_emitted = reserve_emit(
            out,
            block_emitted,
            step_emit,
            max_block_size,
            prior_total,
            max_output_bytes,
        )?;
        out.extend_from_slice(lit_slice);
        if offset == 0 || offset > out.len() - frame_start || (offset as u64) > window_size {
            return Err(ZstdError::InvalidOffset);
        }
        let match_start = out.len() - offset;
        if offset >= match_len {
            out.extend_from_within(match_start..match_start + match_len);
        } else {
            for k in 0..match_len {
                let b = out[match_start + k];
                out.push(b);
            }
        }
    }
    if br.remaining() != 0 {
        return Err(ZstdError::TrailingBitstream);
    }
    let rem = &literals[lit_pos..];
    if !rem.is_empty() {
        block_emitted = reserve_emit(
            out,
            block_emitted,
            rem.len(),
            max_block_size,
            prior_total,
            max_output_bytes,
        )?;
        out.extend_from_slice(rem);
    }
    Ok(block_emitted)
}
