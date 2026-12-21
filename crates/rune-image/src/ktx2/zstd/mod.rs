//! Pure-Rust RFC 8878 Zstandard frame decompressor for KTX2 supercompression scheme 2.

mod tables;

use crate::ImageError;
use tables::{
    FseTable, HuffTable, LL_BASE, LL_BITS, ML_BASE, ML_BITS, PREDEF_LL, PREDEF_ML, PREDEF_OF,
    RevBitReader, err,
};

const ZSTD_MAGIC: u32 = 0xFD2F_B528;
const SKIPPABLE_MAGIC_LO: u32 = 0x184D_2A50;
const SKIPPABLE_MAGIC_HI: u32 = 0x184D_2A5F;
const MAX_BLOCK_SIZE: usize = 128 * 1024;
const MAX_WINDOW_SIZE: usize = 128 * 1024 * 1024;

struct FrameState {
    huff: HuffTable,
    ll: FseTable,
    of: FseTable,
    ml: FseTable,
    rep: [usize; 3],
}

impl FrameState {
    const fn new() -> Self {
        Self {
            huff: HuffTable::new(),
            ll: FseTable::new(),
            of: FseTable::new(),
            ml: FseTable::new(),
            rep: [1, 4, 8],
        }
    }

    fn reset_frame(&mut self) {
        self.huff.clear();
        self.ll.clear();
        self.of.clear();
        self.ml.clear();
        self.rep = [1, 4, 8];
    }
}

/// Append-only output destination shared between `decompress_into` (writing straight into a
/// caller-owned slice) and the test-only `decompress` helper (lazily growing `Vec<u8>`). Callers
/// enforce `written() + count <= max_output` before every write.
trait OutputSink {
    fn written(&self) -> usize;
    fn slice_from(&self, start: usize) -> &[u8];
    fn reserve_hint(&mut self, _additional: usize) {}
    fn push_slice(&mut self, src: &[u8]);
    fn push_repeat(&mut self, byte: u8, count: usize);
    fn copy_match(&mut self, start: usize, len: usize);
}

struct SliceOut<'a> {
    buf: &'a mut [u8],
    written: usize,
}

impl OutputSink for SliceOut<'_> {
    #[inline]
    fn written(&self) -> usize {
        self.written
    }

    #[inline]
    fn slice_from(&self, start: usize) -> &[u8] {
        &self.buf[start..self.written]
    }

    #[inline]
    fn push_slice(&mut self, src: &[u8]) {
        let end = self.written + src.len();
        self.buf[self.written..end].copy_from_slice(src);
        self.written = end;
    }

    #[inline]
    fn push_repeat(&mut self, byte: u8, count: usize) {
        let end = self.written + count;
        self.buf[self.written..end].fill(byte);
        self.written = end;
    }

    #[inline]
    fn copy_match(&mut self, start: usize, len: usize) {
        self.buf.copy_within(start..start + len, self.written);
        self.written += len;
    }
}

#[cfg(all(test, feature = "png"))]
impl OutputSink for Vec<u8> {
    #[inline]
    fn written(&self) -> usize {
        self.len()
    }

    #[inline]
    fn slice_from(&self, start: usize) -> &[u8] {
        &self[start..]
    }

    #[inline]
    fn reserve_hint(&mut self, additional: usize) {
        self.reserve(additional);
    }

    #[inline]
    fn push_slice(&mut self, src: &[u8]) {
        self.extend_from_slice(src);
    }

    #[inline]
    fn push_repeat(&mut self, byte: u8, count: usize) {
        self.resize(self.len() + count, byte);
    }

    #[inline]
    fn copy_match(&mut self, start: usize, len: usize) {
        self.extend_from_within(start..start + len);
    }
}

