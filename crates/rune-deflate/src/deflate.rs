//! RFC 1951 raw DEFLATE compressor (levels `0..=9`).
//!
//! Level `0` emits stored (`BTYPE = 00`) blocks. Levels `1..=9` run a bounded hash-chain LZ77
//! matcher over a 32 KiB sliding window (with lazy matching on levels `3..=9`) and emit whichever
//! of stored (`BTYPE = 00`), fixed Huffman (`BTYPE = 01`), or dynamic Huffman (`BTYPE = 10`)
//! produces the fewest bits for each block.

use alloc::vec::Vec;

use crate::huffman::{
    FIXED_ENC_DIST, FIXED_ENC_LITLEN, build_code_lengths, build_enc_codes, rle_code_lengths,
};
use crate::stream::DeflateScratch;
use crate::tables::{
    CODE_LEN_ORDER, DIST_EXTRA, END_OF_BLOCK, FIXED_DIST_LENGTHS, FIXED_LITLEN_LENGTHS, LEN_EXTRA,
    MAX_BITS, MAX_CL_BITS, MAX_CL_SYMS, MAX_DIST_SYMS, MAX_LITLEN_SYMS, dist_to_code,
    length_to_code,
};

/// Default balanced compression level (level 6).
pub const DEFAULT_LEVEL: u8 = 6;

pub(crate) const WINDOW_SIZE: usize = 32_768;
const WINDOW_MASK: usize = WINDOW_SIZE - 1;
const HASH_BITS: u32 = 15;
pub(crate) const HASH_SIZE: usize = 1 << HASH_BITS;
const MIN_MATCH: usize = 3;
const MAX_MATCH: usize = 258;
const MAX_STORED_BLOCK: usize = 65_535;
pub(crate) const BLOCK_TOKEN_LIMIT: usize = 16_384;
pub(crate) const NONE: u32 = u32::MAX;
const SLIDE_AT: usize = 0x4000_0000;
const SLIDE_BY: usize = SLIDE_AT - WINDOW_SIZE;
/// Minimum unread bytes kept ahead of `pos` before final flush so both lazy matching
/// (`pos + 1 + MAX_MATCH`) and `insert_match_hashes` (`pos + MAX_MATCH + MIN_MATCH - 1`) match
/// one-shot compression byte for byte.
const STREAM_LOOKAHEAD: usize = MAX_MATCH + MIN_MATCH + 1;
/// Rolling input buffer cap for streaming levels `1..=9` (`WINDOW_SIZE` history + `MAX_STORED_BLOCK`
/// unflushed block bytes + shift headroom; always frees `>= 5 * WINDOW_SIZE` bytes when full).
const STREAM_WINDOW_CAP: usize = 256 * 1024;

/// Match token tag in `DeflateScratch::tokens`:
/// - Literal: `byte as u32` (`< FLAG_MATCH`).
/// - Match: `FLAG_MATCH | (((len - 3) as u32) << 16) | ((dist - 1) as u32)`.
const FLAG_MATCH: u32 = 1 << 31;

#[derive(Clone, Copy)]
struct LevelConfig {
    max_chain: usize,
    nice_len: usize,
    good_len: usize,
    max_lazy: usize,
}

static LEVELS: [LevelConfig; 9] = [
    LevelConfig { max_chain: 4, nice_len: 16, good_len: 4, max_lazy: 0 },
    LevelConfig { max_chain: 8, nice_len: 24, good_len: 4, max_lazy: 0 },
    LevelConfig { max_chain: 16, nice_len: 32, good_len: 8, max_lazy: 4 },
    LevelConfig { max_chain: 32, nice_len: 48, good_len: 8, max_lazy: 8 },
    LevelConfig { max_chain: 64, nice_len: 64, good_len: 16, max_lazy: 16 },
    LevelConfig { max_chain: 128, nice_len: 128, good_len: 16, max_lazy: 32 },
    LevelConfig { max_chain: 256, nice_len: 192, good_len: 32, max_lazy: 64 },
    LevelConfig { max_chain: 512, nice_len: 258, good_len: 32, max_lazy: 128 },
    LevelConfig { max_chain: 1024, nice_len: 258, good_len: 64, max_lazy: 258 },
];

