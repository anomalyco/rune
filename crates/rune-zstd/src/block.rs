//! RFC 8878 block decoding (Raw, RLE, and Compressed: literals, sequences, and repeat offsets).

use alloc::vec::Vec;

use crate::error::{ZstdError, try_reserve_exact_cap, try_reserve_exact_len};
use crate::fse::{
    FseEntry, FseTable, LL_BASE, LL_BITS, MAX_FSE_LOG, MAX_LL_LOG, MAX_LL_SYM, MAX_ML_LOG,
    MAX_ML_SYM, MAX_OF_LOG, MAX_OF_SYM, ML_BASE, ML_BITS, PREDEF_LL_LOG, PREDEF_ML_LOG,
    PREDEF_OF_LOG, PredefDecTables, RevBitReader,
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

/// Minimum buffered bits guaranteed by [`RevBitReader::refill_56`] when `can_fast_refill` holds.
const REFILL_56_MIN_BITS: u8 = 57;

/// Pre-baked sequence FSE entry fusing the resolved value baseline and extra-bit width with the
/// next-state transition. RLE uses a single entry with `nb_bits = 0` and `next_base = 0` so the
/// hot loop indexes a uniform `&[SeqDecEntry]` without per-step mode tags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct SeqDecEntry {
    val_base: u32,
    next_base: u16,
    ext_bits: u8,
    nb_bits: u8,
}

impl SeqDecEntry {
    const EMPTY: Self = Self { val_base: 0, next_base: 0, ext_bits: 0, nb_bits: 0 };
}

const fn bake_predef_len<const N: usize>(
    entries: &[FseEntry],
    bases: &[u32],
    bits: &[u8],
    log: u8,
) -> [SeqDecEntry; N] {
    assert!(entries.len() == N && bases.len() == bits.len());
    let mut out = [SeqDecEntry::EMPTY; N];
    let mut i = 0usize;
    while i < N {
        let e = entries[i];
        let sym = e.symbol as usize;
        assert!(sym < bases.len() && bits[sym] <= 16);
        assert!(e.nb_bits <= log && e.baseline as usize + (1usize << e.nb_bits) <= N);
        out[i] = SeqDecEntry {
            val_base: bases[sym],
            next_base: e.baseline,
            ext_bits: bits[sym],
            nb_bits: e.nb_bits,
        };
        i += 1;
    }
    out
}

const fn bake_predef_of<const N: usize>(entries: &[FseEntry], log: u8) -> [SeqDecEntry; N] {
    assert!(entries.len() == N);
    let mut out = [SeqDecEntry::EMPTY; N];
    let mut i = 0usize;
    while i < N {
        let e = entries[i];
        assert!(e.symbol as usize <= MAX_OF_SYM);
        assert!(e.nb_bits <= log && e.baseline as usize + (1usize << e.nb_bits) <= N);
        out[i] = SeqDecEntry {
            val_base: 1u32 << e.symbol,
            next_base: e.baseline,
            ext_bits: e.symbol,
            nb_bits: e.nb_bits,
        };
        i += 1;
    }
    out
}

/// Pre-baked predefined sequence tables in `static` `.rodata` (one copy per table, runtime-indexed).
static PREDEF_LL_SEQ: [SeqDecEntry; 1 << PREDEF_LL_LOG] =
    bake_predef_len(PredefDecTables::LL, &LL_BASE, &LL_BITS, PREDEF_LL_LOG);
static PREDEF_OF_SEQ: [SeqDecEntry; 1 << PREDEF_OF_LOG] =
    bake_predef_of(PredefDecTables::OF, PREDEF_OF_LOG);
static PREDEF_ML_SEQ: [SeqDecEntry; 1 << PREDEF_ML_LOG] =
    bake_predef_len(PredefDecTables::ML, &ML_BASE, &ML_BITS, PREDEF_ML_LOG);

#[derive(Clone, Copy)]
enum SeqKind {
    Ll,
    Of,
    Ml,
}