fn decode_literals(
    block: &[u8],
    max_blk: usize,
    state: &mut FrameState,
    literals: &mut Vec<u8>,
) -> Result<usize, ImageError> {
    literals.clear();
    let &h0 = block.first().ok_or_else(|| err("empty compressed block"))?;
    let lit_type = h0 & 3;
    let size_fmt = (h0 >> 2) & 3;
    if lit_type <= 1 {
        let (regen, hdr_len) = match size_fmt {
            0 | 2 => ((h0 >> 3) as usize, 1),
            1 => {
                let b = block.get(..2).ok_or_else(|| err("truncated literals header"))?;
                (((u16::from_le_bytes([b[0], b[1]]) >> 4) & 0xFFF) as usize, 2)
            }
            _ => {
                let b = block.get(..3).ok_or_else(|| err("truncated literals header"))?;
                let v = u32::from(b[0]) | (u32::from(b[1]) << 8) | (u32::from(b[2]) << 16);
                (((v >> 4) & 0xF_FFFF) as usize, 3)
            }
        };
        if regen > max_blk {
            return Err(err("literals exceed block limit"));
        }
        if lit_type == 0 {
            let src = block.get(hdr_len..hdr_len + regen).ok_or_else(|| err("truncated raw literals"))?;
            literals.extend_from_slice(src);
            return Ok(hdr_len + regen);
        }
        let &byte = block.get(hdr_len).ok_or_else(|| err("truncated RLE literal"))?;
        literals.resize(regen, byte);
        return Ok(hdr_len + 1);
    }
    let (single_stream, regen, comp, hdr_len) = match size_fmt {
        0 | 1 => {
            let b = block.get(..3).ok_or_else(|| err("truncated compressed literals header"))?;
            let v = (u32::from(b[0]) | (u32::from(b[1]) << 8) | (u32::from(b[2]) << 16)) >> 4;
            (size_fmt == 0, (v & 0x3FF) as usize, ((v >> 10) & 0x3FF) as usize, 3)
        }
        2 => {
            let b = block.get(..4).ok_or_else(|| err("truncated compressed literals header"))?;
            let v = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) >> 4;
            (false, (v & 0x3FFF) as usize, ((v >> 14) & 0x3FFF) as usize, 4)
        }
        _ => {
            let b = block.get(..5).ok_or_else(|| err("truncated compressed literals header"))?;
            let v = (u64::from(b[0])
                | (u64::from(b[1]) << 8)
                | (u64::from(b[2]) << 16)
                | (u64::from(b[3]) << 24)
                | (u64::from(b[4]) << 32))
                >> 4;
            (false, (v & 0x3_FFFF) as usize, ((v >> 18) & 0x3_FFFF) as usize, 5)
        }
    };
    if regen > max_blk {
        return Err(err("compressed literals exceed block limit"));
    }
    let payload = block.get(hdr_len..hdr_len + comp).ok_or_else(|| err("truncated compressed literals"))?;
    let stream_start = if lit_type == 2 {
        state.huff.read_into(payload)?
    } else {
        if state.huff.is_empty() {
            return Err(err("treeless literals without previous Huffman table"));
        }
        0
    };
    let streams = payload.get(stream_start..).ok_or_else(|| err("missing Huffman streams"))?;
    literals.reserve(regen);
    if single_stream {
        state.huff.decode_stream(streams, literals, regen)?;
    } else {
        state.huff.decode_four_streams(streams, literals, regen)?;
    }
    Ok(hdr_len + comp)
}

fn load_seq_table(
    mode: u8,
    input: &[u8],
    prev: &mut FseTable,
    predef: &[i16],
    predef_log: u8,
    max_sym: usize,
    max_log: u8,
) -> Result<usize, ImageError> {
    match mode {
        0 => {
            prev.from_probs_into(predef, predef_log)?;
            Ok(0)
        }
        1 => {
            let &sym = input.first().ok_or_else(|| err("truncated RLE sequence table"))?;
            if sym as usize > max_sym {
                return Err(err("RLE sequence symbol out of range"));
            }
            prev.set_rle(sym);
            Ok(1)
        }
        2 => prev.read_into(input, max_sym, max_log),
        _ => {
            if prev.is_empty() {
                return Err(err("repeat sequence table without previous table"));
            }
            Ok(0)
        }
    }
}