/// Compresses `src` into a raw RFC 1951 DEFLATE stream at `level` (`0..=9`; values `> 9` clamp to `9`).
pub fn compress_raw(src: &[u8], level: u8) -> Vec<u8> {
    let mut scratch = DeflateScratch::new();
    let mut out = Vec::with_capacity(src.len().min(64 * 1024));
    compress_raw_with_scratch(src, level, &mut out, &mut scratch);
    out
}

/// Appends a raw RFC 1951 DEFLATE stream for `src` at `level` (`0..=9`) into `out`.
pub fn compress_raw_into(src: &[u8], level: u8, out: &mut Vec<u8>) {
    let mut scratch = DeflateScratch::new();
    compress_raw_with_scratch(src, level, out, &mut scratch);
}

/// Appends a raw RFC 1951 DEFLATE stream for `src` at `level` (`0..=9`) into `out`, reusing
/// `scratch` hash chains and token buffers without reallocating after warmup.
pub fn compress_raw_with_scratch(
    src: &[u8],
    level: u8,
    out: &mut Vec<u8>,
    scratch: &mut DeflateScratch,
) {
    compress_raw_blocks(src, level, true, out, scratch);
}

/// Appends `src` as non-final (`BFINAL = 0`) DEFLATE block(s) followed by a byte-aligned
/// RFC 1951 empty stored sync-flush block ending with `0x00, 0x00, 0xff, 0xff`.
#[cfg(feature = "std")]
pub(crate) fn compress_raw_sync_flush_with_scratch(
    src: &[u8],
    level: u8,
    out: &mut Vec<u8>,
    scratch: &mut DeflateScratch,
) {
    compress_raw_blocks(src, level, false, out, scratch);
}

#[derive(Debug)]
struct Lz77Cursor {
    base: usize,
    block_start: usize,
    pos: usize,
    pending: Option<(usize, usize)>,
}

/// Incremental raw RFC 1951 DEFLATE compressor sharing `run_lz77` with [`compress_raw_blocks`]
/// so streamed output is byte-identical while bounding buffered input to at most
/// [`STREAM_WINDOW_CAP`] bytes (or [`MAX_STORED_BLOCK`] at level `0`).
#[derive(Debug)]
pub(crate) struct RawDeflater {
    level: u8,
    initialized: bool,
    has_input: bool,
    window: Vec<u8>,
    cursor: Lz77Cursor,
    bit_buf: u64,
    bit_len: u32,
}

impl RawDeflater {
    #[inline]
    pub(crate) fn new(level: u8) -> Self {
        Self {
            level: level.min(9),
            initialized: false,
            has_input: false,
            window: Vec::new(),
            cursor: Lz77Cursor { base: 0, block_start: 0, pos: 0, pending: None },
            bit_buf: 0,
            bit_len: 0,
        }
    }

    pub(crate) fn write(
        &mut self,
        mut input: &[u8],
        out: &mut Vec<u8>,
        scratch: &mut DeflateScratch,
    ) {
        if input.is_empty() {
            return;
        }
        self.has_input = true;
        if self.level == 0 {
            while !input.is_empty() {
                if self.window.is_empty() && input.len() > MAX_STORED_BLOCK {
                    write_stored_block(&input[..MAX_STORED_BLOCK], false, out);
                    input = &input[MAX_STORED_BLOCK..];
                    continue;
                }
                if self.window.len() == MAX_STORED_BLOCK {
                    write_stored_block(&self.window, false, out);
                    self.window.clear();
                    continue;
                }
                let take = input.len().min(MAX_STORED_BLOCK - self.window.len());
                reserve_capped(&mut self.window, take, MAX_STORED_BLOCK);
                self.window.extend_from_slice(&input[..take]);
                input = &input[take..];
            }
            return;
        }

        while !input.is_empty() {
            let take = input.len().min(STREAM_WINDOW_CAP - self.window.len());
            reserve_capped(&mut self.window, take, STREAM_WINDOW_CAP);
            self.window.extend_from_slice(&input[..take]);
            input = &input[take..];

            if self.window.len() == STREAM_WINDOW_CAP {
                self.run_lz77_to(STREAM_WINDOW_CAP - STREAM_LOOKAHEAD, out, scratch);
                self.compact_window(scratch);
            }
        }
    }

