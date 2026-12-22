//! RFC 8878 Zstandard encoder emitting Raw, RLE, and compressed blocks (bounded hash-chain LZ77
//! with predefined/RLE FSE sequence tables and optional 32-bit `xxHash64` content checksums).

use alloc::vec::Vec;

use crate::decode::ZSTD_MAGIC_BYTES;
use crate::error::{MAX_BLOCK_SIZE, MAX_WINDOW_LOG, MIN_WINDOW_LOG};
use crate::fse::{
    FseEncTable, PredefEncTables, RevBitWriter, ll_code_and_extra, ml_code_and_extra,
    of_code_and_extra,
};
use crate::xxhash64::xxhash64;

/// Default balanced compression level.
pub const DEFAULT_LEVEL: i32 = 3;

/// Default frame `window_log` (`2^20 = 1 MiB`).
pub const DEFAULT_WINDOW_LOG: u32 = 20;

const HASH_BITS: u32 = 14;
const HASH_SIZE: usize = 1 << HASH_BITS;
pub(crate) const ENC_WINDOW: usize = 65_536;
pub(crate) const ENC_WINDOW_MASK: usize = ENC_WINDOW - 1;
const NONE: u32 = u32::MAX;
const SLIDE_AT: usize = 0x4000_0000;

/// Options controlling RFC 8878 frame compression.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodeOptions {
    /// Compression level: `<= 0` stores Raw/RLE blocks without LZ77; `1..=22` enables hash-chain
    /// LZ77 with increasing search depth (values above `22` clamp to `22`).
    pub level: i32,
    /// Frame window exponent (`10..=31`, clamped when writing headers; default `20` = 1 MiB).
    pub window_log: u32,
    /// When `true`, sets `Content_Checksum_flag` and appends the low 32 bits of `xxHash64`.
    pub checksum: bool,
}

impl EncodeOptions {
    /// Creates encoding options at `level` with [`DEFAULT_WINDOW_LOG`] and checksum disabled.
    #[inline]
    pub const fn new(level: i32) -> Self {
        Self { level, window_log: DEFAULT_WINDOW_LOG, checksum: false }
    }

    /// Sets the frame `window_log` exponent (clamped to `10..=31`).
    #[inline]
    pub const fn with_window_log(self, window_log: u32) -> Self {
        Self { window_log, ..self }
    }

    /// Enables or disables the trailing 32-bit `xxHash64` content checksum.
    #[inline]
    pub const fn with_checksum(self, checksum: bool) -> Self {
        Self { checksum, ..self }
    }
}

impl Default for EncodeOptions {
    #[inline]
    fn default() -> Self {
        Self::new(DEFAULT_LEVEL)
    }
}

#[derive(Clone, Copy, Debug)]
struct EncodedSeq {
    ll_code: u8,
    ll_bits: u8,
    ll_extra: u32,
    of_code: u8,
    of_extra: u32,
    ml_code: u8,
    ml_bits: u8,
    ml_extra: u32,
}

/// Reusable scratch storage for compression across repeated calls.
#[derive(Clone, Debug, Default)]
pub struct EncodeScratch {
    head: Vec<u32>,
    prev: Vec<u32>,
    literals: Vec<u8>,
    seqs: Vec<EncodedSeq>,
    comp_buf: Vec<u8>,
    predef: Option<PredefEncTables>,
}

impl EncodeScratch {
    /// Creates an empty scratch buffer (allocates nothing until the first compressed block).
    #[inline]
    pub const fn new() -> Self {
        Self { head: Vec::new(), prev: Vec::new(), literals: Vec::new(), seqs: Vec::new(), comp_buf: Vec::new(), predef: None }
    }

    /// Clears transient hash chains and staging buffers while retaining backing capacities.
    pub fn clear(&mut self) {
        self.head.fill(NONE);
        self.prev.fill(NONE);
        self.literals.clear();
        self.seqs.clear();
        self.comp_buf.clear();
    }

    fn ensure_lz77(&mut self) {
        if self.head.len() != HASH_SIZE {
            self.head.resize(HASH_SIZE, NONE);
        }
        if self.prev.len() != ENC_WINDOW {
            self.prev.resize(ENC_WINDOW, NONE);
        }
        if self.predef.is_none() {
            self.predef = Some(PredefEncTables::new());
        }
    }