fn decode_sequences<O: OutputSink>(
    section: &[u8],
    literals: &[u8],
    state: &mut FrameState,
    frame_start: usize,
    window_size: usize,
    max_output: usize,
    out: &mut O,
) -> Result<(), ImageError> {
    let &b0 = section.first().ok_or_else(|| err("missing sequences section"))?;
    let (num_seq, mut pos) = if b0 == 0 {
        (0usize, 1)
    } else if b0 < 128 {
        (b0 as usize, 1)
    } else if b0 < 255 {
        let &b1 = section.get(1).ok_or_else(|| err("truncated sequence count"))?;
        ((((b0 as usize) - 128) << 8) + b1 as usize, 2)
    } else {
        let b = section.get(1..3).ok_or_else(|| err("truncated sequence count"))?;
        (b[0] as usize + ((b[1] as usize) << 8) + 0x7F00, 3)
    };
    if num_seq == 0 {
        if out.written().saturating_add(literals.len()) > max_output {
            return Err(err("decompressed output exceeds limit"));
        }
        out.push_slice(literals);
        return Ok(());
    }
    let &modes = section.get(pos).ok_or_else(|| err("missing sequence compression modes"))?;
    pos += 1;
    if (modes & 3) != 0 {
        return Err(err("non-zero reserved sequence mode bits"));
    }
    let ll_mode = (modes >> 6) & 3;
    let of_mode = (modes >> 4) & 3;
    let ml_mode = (modes >> 2) & 3;
    pos += load_seq_table(ll_mode, &section[pos..], &mut state.ll, &PREDEF_LL, 6, 35, 9)?;
    pos += load_seq_table(of_mode, &section[pos..], &mut state.of, &PREDEF_OF, 5, 31, 8)?;
    pos += load_seq_table(ml_mode, &section[pos..], &mut state.ml, &PREDEF_ML, 6, 52, 9)?;
    let ll_tbl = &state.ll;
    let of_tbl = &state.of;
    let ml_tbl = &state.ml;

    let mut br = RevBitReader::new(section.get(pos..).ok_or_else(|| err("missing sequence bitstream"))?)?;
    let mut ll_s = br.read_bits(ll_tbl.accuracy_log)? as usize;
    let mut of_s = br.read_bits(of_tbl.accuracy_log)? as usize;
    let mut ml_s = br.read_bits(ml_tbl.accuracy_log)? as usize;
    let mut lit_pos = 0usize;

    for i in 0..num_seq {
        let ll_e = *ll_tbl.entries.get(ll_s).ok_or_else(|| err("LL state out of bounds"))?;
        let of_e = *of_tbl.entries.get(of_s).ok_or_else(|| err("OF state out of bounds"))?;
        let ml_e = *ml_tbl.entries.get(ml_s).ok_or_else(|| err("ML state out of bounds"))?;
        let of_code = of_e.symbol;
        let ml_code = ml_e.symbol as usize;
        let ll_code = ll_e.symbol as usize;
        if of_code > 31 || ml_code >= ML_BASE.len() || ll_code >= LL_BASE.len() {
            return Err(err("sequence code out of range"));
        }
        let of_extra = br.read_bits(of_code)?;
        let ml_extra = br.read_bits(ML_BITS[ml_code])?;
        let ll_extra = br.read_bits(LL_BITS[ll_code])?;
        if i + 1 < num_seq {
            ll_s = ll_e.baseline as usize + br.read_bits(ll_e.nb_bits)? as usize;
            ml_s = ml_e.baseline as usize + br.read_bits(ml_e.nb_bits)? as usize;
            of_s = of_e.baseline as usize + br.read_bits(of_e.nb_bits)? as usize;
        }
        let lit_len = (LL_BASE[ll_code] + ll_extra) as usize;
        let match_len = (ML_BASE[ml_code] + ml_extra) as usize;
        let of_val = ((1u64 << of_code) + u64::from(of_extra)) as usize;
        let offset = if of_val > 3 {
            let off = of_val - 3;
            state.rep = [off, state.rep[0], state.rep[1]];
            off
        } else {
            let idx = (of_val - 1) + usize::from(lit_len == 0);
            if idx == 3 {
                let off = state.rep[0].checked_sub(1).filter(|&v| v > 0).ok_or_else(|| err("zero repeat offset"))?;
                state.rep = [off, state.rep[0], state.rep[1]];
                off
            } else {
                let off = state.rep[idx];
                if idx == 1 {
                    state.rep.swap(0, 1);
                } else if idx == 2 {
                    state.rep = [state.rep[2], state.rep[0], state.rep[1]];
                }
                off
            }
        };
        let lit_end = lit_pos.checked_add(lit_len).ok_or_else(|| err("literal length overflow"))?;
        let lit_slice = literals.get(lit_pos..lit_end).ok_or_else(|| err("literals exhausted"))?;
        lit_pos = lit_end;
        let next_len = out
            .written()
            .checked_add(lit_len)
            .and_then(|v| v.checked_add(match_len))
            .ok_or_else(|| err("output size overflow"))?;
        if next_len > max_output {
            return Err(err("decompressed output exceeds limit"));
        }
        out.push_slice(lit_slice);
        if offset == 0 || offset > out.written() - frame_start || offset > window_size {
            return Err(err("match offset out of window"));
        }
        let match_start = out.written() - offset;
        if offset >= match_len {
            out.copy_match(match_start, match_len);
        } else if offset == 1 {
            let byte = out.slice_from(match_start)[0];
            out.push_repeat(byte, match_len);
        } else {
            // Overlapping match (`1 < offset < match_len`): exponential doubling (`O(log len)`).
            out.reserve_hint(match_len);
            let mut avail = offset;
            let mut remaining = match_len;
            while remaining > avail {
                out.copy_match(match_start, avail);
                remaining -= avail;
                avail <<= 1;
            }
            out.copy_match(match_start, remaining);
        }
    }
    if !br.is_empty() {
        return Err(err("trailing bits in sequence bitstream"));
    }
    let rem = &literals[lit_pos..];
    if out.written().saturating_add(rem.len()) > max_output {
        return Err(err("decompressed output exceeds limit"));
    }
    out.push_slice(rem);
    Ok(())
}