    pub(crate) fn finish(mut self, out: &mut Vec<u8>, scratch: &mut DeflateScratch) {
        if self.level == 0 {
            write_stored_block(&self.window, true, out);
            return;
        }
        if !self.has_input {
            out.extend_from_slice(&[0x03, 0x00]);
            return;
        }
        let end = self.window.len();
        self.run_lz77_to(end, out, scratch);
        let mut bw = BitWriter { out, buf: self.bit_buf, len: self.bit_len };
        flush_block(&mut bw, &self.window[self.cursor.block_start..], true, scratch);
        bw.align_byte();
    }

    fn run_lz77_to(&mut self, limit: usize, out: &mut Vec<u8>, scratch: &mut DeflateScratch) {
        if !self.initialized {
            scratch.prepare_lz77();
            self.initialized = true;
        }
        let cfg = LEVELS[usize::from(self.level - 1)];
        let mut bw = BitWriter { out, buf: self.bit_buf, len: self.bit_len };
        run_lz77(&self.window, limit, cfg, &mut self.cursor, &mut bw, scratch);
        self.bit_buf = bw.buf;
        self.bit_len = bw.len;
    }

    fn compact_window(&mut self, scratch: &mut DeflateScratch) {
        let keep_from = self.cursor.block_start.min(self.cursor.pos.saturating_sub(WINDOW_SIZE));
        // Round down to a multiple of `WINDOW_SIZE` so `pos & WINDOW_MASK` slots stay invariant.
        let shift = keep_from & !WINDOW_MASK;
        debug_assert!(shift >= WINDOW_SIZE);
        debug_assert_eq!(self.cursor.base, 0);
        self.window.copy_within(shift.., 0);
        self.window.truncate(self.window.len() - shift);
        self.cursor.block_start -= shift;
        self.cursor.pos -= shift;
        shift_hash_tables(scratch, shift as u32);
    }
}

#[inline]
fn reserve_capped(buf: &mut Vec<u8>, additional: usize, cap: usize) {
    let needed = buf.len() + additional;
    if needed > buf.capacity() {
        let target = needed.next_power_of_two().min(cap);
        buf.reserve_exact(target - buf.len());
    }
}

fn compress_raw_blocks(
    src: &[u8],
    level: u8,
    bfinal: bool,
    out: &mut Vec<u8>,
    scratch: &mut DeflateScratch,
) {
    let level = level.min(9);
    if level == 0 {
        write_stored_stream(src, bfinal, out);
        if !bfinal {
            out.extend_from_slice(&[0x00, 0x00, 0x00, 0xff, 0xff]);
        }
        return;
    }
    if src.is_empty() {
        if bfinal {
            out.extend_from_slice(&[0x03, 0x00]);
        } else {
            out.extend_from_slice(&[0x00, 0x00, 0x00, 0xff, 0xff]);
        }
        return;
    }

    let cfg = LEVELS[usize::from(level - 1)];
    scratch.prepare_lz77();

    let mut bw = BitWriter::new(out);
    let mut cursor = Lz77Cursor { base: 0, block_start: 0, pos: 0, pending: None };
    run_lz77(src, src.len(), cfg, &mut cursor, &mut bw, scratch);

    flush_block(&mut bw, &src[cursor.block_start..], bfinal, scratch);
    if !bfinal {
        bw.write_bits(0, 3);
        bw.align_byte();
        bw.out.extend_from_slice(&[0x00, 0x00, 0xff, 0xff]);
    } else {
        bw.align_byte();
    }
}