    #[inline]
    fn insert(&mut self, src: &[u8], pos: usize) {
        let h = hash4(src, pos);
        self.prev[pos & ENC_WINDOW_MASK] = self.head[h];
        self.head[h] = pos as u32;
    }

    #[cfg(feature = "std")]
    pub(crate) fn slide(&mut self, drop_n: u32) {
        for slot in &mut self.head {
            if *slot != NONE {
                *slot = slot.checked_sub(drop_n).unwrap_or(NONE);
            }
        }
        for slot in &mut self.prev {
            if *slot != NONE {
                *slot = slot.checked_sub(drop_n).unwrap_or(NONE);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct LevelConfig {
    max_chain: usize,
    nice_len: usize,
    max_insert: usize,
}

#[inline]
fn level_config(level: i32) -> LevelConfig {
    let (max_chain, nice_len, max_insert) = match level.clamp(1, 22) {
        1 => (4, 16, 0),
        2..=3 => (8, 32, 2),
        4..=6 => (16, 64, 8),
        7..=12 => (32, 128, 16),
        13..=18 => (64, 256, 32),
        _ => (128, 512, 64),
    };
    LevelConfig { max_chain, nice_len, max_insert }
}

#[inline]
fn hash4(src: &[u8], pos: usize) -> usize {
    let v = u32::from_le_bytes([src[pos], src[pos + 1], src[pos + 2], src[pos + 3]]);
    (v.wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
}

#[inline]
fn match_len(src: &[u8], a: usize, b: usize, limit: usize) -> usize {
    let (ca, ra) = src[a..a + limit].as_chunks::<8>();
    let (cb, rb) = src[b..b + limit].as_chunks::<8>();
    for (idx, (wa, wb)) in ca.iter().zip(cb).enumerate() {
        let diff = u64::from_le_bytes(*wa) ^ u64::from_le_bytes(*wb);
        if diff != 0 {
            return idx * 8 + (diff.trailing_zeros() >> 3) as usize;
        }
    }
    let base = ca.len() * 8;
    for (idx, (&ba, &bb)) in ra.iter().zip(rb).enumerate() {
        if ba != bb {
            return base + idx;
        }
    }
    limit
}

#[inline]
fn is_all_same_byte(bytes: &[u8]) -> bool {
    let Some((&first, _)) = bytes.split_first() else {
        return true;
    };
    let pattern = u64::from_le_bytes([first; 8]);
    let (chunks, rem) = bytes.as_chunks::<8>();
    chunks.iter().all(|chunk| u64::from_le_bytes(*chunk) == pattern)
        && rem.iter().all(|&b| b == first)
}

#[inline]
fn encode_offset(rep: &mut [usize; 3], offset: usize, lit_len: usize) -> usize {
    if lit_len > 0 {
        if offset == rep[0] {
            1
        } else if offset == rep[1] {
            rep.swap(0, 1);
            2
        } else if offset == rep[2] {
            *rep = [rep[2], rep[0], rep[1]];
            3
        } else {
            *rep = [offset, rep[0], rep[1]];
            offset + 3
        }
    } else if offset == rep[1] {
        rep.swap(0, 1);
        1
    } else if offset == rep[2] {
        *rep = [rep[2], rep[0], rep[1]];
        2
    } else if rep[0] > 1 && offset == rep[0] - 1 {
        *rep = [offset, rep[0], rep[1]];
        3
    } else {
        *rep = [offset, rep[0], rep[1]];
        offset + 3
    }
}

#[derive(Clone, Copy)]
enum SeqEncoder<'a> {
    Predef(&'a FseEncTable),
    Rle(u8),
}

impl SeqEncoder<'_> {
    #[inline]
    fn mode_bits(self) -> u8 {
        match self { Self::Predef(_) => 0, Self::Rle(_) => 1 }
    }
    #[inline]
    fn accuracy_log(self) -> u8 {
        match self { Self::Predef(t) => t.accuracy_log, Self::Rle(_) => 0 }
    }
    #[inline]
    fn init_state(self, sym: u8) -> u16 {
        match self { Self::Predef(t) => t.init_state(sym), Self::Rle(_) => 0 }
    }
    #[inline]
    fn encode(self, state: u16, sym: u8) -> (u16, u32, u8) {
        match self { Self::Predef(t) => t.encode(state, sym), Self::Rle(_) => (0, 0, 0) }
    }
}

fn pick_seq_encoder<'a>(
    seqs: &[EncodedSeq],
    predef: &'a FseEncTable,
    code_of: impl Fn(&EncodedSeq) -> u8,
) -> SeqEncoder<'a> {
    let first = code_of(&seqs[0]);
    if seqs.len() >= 2 && seqs[1..].iter().all(|s| code_of(s) == first) {
        SeqEncoder::Rle(first)
    } else {
        SeqEncoder::Predef(predef)
    }
}

#[inline]
fn write_block_header(out: &mut Vec<u8>, last: bool, kind: u32, size: usize) {
    let bh = u32::from(last) | (kind << 1) | ((size as u32) << 3);
    out.extend_from_slice(&[bh as u8, (bh >> 8) as u8, (bh >> 16) as u8]);
}

pub(crate) fn write_frame_header(
    out: &mut Vec<u8>,
    content_size: Option<u64>,
    window_log: u32,
    checksum: bool,
) -> (u64, usize) {
    let wlog = window_log.clamp(MIN_WINDOW_LOG, MAX_WINDOW_LOG);
    let win_bytes = 1u64 << wlog;
    let single_segment = content_size.is_some_and(|sz| sz <= win_bytes);
    let fcs_flag: u8 = match content_size {
        None => 0,
        Some(sz) if single_segment && sz <= 255 => 0,
        Some(sz) if (256..=65_791).contains(&sz) => 1,
        Some(sz) if sz <= u64::from(u32::MAX) => 2,
        Some(_) => 3,
    };
    out.extend_from_slice(&ZSTD_MAGIC_BYTES);
    let fhd = (fcs_flag << 6) | (u8::from(single_segment) << 5) | (u8::from(checksum) << 2);
    out.push(fhd);
    if !single_segment {
        let wd = ((wlog - MIN_WINDOW_LOG) as u8) << 3;
        out.push(wd);
    }
    if let Some(sz) = content_size {
        match (fcs_flag, single_segment) {
            (0, true) => out.push(sz as u8),
            (1, _) => out.extend_from_slice(&((sz - 256) as u16).to_le_bytes()),
            (2, _) => out.extend_from_slice(&(sz as u32).to_le_bytes()),
            (3, _) => out.extend_from_slice(&sz.to_le_bytes()),
            _ => {}
        }
    }
    let effective_window = if single_segment {
        content_size.unwrap_or(0)
    } else {
        win_bytes
    };
    let max_block_size = MAX_BLOCK_SIZE.min(usize::try_from(effective_window).unwrap_or(usize::MAX));
    (effective_window, max_block_size)
}

fn write_raw_or_rle_literals(out: &mut Vec<u8>, literals: &[u8]) {
    let is_rle = literals.len() >= 2 && is_all_same_byte(literals);
    let lit_type: u8 = u8::from(is_rle);
    let len = literals.len();
    if len < 32 {
        out.push(((len as u8) << 3) | lit_type);
    } else if len < 4096 {
        let v = ((len as u16) << 4) | (1 << 2) | u16::from(lit_type);
        out.extend_from_slice(&v.to_le_bytes());
    } else {
        let v = ((len as u32) << 4) | (3 << 2) | u32::from(lit_type);
        out.extend_from_slice(&[v as u8, (v >> 8) as u8, (v >> 16) as u8]);
    }
    if is_rle {
        out.push(literals[0]);
    } else {
        out.extend_from_slice(literals);
    }
}

fn encode_sequences_section(
    seqs: &[EncodedSeq],
    predef: &PredefEncTables,
    out: &mut Vec<u8>,
) {
    let n = seqs.len();
    if n < 128 {
        out.push(n as u8);
    } else if n < 0x7F00 {
        out.push(((n >> 8) + 128) as u8);
        out.push((n & 0xFF) as u8);
    } else {
        let r = n - 0x7F00;
        out.push(255);
        out.push((r & 0xFF) as u8);
        out.push(((r >> 8) & 0xFF) as u8);
    }
    let ll_enc = pick_seq_encoder(seqs, &predef.ll, |s| s.ll_code);
    let of_enc = pick_seq_encoder(seqs, &predef.of, |s| s.of_code);
    let ml_enc = pick_seq_encoder(seqs, &predef.ml, |s| s.ml_code);
    out.push((ll_enc.mode_bits() << 6) | (of_enc.mode_bits() << 4) | (ml_enc.mode_bits() << 2));
    if let SeqEncoder::Rle(sym) = ll_enc {
        out.push(sym);
    }
    if let SeqEncoder::Rle(sym) = of_enc {
        out.push(sym);
    }
    if let SeqEncoder::Rle(sym) = ml_enc {
        out.push(sym);
    }

    let mut bw = RevBitWriter::new(out);
    let last = seqs[n - 1];
    let mut ll_s = ll_enc.init_state(last.ll_code);
    let mut of_s = of_enc.init_state(last.of_code);
    let mut ml_s = ml_enc.init_state(last.ml_code);
    bw.write_bits(last.ll_extra, last.ll_bits);
    bw.write_bits(last.ml_extra, last.ml_bits);
    bw.write_bits(last.of_extra, last.of_code);
    for s in seqs[..n - 1].iter().rev() {
        let (s_of, b, nb) = of_enc.encode(of_s, s.of_code);
        of_s = s_of; bw.write_bits(b, nb);
        let (s_ml, b, nb) = ml_enc.encode(ml_s, s.ml_code);
        ml_s = s_ml; bw.write_bits(b, nb);
        let (s_ll, b, nb) = ll_enc.encode(ll_s, s.ll_code);
        ll_s = s_ll; bw.write_bits(b, nb);
        bw.write_bits(s.ll_extra, s.ll_bits);
        bw.write_bits(s.ml_extra, s.ml_bits);
        bw.write_bits(s.of_extra, s.of_code);
    }
    bw.write_bits(u32::from(ml_s), ml_enc.accuracy_log());
    bw.write_bits(u32::from(of_s), of_enc.accuracy_log());
    bw.write_bits(u32::from(ll_s), ll_enc.accuracy_log());
    bw.finish();
}

pub(crate) fn encode_block(
    src: &[u8],
    block_start: usize,
    block_end: usize,
    last: bool,
    level: i32,
    effective_window: u64,
    rep: &mut [usize; 3],
    scratch: &mut EncodeScratch,
    out: &mut Vec<u8>,
) {
    let block = &src[block_start..block_end];
    let block_len = block.len();
    if block_len == 0 {
        write_block_header(out, last, 0, 0);
        return;
    }
    if block_len >= 2 && is_all_same_byte(block) {
        write_block_header(out, last, 1, block_len);
        out.push(block[0]);
        return;
    }
    if level <= 0 || block_len < 16 {
        write_block_header(out, last, 0, block_len);
        out.extend_from_slice(block);
        return;
    }

    scratch.ensure_lz77();
    scratch.literals.clear();
    scratch.seqs.clear();
    scratch.comp_buf.clear();

    let cfg = level_config(level);
    let max_dist = usize::try_from(effective_window).unwrap_or(usize::MAX).min(ENC_WINDOW);
    let saved_rep = *rep;
    let mut pos = block_start;
    let mut anchor = block_start;

    while pos < block_end {
        let max_match = block_end - pos;
        let lit_len = pos - anchor;
        let mut best_len = 0usize;
        let mut best_off = 0usize;

        if max_match >= 3 && pos > 0 {
            let rep_cands = if lit_len > 0 {
                [rep[0], rep[1], rep[2]]
            } else {
                [rep[1], rep[2], rep[0].saturating_sub(1)]
            };
            for cand_off in rep_cands {
                if cand_off > 0 && cand_off <= pos && cand_off <= max_dist {
                    let ml = match_len(src, pos - cand_off, pos, max_match);
                    if ml >= 3 && ml > best_len {
                        best_len = ml;
                        best_off = cand_off;
                    }
                }
            }
        }

        let stop_len = cfg.nice_len.min(max_match);
        if max_match >= 4 && best_len < stop_len {
            let h = hash4(src, pos);
            let target4 = u32::from_le_bytes([src[pos], src[pos + 1], src[pos + 2], src[pos + 3]]);
            let mut end_byte = src[pos + best_len];
            let mut cand = scratch.head[h];
            let mut chain = cfg.max_chain;
            let min_pos = pos.saturating_sub(max_dist);
            while cand != NONE && chain > 0 {
                let c = cand as usize;
                if c < min_pos || c >= pos {
                    break;
                }
                if src[c + best_len] == end_byte
                    && u32::from_le_bytes([src[c], src[c + 1], src[c + 2], src[c + 3]]) == target4
                {
                    let ml = 4 + match_len(src, c + 4, pos + 4, max_match - 4);
                    if ml > best_len {
                        best_len = ml;
                        best_off = pos - c;
                        if best_len >= stop_len {
                            break;
                        }
                        end_byte = src[pos + best_len];
                    }
                }
                let next = scratch.prev[c & ENC_WINDOW_MASK];
                if next >= cand {
                    break;
                }
                cand = next;
                chain -= 1;
            }
        }

        if max_match >= 4 {
            scratch.insert(src, pos);
        }

        if best_len >= 3 {
            scratch.literals.extend_from_slice(&src[anchor..pos]);
            let of_val = encode_offset(rep, best_off, lit_len);
            let (ll_code, ll_extra, ll_bits) = ll_code_and_extra(lit_len);
            let (of_code, of_extra, _) = of_code_and_extra(of_val);
            let (ml_code, ml_extra, ml_bits) = ml_code_and_extra(best_len);
            scratch.seqs.push(EncodedSeq {
                ll_code, ll_bits, ll_extra, of_code, of_extra, ml_code, ml_bits, ml_extra,
            });
            let limit = (pos + best_len).min(block_end.saturating_sub(3)).min(pos + 1 + cfg.max_insert);
            for p in (pos + 1)..limit {
                scratch.insert(src, p);
            }
            pos += best_len;
            anchor = pos;
        } else {
            pos += 1;
        }
    }

    if scratch.seqs.is_empty() {
        *rep = saved_rep;
        write_block_header(out, last, 0, block_len);
        out.extend_from_slice(block);
        return;
    }
    scratch.literals.extend_from_slice(&src[anchor..block_end]);
    write_raw_or_rle_literals(&mut scratch.comp_buf, &scratch.literals);
    let predef = scratch.predef.as_ref().expect("predef tables initialized");
    encode_sequences_section(&scratch.seqs, predef, &mut scratch.comp_buf);

    if scratch.comp_buf.len() < block_len {
        write_block_header(out, last, 2, scratch.comp_buf.len());
        out.extend_from_slice(&scratch.comp_buf);
    } else {
        *rep = saved_rep;
        write_block_header(out, last, 0, block_len);
        out.extend_from_slice(block);
    }
}

/// Compresses `src` into a single RFC 8878 Zstandard frame at `level`.
///
/// Levels `<= 0` emit Raw/RLE blocks; `1..=22` enable hash-chain LZ77 with predefined/RLE FSE
/// sequences (values above `22` clamp to `22`).
pub fn compress(src: &[u8], level: i32) -> Vec<u8> {
    compress_with_options(src, EncodeOptions::new(level))
}

/// Compresses `src` into a single RFC 8878 Zstandard frame using `options`.
pub fn compress_with_options(src: &[u8], options: EncodeOptions) -> Vec<u8> {
    let mut scratch = EncodeScratch::new();
    let mut out = Vec::with_capacity(src.len().min(64 * 1024).saturating_add(16));
    compress_with_scratch(src, options, &mut out, &mut scratch);
    out
}

/// Appends a single RFC 8878 Zstandard frame for `src` using `options` into `out`.
pub fn compress_into(src: &[u8], options: EncodeOptions, out: &mut Vec<u8>) {
    let mut scratch = EncodeScratch::new();
    compress_with_scratch(src, options, out, &mut scratch);
}

/// Appends a single RFC 8878 Zstandard frame for `src` using `options` into `out`, reusing
/// `scratch` allocations across calls.
pub fn compress_with_scratch(
    src: &[u8],
    options: EncodeOptions,
    out: &mut Vec<u8>,
    scratch: &mut EncodeScratch,
) {
    scratch.clear();
    let (effective_window, max_block_size) =
        write_frame_header(out, Some(src.len() as u64), options.window_log, options.checksum);
    if src.is_empty() {
        write_block_header(out, true, 0, 0);
    } else {
        let mut rep = [1usize, 4, 8];
        let mut base = 0usize;
        let mut pos = 0usize;
        while pos < src.len() {
            let end = (pos + max_block_size).min(src.len());
            if end - base >= SLIDE_AT {
                scratch.clear();
                base = pos.saturating_sub(ENC_WINDOW);
            }
            let last = end == src.len();
            encode_block(&src[base..], pos - base, end - base, last, options.level, effective_window, &mut rep, scratch, out);
            pos = end;
        }
    }
    if options.checksum {
        let cs = xxhash64(src, 0) as u32;
        out.extend_from_slice(&cs.to_le_bytes());
    }
}

#[cfg(test)]
#[path = "codec_fast_tests.rs"]
mod codec_fast_tests;