/// Decompresses one or more concatenated RFC 8878 Zstandard frames (skipping skippable frames)
/// directly into `dst`, using `dst[..written]` as the LZ77 back-reference window and returning
/// the number of bytes written (`<= dst.len()`).
pub(super) fn decompress_into(input: &[u8], dst: &mut [u8]) -> Result<usize, ImageError> {
    let max_output = dst.len();
    let mut out = SliceOut { buf: dst, written: 0 };
    decompress_impl(input, max_output, &mut out)?;
    Ok(out.written)
}

/// Decompresses one or more concatenated RFC 8878 Zstandard frames (skipping skippable frames)
/// with an upper bound `max_output` bytes.
#[cfg(all(test, feature = "png"))]
pub(super) fn decompress(input: &[u8], max_output: usize) -> Result<Vec<u8>, ImageError> {
    let mut out = Vec::new();
    decompress_impl(input, max_output, &mut out)?;
    Ok(out)
}

fn decompress_impl<O: OutputSink>(
    input: &[u8],
    max_output: usize,
    out: &mut O,
) -> Result<(), ImageError> {
    let mut pos = 0usize;
    let mut literals = Vec::new();
    let mut state = FrameState::new();
    let mut saw_frame = false;

    while pos < input.len() {
        let magic_bytes = input.get(pos..pos + 4).ok_or_else(|| err("truncated frame magic"))?;
        let magic = u32::from_le_bytes(magic_bytes.try_into().unwrap());
        pos += 4;
        if (SKIPPABLE_MAGIC_LO..=SKIPPABLE_MAGIC_HI).contains(&magic) {
            let sz_bytes = input.get(pos..pos + 4).ok_or_else(|| err("truncated skippable frame"))?;
            let skip = u32::from_le_bytes(sz_bytes.try_into().unwrap()) as usize;
            pos = pos.checked_add(4).and_then(|p| p.checked_add(skip)).ok_or_else(|| err("skippable overflow"))?;
            if pos > input.len() {
                return Err(err("truncated skippable frame body"));
            }
            continue;
        }
        if magic != ZSTD_MAGIC {
            return Err(err("invalid zstd magic"));
        }
        saw_frame = true;
        let &fhd = input.get(pos).ok_or_else(|| err("truncated frame header descriptor"))?;
        pos += 1;
        if (fhd & 0x18) != 0 {
            return Err(err("reserved frame header bit set"));
        }
        let fcs_flag = (fhd >> 6) & 3;
        let single_segment = ((fhd >> 5) & 1) != 0;
        let has_checksum = ((fhd >> 2) & 1) != 0;
        let dict_flag = fhd & 3;
        let mut window_size = if !single_segment {
            let &wd = input.get(pos).ok_or_else(|| err("truncated window descriptor"))?;
            pos += 1;
            let exp = (wd >> 3) as u32;
            let mant = u64::from(wd & 7);
            let base = 1u64.checked_shl(10 + exp).ok_or_else(|| err("window size overflow"))?;
            let ws = base + (base >> 3) * mant;
            usize::try_from(ws).unwrap_or(MAX_WINDOW_SIZE).min(MAX_WINDOW_SIZE)
        } else {
            0
        };
        let dict_bytes = match dict_flag {
            0 => 0,
            1 => 1,
            2 => 2,
            _ => 4,
        };
        if dict_bytes > 0 {
            let db = input.get(pos..pos + dict_bytes).ok_or_else(|| err("truncated dictionary id"))?;
            pos += dict_bytes;
            if db.iter().any(|&b| b != 0) {
                return Err(err("external zstd dictionaries are unsupported"));
            }
        }
        let fcs: Option<usize> = match (fcs_flag, single_segment) {
            (0, false) => None,
            (0, true) => {
                let &b = input.get(pos).ok_or_else(|| err("truncated content size"))?;
                pos += 1;
                Some(b as usize)
            }
            (1, _) => {
                let b = input.get(pos..pos + 2).ok_or_else(|| err("truncated content size"))?;
                pos += 2;
                Some(u16::from_le_bytes([b[0], b[1]]) as usize + 256)
            }
            (2, _) => {
                let b = input.get(pos..pos + 4).ok_or_else(|| err("truncated content size"))?;
                pos += 4;
                Some(u32::from_le_bytes(b.try_into().unwrap()) as usize)
            }
            _ => {
                let b = input.get(pos..pos + 8).ok_or_else(|| err("truncated content size"))?;
                pos += 8;
                let v = u64::from_le_bytes(b.try_into().unwrap());
                Some(usize::try_from(v).map_err(|_| err("content size exceeds platform limit"))?)
            }
        };
        if let Some(expected) = fcs {
            if out.written().saturating_add(expected) > max_output {
                return Err(err("declared frame content size exceeds limit"));
            }
            out.reserve_hint(expected.min(64 * 1024));
            if single_segment {
                window_size = expected.max(1);
            }
        } else if window_size == 0 {
            window_size = max_output.max(1024);
        }
        let frame_start = out.written();
        state.reset_frame();
        loop {
            let bh_bytes = input.get(pos..pos + 3).ok_or_else(|| err("truncated block header"))?;
            pos += 3;
            let bh = u32::from(bh_bytes[0]) | (u32::from(bh_bytes[1]) << 8) | (u32::from(bh_bytes[2]) << 16);
            let last_block = (bh & 1) != 0;
            let block_type = (bh >> 1) & 3;
            let block_size = (bh >> 3) as usize;
            let max_blk = MAX_BLOCK_SIZE.min(window_size);
            if block_size > max_blk {
                return Err(err("block size exceeds RFC 8878 limit"));
            }
            match block_type {
                0 => {
                    let src = input.get(pos..pos + block_size).ok_or_else(|| err("truncated raw block"))?;
                    pos += block_size;
                    if out.written().saturating_add(block_size) > max_output {
                        return Err(err("decompressed output exceeds limit"));
                    }
                    out.push_slice(src);
                }
                1 => {
                    let &byte = input.get(pos).ok_or_else(|| err("truncated RLE block"))?;
                    pos += 1;
                    if out.written().saturating_add(block_size) > max_output {
                        return Err(err("decompressed output exceeds limit"));
                    }
                    out.push_repeat(byte, block_size);
                }
                2 => {
                    let block = input.get(pos..pos + block_size).ok_or_else(|| err("truncated compressed block"))?;
                    pos += block_size;
                    let lit_used = decode_literals(block, max_blk, &mut state, &mut literals)?;
                    let seq_section = block.get(lit_used..).ok_or_else(|| err("missing sequences section"))?;
                    let block_max_output = max_output.min(out.written().saturating_add(max_blk));
                    decode_sequences(seq_section, &literals, &mut state, frame_start, window_size, block_max_output, out)?;
                }
                _ => return Err(err("reserved block type")),
            }
            if last_block {
                break;
            }
        }
        if let Some(expected) = fcs
            && out.written() - frame_start != expected
        {
            return Err(err("decompressed frame size mismatch"));
        }
        if has_checksum {
            let cs = input.get(pos..pos + 4).ok_or_else(|| err("truncated content checksum"))?;
            pos += 4;
            let want = u32::from_le_bytes(cs.try_into().unwrap());
            let got = (xxhash64(out.slice_from(frame_start), 0) & 0xFFFF_FFFF) as u32;
            if got != want {
                return Err(err("content checksum mismatch"));
            }
        }
    }
    if !saw_frame {
        return Err(err("empty zstd stream"));
    }
    Ok(())
}