fn run_lz77(
    src: &[u8],
    limit: usize,
    cfg: LevelConfig,
    cursor: &mut Lz77Cursor,
    bw: &mut BitWriter<'_>,
    scratch: &mut DeflateScratch,
) {
    let len = src.len();
    let mut base = cursor.base;
    let mut block_start = cursor.block_start;
    let mut pos = cursor.pos;
    let mut pending = cursor.pending;

    while pos < limit {
        if pos - base >= SLIDE_AT {
            slide_window(scratch, &mut base);
        }

        let (m_len, m_dist) = if let Some(prev_match) = pending.take() {
            prev_match
        } else if pos + MIN_MATCH <= len {
            let head = insert_hash(scratch, src, pos, base);
            find_match(src, scratch, pos, base, head, 0, cfg)
        } else {
            (0, 0)
        };

        if m_len >= MIN_MATCH {
            if cfg.max_lazy > 0 && m_len < cfg.max_lazy && pos + 1 + MIN_MATCH <= len {
                let next_pos = pos + 1;
                let next_head = insert_hash(scratch, src, next_pos, base);
                let (next_len, next_dist) =
                    find_match(src, scratch, next_pos, base, next_head, m_len, cfg);
                if next_len > m_len {
                    maybe_flush(bw, src, &mut block_start, pos, 1, scratch);
                    push_literal(scratch, src[pos]);
                    pos += 1;
                    pending = Some((next_len, next_dist));
                    continue;
                }
                maybe_flush(bw, src, &mut block_start, pos, m_len, scratch);
                push_match(scratch, m_len, m_dist);
                // `pos` and `pos + 1` are already inserted.
                insert_match_hashes(scratch, src, pos, m_len, m_dist, pos + 2, base);
                pos += m_len;
                continue;
            }

            maybe_flush(bw, src, &mut block_start, pos, m_len, scratch);
            push_match(scratch, m_len, m_dist);
            insert_match_hashes(scratch, src, pos, m_len, m_dist, pos + 1, base);
            pos += m_len;
        } else {
            maybe_flush(bw, src, &mut block_start, pos, 1, scratch);
            push_literal(scratch, src[pos]);
            pos += 1;
        }
    }

    cursor.base = base;
    cursor.block_start = block_start;
    cursor.pos = pos;
    cursor.pending = pending;
}

#[inline]
fn maybe_flush(
    bw: &mut BitWriter<'_>,
    src: &[u8],
    block_start: &mut usize,
    pos: usize,
    step: usize,
    scratch: &mut DeflateScratch,
) {
    if scratch.tokens.len() >= BLOCK_TOKEN_LIMIT || (pos - *block_start) + step > MAX_STORED_BLOCK {
        flush_block(bw, &src[*block_start..pos], false, scratch);
        *block_start = pos;
    }
}

#[inline(always)]
fn push_literal(scratch: &mut DeflateScratch, byte: u8) {
    scratch.tokens.push(u32::from(byte));
    scratch.litlen_freq[usize::from(byte)] += 1;
}

#[inline(always)]
fn push_match(scratch: &mut DeflateScratch, len: usize, dist: usize) {
    let tok = FLAG_MATCH | (((len - 3) as u32) << 16) | ((dist - 1) as u32);
    scratch.tokens.push(tok);
    let (lsym, _, _) = length_to_code(len);
    let (dsym, _, _) = dist_to_code(dist);
    scratch.litlen_freq[lsym] += 1;
    scratch.dist_freq[dsym] += 1;
}

#[inline(always)]
fn hash3_bytes(b0: u8, b1: u8, b2: u8) -> usize {
    let v = u32::from_le_bytes([b0, b1, b2, 0]);
    (v.wrapping_mul(0x1e35_a7bd) >> (32 - HASH_BITS)) as usize
}

#[inline(always)]
fn hash3(src: &[u8], pos: usize) -> usize {
    hash3_bytes(src[pos], src[pos + 1], src[pos + 2])
}

#[inline(always)]
fn insert_hash(scratch: &mut DeflateScratch, src: &[u8], pos: usize, base: usize) -> u32 {
    let h = hash3(src, pos);
    let prev = scratch.head[h];
    scratch.prev[pos & WINDOW_MASK] = prev;
    scratch.head[h] = (pos - base) as u32;
    prev
}