impl SeqKind {
    #[inline]
    fn limits(self) -> (usize, u8) {
        match self {
            Self::Ll => (MAX_LL_SYM, MAX_LL_LOG),
            Self::Of => (MAX_OF_SYM, MAX_OF_LOG),
            Self::Ml => (MAX_ML_SYM, MAX_ML_LOG),
        }
    }

    #[inline]
    fn bake(self, e: FseEntry) -> Result<SeqDecEntry, ZstdError> {
        let sym = usize::from(e.symbol);
        let (val_base, ext_bits) = match self {
            Self::Ll if sym <= MAX_LL_SYM => (LL_BASE[sym], LL_BITS[sym]),
            Self::Of if sym <= MAX_OF_SYM => (1u32 << e.symbol, e.symbol),
            Self::Ml if sym <= MAX_ML_SYM => (ML_BASE[sym], ML_BITS[sym]),
            _ => return Err(ZstdError::InvalidSequences),
        };
        Ok(SeqDecEntry { val_base, next_base: e.baseline, ext_bits, nb_bits: e.nb_bits })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SeqActive {
    None,
    Predef,
    Rle,
    Custom,
}

#[derive(Clone, Debug)]
struct SeqSlot {
    active: SeqActive,
    log: u8,
    rle: [SeqDecEntry; 1],
    custom: Vec<SeqDecEntry>,
}

impl SeqSlot {
    const fn new() -> Self {
        Self { active: SeqActive::None, log: 0, rle: [SeqDecEntry::EMPTY], custom: Vec::new() }
    }

    #[inline]
    fn view(
        &self,
        predef_log: u8,
        predef: &'static [SeqDecEntry],
    ) -> Result<(u8, &[SeqDecEntry]), ZstdError> {
        match self.active {
            SeqActive::None => Err(ZstdError::MissingSequenceTable),
            SeqActive::Predef => Ok((predef_log, predef)),
            SeqActive::Rle => Ok((0, &self.rle)),
            SeqActive::Custom => Ok((self.log, &self.custom)),
        }
    }
}

/// Per-frame decoder entropy tables and repeat offsets (persisted across blocks, reset per frame).
#[derive(Clone, Debug)]
pub(crate) struct FrameState {
    pub(crate) huff: HuffTable,
    ll: SeqSlot,
    of: SeqSlot,
    ml: SeqSlot,
    rep: [usize; 3],
}

impl FrameState {
    pub(crate) const fn new() -> Self {
        Self {
            huff: HuffTable::new(),
            ll: SeqSlot::new(),
            of: SeqSlot::new(),
            ml: SeqSlot::new(),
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
    _predef: &mut Option<PredefDecTables>,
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
    huff: &mut HuffTable,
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
        huff.read_into(payload)?
    } else {
        if huff.is_empty() {
            return Err(ZstdError::MissingHuffmanTable);
        }
        0
    };
    let streams = payload
        .get(stream_start..)
        .ok_or(ZstdError::InvalidHuffmanTable)?;
    try_reserve_exact_len(literals, regen)?;
    if single_stream {
        huff.decode_stream(streams, literals, regen)?;
    } else {
        huff.decode_four_streams(streams, literals, regen)?;
    }
    Ok(end)
}

fn load_seq_table(
    mode: u8,
    input: &[u8],
    slot: &mut SeqSlot,
    kind: SeqKind,
) -> Result<usize, ZstdError> {
    match mode {
        0 => {
            slot.active = SeqActive::Predef;
            slot.log = 0;
            Ok(0)
        }
        1 => {
            let &symbol = input.first().ok_or(ZstdError::InvalidSequences)?;
            slot.rle[0] = kind.bake(FseEntry { symbol, nb_bits: 0, baseline: 0 })?;
            slot.log = 0;
            slot.active = SeqActive::Rle;
            Ok(1)
        }
        2 => {
            let (max_sym, max_log) = kind.limits();
            let mut raw = [FseEntry::default(); 1 << MAX_FSE_LOG];
            let (log, used) = FseTable::read_into(input, max_sym, max_log, &mut raw)?;
            let size = 1usize << log;
            for &e in &raw[..size] {
                if usize::from(e.symbol) > max_sym
                    || e.nb_bits > log
                    || usize::from(e.baseline) + (1usize << e.nb_bits) > size
                {
                    return Err(ZstdError::InvalidFseTable);
                }
            }
            if slot.custom.capacity() < size {
                slot.custom
                    .try_reserve_exact(size - slot.custom.len())
                    .map_err(|_| ZstdError::OutOfMemory)?;
            }
            slot.custom.clear();
            for &e in &raw[..size] {
                slot.custom.push(kind.bake(e)?);
            }
            slot.log = log;
            slot.active = SeqActive::Custom;
            Ok(used)
        }
        _ => {
            if slot.active == SeqActive::None {
                return Err(ZstdError::MissingSequenceTable);
            }
            Ok(0)
        }
    }
}

#[inline(always)]
fn read_buffered(br: &mut RevBitReader<'_>, n: u8) -> u32 {
    if n == 0 {
        return 0;
    }
    let val = br.peek_buffered(n);
    br.consume_buffered(n);
    val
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
    pos += load_seq_table((modes >> 6) & 3, &section[pos..], &mut state.ll, SeqKind::Ll)?;
    pos += load_seq_table((modes >> 4) & 3, &section[pos..], &mut state.of, SeqKind::Of)?;
    pos += load_seq_table((modes >> 2) & 3, &section[pos..], &mut state.ml, SeqKind::Ml)?;

    let (ll_log, ll_tbl) = state.ll.view(PREDEF_LL_LOG, &PREDEF_LL_SEQ)?;
    let (of_log, of_tbl) = state.of.view(PREDEF_OF_LOG, &PREDEF_OF_SEQ)?;
    let (ml_log, ml_tbl) = state.ml.view(PREDEF_ML_LOG, &PREDEF_ML_SEQ)?;
    // `ll_log + ml_log + of_log <= 9 + 9 + 8 = 26`, so `max_fast_ext` is in `31..=57`.
    let max_fast_ext = REFILL_56_MIN_BITS - (ll_log + ml_log + of_log);

    let bitstream = section.get(pos..).ok_or(ZstdError::InvalidSequences)?;
    let mut br = RevBitReader::new(bitstream)?;
    let mut ll_s = br.read_bits(ll_log)? as usize;
    let mut of_s = br.read_bits(of_log)? as usize;
    let mut ml_s = br.read_bits(ml_log)? as usize;
    let mut lit_pos = 0usize;
    let mut block_emitted = 0usize;
    let max_emit = max_block_size.min(max_output_bytes.saturating_sub(prior_total));
    let max_out = out.len().saturating_add(max_emit);
    let mut fast_limit = out.capacity().min(max_out);

    for i in 0..num_seq {
        let ll_e = ll_tbl[ll_s];
        let of_e = of_tbl[of_s];
        let ml_e = ml_tbl[ml_s];
        // `ext_bits <= 31 + 16 + 16 = 63` (cannot overflow `u8`).
        let ext_bits = of_e.ext_bits + ml_e.ext_bits + ll_e.ext_bits;
        let (of_extra, ml_extra, ll_extra) = if br.can_fast_refill() && ext_bits <= max_fast_ext {
            // `refill_56` guarantees >= 57 buffered bits; `ext_bits + nb_bits` sum is `<= 57`.
            br.refill_56();
            let of_x = read_buffered(&mut br, of_e.ext_bits);
            let ml_x = read_buffered(&mut br, ml_e.ext_bits);
            let ll_x = read_buffered(&mut br, ll_e.ext_bits);
            if i + 1 < num_seq {
                ll_s = usize::from(ll_e.next_base) + read_buffered(&mut br, ll_e.nb_bits) as usize;
                ml_s = usize::from(ml_e.next_base) + read_buffered(&mut br, ml_e.nb_bits) as usize;
                of_s = usize::from(of_e.next_base) + read_buffered(&mut br, of_e.nb_bits) as usize;
            }
            (of_x, ml_x, ll_x)
        } else {
            let of_x = br.read_bits(of_e.ext_bits)?;
            let ml_x = br.read_bits(ml_e.ext_bits)?;
            let ll_x = br.read_bits(ll_e.ext_bits)?;
            if i + 1 < num_seq {
                ll_s = usize::from(ll_e.next_base) + br.read_bits(ll_e.nb_bits)? as usize;
                ml_s = usize::from(ml_e.next_base) + br.read_bits(ml_e.nb_bits)? as usize;
                of_s = usize::from(of_e.next_base) + br.read_bits(of_e.nb_bits)? as usize;
            }
            (of_x, ml_x, ll_x)
        };
        let lit_len = (ll_e.val_base + ll_extra) as usize;
        let match_len = (ml_e.val_base + ml_extra) as usize;
        let of_val_u64 = u64::from(of_e.val_base) + u64::from(of_extra);
        let of_val = usize::try_from(of_val_u64).map_err(|_| ZstdError::InvalidOffset)?;
        let offset = resolve_offset(&mut state.rep, of_val, lit_len)?;

        let lit_end = lit_pos.checked_add(lit_len).ok_or(ZstdError::InvalidSequences)?;
        let lit_slice = literals.get(lit_pos..lit_end).ok_or(ZstdError::InvalidSequences)?;
        lit_pos = lit_end;

        let step_emit = lit_len.checked_add(match_len).ok_or(ZstdError::BlockSizeTooLarge {
            block_size: usize::MAX,
            max_block_size,
        })?;
        if fast_limit - out.len() < step_emit {
            block_emitted = reserve_emit(
                out,
                block_emitted,
                step_emit,
                max_block_size,
                prior_total,
                max_output_bytes,
            )?;
            fast_limit = out.capacity().min(max_out);
        } else {
            block_emitted += step_emit;
        }
        out.extend_from_slice(lit_slice);
        if offset == 0 || offset > out.len() - frame_start || (offset as u64) > window_size {
            return Err(ZstdError::InvalidOffset);
        }
        let match_start = out.len() - offset;
        if offset >= match_len {
            out.extend_from_within(match_start..match_start + match_len);
        } else if offset == 1 {
            let byte = out[match_start];
            out.resize(out.len() + match_len, byte);
        } else {
            // Overlapping match (`1 < offset < match_len`): exponential doubling (`O(log len)`).
            let mut avail = offset;
            let mut remaining = match_len;
            while remaining > avail {
                out.extend_from_within(match_start..match_start + avail);
                remaining -= avail;
                avail <<= 1;
            }
            out.extend_from_within(match_start..match_start + remaining);
        }
    }
    if !br.is_empty() {
        return Err(ZstdError::TrailingBitstream);
    }
    let rem = &literals[lit_pos..];
    if !rem.is_empty() {
        if fast_limit - out.len() < rem.len() {
            block_emitted = reserve_emit(
                out,
                block_emitted,
                rem.len(),
                max_block_size,
                prior_total,
                max_output_bytes,
            )?;
        } else {
            block_emitted += rem.len();
        }
        out.extend_from_slice(rem);
    }
    Ok(block_emitted)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fse::{RevBitWriter, ll_code_and_extra, ml_code_and_extra, of_code_and_extra};

    fn rle_seq_section(lit_len: usize, offset: usize, match_len: usize, extra_zero_bits: u8) -> Vec<u8> {
        let (ll_code, ll_extra, ll_bits) = ll_code_and_extra(lit_len);
        let (of_code, of_extra, of_bits) = of_code_and_extra(offset + 3);
        let (ml_code, ml_extra, ml_bits) = ml_code_and_extra(match_len);
        // num_seq = 1; modes: LL=RLE, OF=RLE, ML=RLE.
        let mut section = alloc::vec![1, (1 << 6) | (1 << 4) | (1 << 2), ll_code, of_code, ml_code];
        let mut bw = RevBitWriter::new(&mut section);
        if extra_zero_bits > 0 {
            bw.write_bits(0, extra_zero_bits);
        }
        bw.write_bits(ll_extra, ll_bits);
        bw.write_bits(ml_extra, ml_bits);
        bw.write_bits(of_extra, of_bits);
        bw.finish();
        section
    }

    #[test]
    fn rle_and_periodic_overlap_match_copy() {
        let lens = [3usize, 4, 5, 7, 8, 15, 16, 17, 31, 32, 64, 127, 259, 1024, 4099];
        for offset in 1..=16usize {
            let mut literals: Vec<u8> = (0..offset)
                .map(|i| (i as u8).wrapping_mul(29).wrapping_add(3))
                .collect();
            literals.extend_from_slice(&[0xEE, 0xFF]);
            for match_len in lens {
                let section = rle_seq_section(offset, offset, match_len, 0);
                let mut state = FrameState::new();
                let mut out = Vec::with_capacity(offset + match_len + 2);
                let emitted = decode_sequences(
                    &section,
                    &literals,
                    &mut state,
                    0,
                    65_536,
                    128 * 1024,
                    0,
                    usize::MAX,
                    &mut out,
                )
                .unwrap();
                assert_eq!(emitted, offset + match_len + 2);
                let mut expected = Vec::with_capacity(emitted);
                expected.extend_from_slice(&literals[..offset]);
                for k in 0..match_len {
                    let b = expected[k];
                    expected.push(b);
                }
                expected.extend_from_slice(&[0xEE, 0xFF]);
                assert_eq!(out, expected);
            }
        }
    }

    #[test]
    fn sequences_reject_trailing_and_truncated_bitstreams() {
        let literals = [0xAAu8];
        let mut state = FrameState::new();
        let mut out = Vec::new();
        let trailing = rle_seq_section(1, 1, 5, 1);
        assert_eq!(
            decode_sequences(&trailing, &literals, &mut state, 0, 1024, 1024, 0, 1024, &mut out),
            Err(ZstdError::TrailingBitstream)
        );

        // `offset = 1` => `of_val = 4` (`of_code = 2`), so 2 extra bits are required.
        let mut truncated = rle_seq_section(1, 1, 5, 0);
        truncated.truncate(5);
        truncated.push(0x01); // 0 payload bits
        assert_eq!(
            decode_sequences(&truncated, &literals, &mut state, 0, 1024, 1024, 0, 1024, &mut out),
            Err(ZstdError::MalformedBitstream)
        );

        let mut zero_sentinel = rle_seq_section(1, 1, 5, 0);
        *zero_sentinel.last_mut().unwrap() = 0x00;
        assert_eq!(
            decode_sequences(
                &zero_sentinel,
                &literals,
                &mut state,
                0,
                1024,
                1024,
                0,
                1024,
                &mut out
            ),
            Err(ZstdError::MalformedBitstream)
        );
    }

    #[test]
    fn sequences_enforce_limits_with_prereserved_and_sliding_buffers() {
        let literals = [0x42u8];
        let section = rle_seq_section(1, 1, 9, 0); // emits 10 bytes
        let mut state = FrameState::new();
        let mut out = Vec::with_capacity(4096);
        assert_eq!(
            decode_sequences(&section, &literals, &mut state, 0, 1024, 9, 0, 4096, &mut out),
            Err(ZstdError::BlockSizeTooLarge {
                block_size: 10,
                max_block_size: 9,
            })
        );
        out.clear();
        assert_eq!(
            decode_sequences(
                &section,
                &literals,
                &mut state,
                0,
                1024,
                1024,
                1_000_000,
                1_000_009,
                &mut out
            ),
            Err(ZstdError::OutputLimitExceeded {
                needed: Some(1_000_010),
            })
        );
        // Sliding window where `out.len() == 0` while `prior_total == 1_000_000` fits exactly.
        let mut unreserved = Vec::new();
        let emitted = decode_sequences(
            &section,
            &literals,
            &mut FrameState::new(),
            0,
            1024,
            1024,
            1_000_000,
            1_000_010,
            &mut unreserved,
        )
        .unwrap();
        assert_eq!(emitted, 10);
        assert_eq!(unreserved, [0x42u8; 10]);
    }
}

#[cfg(test)]
#[path = "seq_fast_tests.rs"]
mod seq_fast_tests;