/// Standard XXH64 (seed 0) for verifying RFC 8878 content checksums.
fn xxhash64(data: &[u8], seed: u64) -> u64 {
    const P1: u64 = 0x9E37_79B1_85EB_CA87;
    const P2: u64 = 0xC2B2_AE3D_27D4_EB4F;
    const P3: u64 = 0x1656_67B1_9E37_79F9;
    const P4: u64 = 0x85EB_CA77_C2B2_AE63;
    const P5: u64 = 0x27D4_EB2F_1656_67C5;
    let round = |acc: u64, input: u64| -> u64 {
        acc.wrapping_add(input.wrapping_mul(P2)).rotate_left(31).wrapping_mul(P1)
    };
    let merge = |acc: u64, val: u64| -> u64 {
        (acc ^ round(0, val)).wrapping_mul(P1).wrapping_add(P4)
    };
    let len = data.len();
    let mut i = 0usize;
    let mut h = if len >= 32 {
        let mut v1 = seed.wrapping_add(P1).wrapping_add(P2);
        let mut v2 = seed.wrapping_add(P2);
        let mut v3 = seed;
        let mut v4 = seed.wrapping_sub(P1);
        while i + 32 <= len {
            v1 = round(v1, u64::from_le_bytes(data[i..i + 8].try_into().unwrap()));
            v2 = round(v2, u64::from_le_bytes(data[i + 8..i + 16].try_into().unwrap()));
            v3 = round(v3, u64::from_le_bytes(data[i + 16..i + 24].try_into().unwrap()));
            v4 = round(v4, u64::from_le_bytes(data[i + 24..i + 32].try_into().unwrap()));
            i += 32;
        }
        let mut h = v1.rotate_left(1)
            .wrapping_add(v2.rotate_left(7))
            .wrapping_add(v3.rotate_left(12))
            .wrapping_add(v4.rotate_left(18));
        h = merge(h, v1);
        h = merge(h, v2);
        h = merge(h, v3);
        merge(h, v4)
    } else {
        seed.wrapping_add(P5)
    };
    h = h.wrapping_add(len as u64);
    while i + 8 <= len {
        let k1 = round(0, u64::from_le_bytes(data[i..i + 8].try_into().unwrap()));
        h = (h ^ k1).rotate_left(27).wrapping_mul(P1).wrapping_add(P4);
        i += 8;
    }
    if i + 4 <= len {
        let k1 = u64::from(u32::from_le_bytes(data[i..i + 4].try_into().unwrap())).wrapping_mul(P1);
        h = (h ^ k1).rotate_left(23).wrapping_mul(P2).wrapping_add(P3);
        i += 4;
    }
    while i < len {
        h = (h ^ u64::from(data[i]).wrapping_mul(P5)).rotate_left(11).wrapping_mul(P1);
        i += 1;
    }
    h ^= h >> 33;
    h = h.wrapping_mul(P2);
    h ^= h >> 29;
    h = h.wrapping_mul(P3);
    h ^ (h >> 32)
}