/// Inserts all remaining 3-byte hash entries in `start..min(pos + m_len, src.len() - 2)` after
/// emitting a match `(m_len, m_dist)` at `pos`.
///
/// For `m_dist == 1` runs, every byte in `(pos - 1)..(pos + m_len)` equals `src[pos - 1]`, so all
/// interior positions in `start..pos + m_len - 2` share one hash bucket and form a contiguous
/// ascending `prev` chain. Filling those slots across at most two wrap-around slices preserves the
/// exact `head` and `prev` arrays of calling [`insert_hash`] in sequence.
#[inline]
fn insert_match_hashes(
    scratch: &mut DeflateScratch,
    src: &[u8],
    pos: usize,
    m_len: usize,
    m_dist: usize,
    start: usize,
    base: usize,
) {
    let end = (pos + m_len).min(src.len().saturating_sub(MIN_MATCH - 1));
    if m_dist == 1 && m_len >= 6 {
        let rle_end = (pos + m_len - (MIN_MATCH - 1)).min(end);
        if start < rle_end {
            debug_assert!(pos >= 1);
            debug_assert!(start >= base);
            let b = src[pos - 1];
            let h = hash3_bytes(b, b, b);
            let ramp_start = start + 1;
            let ramp_count = rle_end - ramp_start;
            debug_assert!(ramp_count < WINDOW_SIZE);
            scratch.prev[start & WINDOW_MASK] = scratch.head[h];
            let first_idx = ramp_start & WINDOW_MASK;
            let first_len = ramp_count.min(WINDOW_SIZE - first_idx);
            let base_rel = (start - base) as u32;
            let (lo, hi) = scratch.prev.split_at_mut(first_idx);
            for (i, slot) in hi[..first_len].iter_mut().enumerate() {
                *slot = base_rel.wrapping_add(i as u32);
            }
            let mid_rel = base_rel.wrapping_add(first_len as u32);
            for (i, slot) in lo[..ramp_count - first_len].iter_mut().enumerate() {
                *slot = mid_rel.wrapping_add(i as u32);
            }
            scratch.head[h] = (rle_end - 1 - base) as u32;
            for p in rle_end..end {
                insert_hash(scratch, src, p, base);
            }
            return;
        }
    }
    for p in start..end {
        insert_hash(scratch, src, p, base);
    }
}

#[inline(never)]
fn shift_hash_tables(scratch: &mut DeflateScratch, shift: u32) {
    for slot in &mut scratch.head {
        *slot = if *slot == NONE || *slot < shift { NONE } else { *slot - shift };
    }
    for slot in &mut scratch.prev {
        *slot = if *slot == NONE || *slot < shift { NONE } else { *slot - shift };
    }
}

#[cold]
#[inline(never)]
fn slide_window(scratch: &mut DeflateScratch, base: &mut usize) {
    shift_hash_tables(scratch, SLIDE_BY as u32);
    *base += SLIDE_BY;
}

fn find_match(
    src: &[u8],
    scratch: &DeflateScratch,
    pos: usize,
    base: usize,
    mut cand_rel: u32,
    prev_len: usize,
    cfg: LevelConfig,
) -> (usize, usize) {
    let max_len = (src.len() - pos).min(MAX_MATCH);
    if max_len < MIN_MATCH || prev_len >= max_len {
        return (0, 0);
    }
    let min_pos = pos.saturating_sub(WINDOW_SIZE);
    let mut chain = if prev_len >= cfg.good_len {
        cfg.max_chain >> 2
    } else {
        cfg.max_chain
    };
    let nice_len = cfg.nice_len.min(max_len);
    let mut best_len = prev_len.max(MIN_MATCH - 1);
    let mut best_dist = 0usize;
    let b0 = src[pos];
    let b1 = src[pos + 1];
    let b2 = src[pos + 2];
    let mut end_byte = src[pos + best_len];

    while cand_rel != NONE && chain > 0 {
        chain -= 1;
        let cand = base + cand_rel as usize;
        if cand < min_pos || cand >= pos {
            break;
        }
        if src[cand + best_len] == end_byte
            && src[cand] == b0
            && src[cand + 1] == b1
            && src[cand + 2] == b2
        {
            let mut mlen = 3usize;
            while mlen + 8 <= max_len {
                let a_s = &src[cand + mlen..cand + mlen + 8];
                let b_s = &src[pos + mlen..pos + mlen + 8];
                let a = u64::from_le_bytes([
                    a_s[0], a_s[1], a_s[2], a_s[3], a_s[4], a_s[5], a_s[6], a_s[7],
                ]);
                let b = u64::from_le_bytes([
                    b_s[0], b_s[1], b_s[2], b_s[3], b_s[4], b_s[5], b_s[6], b_s[7],
                ]);
                if a != b {
                    mlen += ((a ^ b).trailing_zeros() >> 3) as usize;
                    break;
                }
                mlen += 8;
            }
            while mlen < max_len && src[cand + mlen] == src[pos + mlen] {
                mlen += 1;
            }
            if mlen > best_len {
                best_len = mlen;
                best_dist = pos - cand;
                if best_len >= nice_len {
                    break;
                }
                end_byte = src[pos + best_len];
            }
        }
        cand_rel = scratch.prev[cand & WINDOW_MASK];
    }

    if best_dist == 0 {
        (0, 0)
    } else {
        (best_len, best_dist)
    }
}

#[inline]
fn write_stored_block(chunk: &[u8], is_final: bool, out: &mut Vec<u8>) {
    debug_assert!(chunk.len() <= MAX_STORED_BLOCK);
    let n = chunk.len() as u16;
    out.push(u8::from(is_final));
    out.extend_from_slice(&n.to_le_bytes());
    out.extend_from_slice(&(!n).to_le_bytes());
    out.extend_from_slice(chunk);
}

fn write_stored_stream(src: &[u8], is_final: bool, out: &mut Vec<u8>) {
    if src.is_empty() {
        if is_final {
            out.extend_from_slice(&[0x01, 0x00, 0x00, 0xff, 0xff]);
        }
        return;
    }
    let total_blocks = src.len().div_ceil(MAX_STORED_BLOCK);
    out.reserve(src.len() + total_blocks * 5);
    let mut offset = 0usize;
    while offset < src.len() {
        let end = (offset + MAX_STORED_BLOCK).min(src.len());
        write_stored_block(&src[offset..end], is_final && end == src.len(), out);
        offset = end;
    }
}

fn flush_block(
    bw: &mut BitWriter<'_>,
    raw: &[u8],
    bfinal: bool,
    scratch: &mut DeflateScratch,
) {
    scratch.litlen_freq[usize::from(END_OF_BLOCK)] = 1;

    let mut extra_bits = 0usize;
    for i in 0..29 {
        extra_bits += scratch.litlen_freq[257 + i] as usize * usize::from(LEN_EXTRA[i]);
    }
    for i in 0..MAX_DIST_SYMS {
        extra_bits += scratch.dist_freq[i] as usize * usize::from(DIST_EXTRA[i]);
    }

    let pad = (8 - ((bw.bit_offset() + 3) & 7)) & 7;
    let stored_bits = 3 + pad + 32 + raw.len() * 8;

    let mut fixed_bits = 3 + extra_bits;
    for (s, &f) in scratch.litlen_freq.iter().enumerate() {
        fixed_bits += f as usize * usize::from(FIXED_LITLEN_LENGTHS[s]);
    }
    for &f in &scratch.dist_freq {
        fixed_bits += f as usize * 5;
    }

    let mut ll_lens = [0u8; MAX_LITLEN_SYMS];
    let mut d_lens = [0u8; MAX_DIST_SYMS];
    build_code_lengths(&scratch.litlen_freq, MAX_BITS, &mut ll_lens);
    build_code_lengths(&scratch.dist_freq, MAX_BITS, &mut d_lens);

    let mut hlit = MAX_LITLEN_SYMS;
    while hlit > 257 && ll_lens[hlit - 1] == 0 {
        hlit -= 1;
    }
    let mut hdist = MAX_DIST_SYMS;
    while hdist > 1 && d_lens[hdist - 1] == 0 {
        hdist -= 1;
    }

    let mut combined = [0u8; MAX_LITLEN_SYMS + MAX_DIST_SYMS];
    combined[..hlit].copy_from_slice(&ll_lens[..hlit]);
    combined[hlit..hlit + hdist].copy_from_slice(&d_lens[..hdist]);

    let mut cl_freq = [0u32; MAX_CL_SYMS];
    rle_code_lengths(
        &combined[..hlit + hdist],
        &mut scratch.cl_rle,
        &mut scratch.cl_extra,
        &mut cl_freq,
    );

    let mut cl_lens = [0u8; MAX_CL_SYMS];
    let cl_active = build_code_lengths(&cl_freq, MAX_CL_BITS, &mut cl_lens);

    let mut hclen = MAX_CL_SYMS;
    while hclen > 4 && cl_lens[CODE_LEN_ORDER[hclen - 1]] == 0 {
        hclen -= 1;
    }

    let dyn_bits = if cl_active >= 2 {
        let mut bits = 3 + 14 + hclen * 3 + extra_bits;
        for (s, &f) in cl_freq.iter().enumerate() {
            bits += f as usize * usize::from(cl_lens[s]);
        }
        bits += cl_freq[16] as usize * 2 + cl_freq[17] as usize * 3 + cl_freq[18] as usize * 7;
        for (s, &f) in scratch.litlen_freq.iter().enumerate() {
            bits += f as usize * usize::from(ll_lens[s]);
        }
        for (s, &f) in scratch.dist_freq.iter().enumerate() {
            bits += f as usize * usize::from(d_lens[s]);
        }
        bits
    } else {
        usize::MAX
    };

    let final_bit = u32::from(bfinal);
    if stored_bits <= fixed_bits && stored_bits <= dyn_bits {
        bw.write_bits(final_bit, 3);
        bw.align_byte();
        let n = raw.len() as u16;
        bw.out.extend_from_slice(&n.to_le_bytes());
        bw.out.extend_from_slice(&(!n).to_le_bytes());
        bw.out.extend_from_slice(raw);
    } else if fixed_bits <= dyn_bits {
        bw.write_bits(final_bit | (1 << 1), 3);
        write_tokens(
            bw,
            &scratch.tokens,
            &FIXED_ENC_LITLEN,
            &FIXED_LITLEN_LENGTHS,
            &FIXED_ENC_DIST,
            &FIXED_DIST_LENGTHS,
        );
    } else {
        bw.write_bits(final_bit | (2 << 1), 3);
        bw.write_bits((hlit - 257) as u32, 5);
        bw.write_bits((hdist - 1) as u32, 5);
        bw.write_bits((hclen - 4) as u32, 4);
        for &slot in &CODE_LEN_ORDER[..hclen] {
            bw.write_bits(u32::from(cl_lens[slot]), 3);
        }
        let mut cl_codes = [0u16; MAX_CL_SYMS];
        build_enc_codes(&cl_lens, MAX_CL_BITS, &mut cl_codes);
        for (&sym, &extra) in scratch.cl_rle.iter().zip(scratch.cl_extra.iter()) {
            let s = usize::from(sym);
            bw.write_bits(u32::from(cl_codes[s]), u32::from(cl_lens[s]));
            match sym {
                16 => bw.write_bits(u32::from(extra), 2),
                17 => bw.write_bits(u32::from(extra), 3),
                18 => bw.write_bits(u32::from(extra), 7),
                _ => {}
            }
        }
        let mut ll_codes = [0u16; MAX_LITLEN_SYMS];
        let mut d_codes = [0u16; MAX_DIST_SYMS];
        build_enc_codes(&ll_lens, MAX_BITS, &mut ll_codes);
        build_enc_codes(&d_lens, MAX_BITS, &mut d_codes);
        write_tokens(bw, &scratch.tokens, &ll_codes, &ll_lens, &d_codes, &d_lens);
    }

    scratch.reset_block();
}

#[inline]
fn write_tokens(
    bw: &mut BitWriter<'_>,
    tokens: &[u32],
    ll_codes: &[u16],
    ll_lens: &[u8],
    d_codes: &[u16],
    d_lens: &[u8],
) {
    for &tok in tokens {
        if tok & FLAG_MATCH == 0 {
            let s = tok as usize;
            bw.write_bits(u32::from(ll_codes[s]), u32::from(ll_lens[s]));
        } else {
            let len = (((tok & !FLAG_MATCH) >> 16) as usize) + 3;
            let dist = ((tok & 0xffff) as usize) + 1;
            let (lsym, lextra, lval) = length_to_code(len);
            bw.write_bits(u32::from(ll_codes[lsym]), u32::from(ll_lens[lsym]));
            if lextra > 0 {
                bw.write_bits(u32::from(lval), u32::from(lextra));
            }
            let (dsym, dextra, dval) = dist_to_code(dist);
            bw.write_bits(u32::from(d_codes[dsym]), u32::from(d_lens[dsym]));
            if dextra > 0 {
                bw.write_bits(u32::from(dval), u32::from(dextra));
            }
        }
    }
    let eob = usize::from(END_OF_BLOCK);
    bw.write_bits(u32::from(ll_codes[eob]), u32::from(ll_lens[eob]));
}

struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    buf: u64,
    len: u32,
}

impl<'a> BitWriter<'a> {
    #[inline]
    fn new(out: &'a mut Vec<u8>) -> Self {
        Self { out, buf: 0, len: 0 }
    }

    #[inline(always)]
    fn bit_offset(&self) -> usize {
        (self.len & 7) as usize
    }

    #[inline(always)]
    fn write_bits(&mut self, val: u32, n: u32) {
        self.buf |= u64::from(val) << self.len;
        self.len += n;
        if self.len >= 32 {
            self.out.extend_from_slice(&(self.buf as u32).to_le_bytes());
            self.buf >>= 32;
            self.len -= 32;
        }
    }

    #[inline]
    fn align_byte(&mut self) {
        while self.len >= 8 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf >>= 8;
            self.len -= 8;
        }
        if self.len > 0 {
            self.out.push((self.buf & 0xff) as u8);
            self.buf = 0;
            self.len = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use alloc::vec::Vec;

    use super::{
        DeflateScratch, MAX_MATCH, MIN_MATCH, NONE, WINDOW_SIZE, hash3_bytes, insert_hash,
        insert_match_hashes,
    };

    fn seed_scratch(scratch: &mut DeflateScratch) {
        scratch.prepare_lz77();
        for (i, slot) in scratch.head.iter_mut().enumerate() {
            *slot = (i as u32).wrapping_mul(0x9e37_79b9);
        }
        for (i, slot) in scratch.prev.iter_mut().enumerate() {
            *slot = (i as u32).wrapping_mul(0x85eb_ca6b);
        }
    }

    #[test]
    fn rle_insert_match_hashes_matches_scalar() {
        let mut scalar = DeflateScratch::new();
        let mut fast = DeflateScratch::new();
        seed_scratch(&mut scalar);
        let init_head = scalar.head.clone();
        let init_prev = scalar.prev.clone();
        fast.prepare_lz77();

        let mut src = Vec::new();
        let positions = [
            1usize,
            123,
            WINDOW_SIZE - 10,
            WINDOW_SIZE - 3,
            WINDOW_SIZE - 2,
            WINDOW_SIZE - 1,
            WINDOW_SIZE,
        ];
        let lengths = [3usize, 4, 5, 6, 7, 8, 16, 257, MAX_MATCH];

        for &pos in &positions {
            let bases = [0usize, pos.saturating_sub(1), pos / 2];
            for &m_len in &lengths {
                for tail in 0usize..=3 {
                    let run_byte = ((pos ^ m_len ^ tail) & 0xff) as u8;
                    src.clear();
                    src.resize(pos + m_len + tail, 0x11);
                    for (i, slot) in src[..pos - 1].iter_mut().enumerate() {
                        *slot = i.wrapping_mul(31) as u8;
                    }
                    src[pos - 1..pos + m_len].fill(run_byte);
                    for t in 0..tail {
                        src[pos + m_len + t] = run_byte.wrapping_add(1 + t as u8);
                    }

                    let h = hash3_bytes(run_byte, run_byte, run_byte);
                    for &base in &bases {
                        for skip in [1usize, 2] {
                            let start = pos + skip;
                            for seed_head in [NONE, (pos - base) as u32] {
                                scalar.head.copy_from_slice(&init_head);
                                scalar.prev.copy_from_slice(&init_prev);
                                scalar.head[h] = seed_head;
                                fast.head.copy_from_slice(&scalar.head);
                                fast.prev.copy_from_slice(&scalar.prev);

                                let end =
                                    (pos + m_len).min(src.len().saturating_sub(MIN_MATCH - 1));
                                for p in start..end {
                                    insert_hash(&mut scalar, &src, p, base);
                                }
                                insert_match_hashes(&mut fast, &src, pos, m_len, 1, start, base);

                                assert_eq!(
                                    fast.head, scalar.head,
                                    "head mismatch pos={pos} m_len={m_len} tail={tail} base={base} skip={skip}"
                                );
                                assert_eq!(
                                    fast.prev, scalar.prev,
                                    "prev mismatch pos={pos} m_len={m_len} tail={tail} base={base} skip={skip}"
                                );
                            }
                        }
                    }
                }
            }
        }
    }
}
