//! Incremental, pull-based RFC 1950 zlib decompressor with a fixed-size sliding window and an
//! explicit state machine.
//!
//! Designed for streaming consumers (such as row-by-row PNG decoding) that must keep peak memory
//! proportional to one scanline plus the 32 KiB DEFLATE window rather than the full uncompressed
//! payload.

use alloc::vec::Vec;

use crate::adler32::Adler32;
use crate::deflate::WINDOW_SIZE;
use crate::error::DeflateError;
use crate::huffman::{
    FIXED_DIST_VIEW, FIXED_LITLEN_VIEW, FLAG_SUBTABLE, HuffmanView, TableKind,
};
use crate::inflate::{
    CL_ROOT_BITS, DEFAULT_MAX_CONSECUTIVE_EMPTY_BLOCKS, DIST_ROOT_BITS, LITLEN_ROOT_BITS,
};
use crate::stream::InflateScratch;
use crate::tables::{
    CODE_LEN_ORDER, DIST_BASE, DIST_EXTRA, END_OF_BLOCK, LEN_BASE, LEN_EXTRA, MAX_BITS,
    MAX_CL_BITS, MAX_CL_SYMS, MAX_DIST_HEADER_SYMS, MAX_DIST_SYMS, MAX_LITLEN_SYMS,
};

/// Minimum unread input bytes for one fast Huffman iteration (an 8-byte refill advances at most 7).
const FAST_IN_MARGIN: usize = 16;
/// Minimum output headroom (RFC 1951 max match length) for one fast Huffman iteration.
const FAST_OUT_MARGIN: usize = 258;
/// Exclusive upper bound on direct-root literal entries (`(symbol << 8) | bit_length`).
const LITERAL_LIMIT: u32 = (END_OF_BLOCK as u32) << 8;

/// Result of one [`ZlibInflater::decompress`] call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InflateProgress {
    /// Number of bytes consumed from `input`.
    pub consumed: usize,
    /// Number of decompressed bytes written into `out`.
    pub written: usize,
    /// `true` once the final DEFLATE block ended and the Adler-32 trailer matched.
    pub done: bool,
}

#[derive(Clone, Copy, Debug)]
enum State {
    ZlibHeader,
    BlockHeader,
    StoredHeader,
    StoredBody { remaining: u16 },
    DynamicCounts,
    DynamicClLens { hlit: u16, hdist: u8, hclen: u8, idx: u8 },
    DynamicCodeLens { hlit: u16, total: u16, idx: u16 },
    DynamicRepeat { hlit: u16, total: u16, idx: u16, val: u8, extra_bits: u8, base: u8 },
    HuffmanSym { fixed: bool },
    PendingLiteral { fixed: bool, byte: u8 },
    HuffmanLenExtra { fixed: bool, base: u16, extra_bits: u8 },
    HuffmanDistSym { fixed: bool, len: u16 },
    HuffmanDistExtra { fixed: bool, len: u16, base: u16, extra_bits: u8 },
    HuffmanCopy { fixed: bool, dist: u16, remaining: u16 },
    ZlibTrailer,
    Done,
    Failed(DeflateError),
}

/// Pull-based RFC 1950 zlib inflater backed by a bounded sliding window (`<= 32 KiB`).
///
/// Accepts arbitrarily fragmented compressed chunks (for example, split PNG `IDAT` chunks) and
/// writes into caller-supplied output slices without ever allocating the full inflated stream.
#[derive(Clone, Debug)]
pub struct ZlibInflater {
    state: State,
    bit_buf: u64,
    bit_len: u32,
    tmp: [u8; 4],
    tmp_len: u8,
    raw_mode: bool,
    bfinal: bool,
    block_emitted: bool,
    empty_blocks: usize,
    max_output_bytes: u64,
    total_out: u64,
    member_start: u64,
    window: Vec<u8>,
    window_size: usize,
    window_mask: usize,
    win_pos: usize,
    adler: Adler32,
    scratch: InflateScratch,
    cl_lens: [u8; MAX_CL_SYMS],
}

impl Default for ZlibInflater {
    #[inline]
    fn default() -> Self { Self::new() }
}

impl ZlibInflater {
    /// Creates a new zlib inflater with no explicit output byte cap.
    pub fn new() -> Self { Self::new_with_limit(u64::MAX) }

    /// Creates a new zlib inflater that rejects any stream emitting more than `max_output_bytes`.
    pub fn new_with_limit(max_output_bytes: u64) -> Self {
        Self {
            state: State::ZlibHeader,
            bit_buf: 0, bit_len: 0,
            tmp: [0; 4], tmp_len: 0,
            raw_mode: false, bfinal: false, block_emitted: false,
            empty_blocks: 0,
            max_output_bytes, total_out: 0, member_start: 0,
            window: Vec::new(), window_size: 0, window_mask: 0, win_pos: 0,
            adler: Adler32::new(),
            scratch: InflateScratch::new(),
            cl_lens: [0; MAX_CL_SYMS],
        }
    }

    #[cfg(feature = "std")]
    pub(crate) fn new_raw_with_limit(max_output_bytes: u64) -> Self {
        let mut inf = Self::new_with_limit(max_output_bytes);
        inf.state = State::BlockHeader;
        inf.raw_mode = true;
        inf
    }

    #[cfg(feature = "std")]
    pub(crate) fn reset_raw_member(&mut self) {
        self.state = State::BlockHeader;
        self.bit_buf = 0; self.bit_len = 0;
        self.tmp = [0; 4]; self.tmp_len = 0;
        self.bfinal = false; self.block_emitted = false; self.empty_blocks = 0;
        self.member_start = self.total_out;
        self.win_pos = 0;
        self.raw_mode = true;
    }

    #[inline(always)]
    pub(crate) fn pop_buffered_byte(&mut self) -> Option<u8> {
        if self.bit_len < 8 { return None; }
        let b = (self.bit_buf & 0xff) as u8;
        self.bit_buf >>= 8;
        self.bit_len -= 8;
        Some(b)
    }

    fn init_window(&mut self, window_size: usize) -> Result<(), DeflateError> {
        let mut window = Vec::new();
        window.try_reserve_exact(window_size).map_err(|_| DeflateError::OutOfMemory)?;
        window.resize(window_size, 0);
        self.window = window;
        self.window_size = window_size;
        self.window_mask = window_size - 1;
        self.win_pos = 0;
        Ok(())
    }

    /// Returns `true` once the stream has completed and its Adler-32 trailer passed verification.
    #[inline]
    pub const fn is_done(&self) -> bool { matches!(self.state, State::Done) }

    /// Returns the total number of decompressed bytes emitted so far.
    #[inline]
    pub const fn total_out(&self) -> u64 { self.total_out }

    /// Returns the number of whole unread input bytes still buffered internally after alignment.
    #[inline]
    pub const fn buffered_input(&self) -> usize { (self.bit_len >> 3) as usize }

    /// Feeds `input` and writes up to `out.len()` decompressed bytes into `out`.
    ///
    /// Continues advancing through zero-output transitions (headers, end-of-block markers, and
    /// the trailing Adler-32 checksum) even when `out` is empty, returning as soon as either more
    /// input bytes are needed, `out` is full before emitting the next byte, or the stream reaches
    /// completion (`done == true`).
    pub fn decompress(
        &mut self, input: &[u8], out: &mut [u8],
    ) -> Result<InflateProgress, DeflateError> {
        if let State::Failed(err) = self.state { return Err(err); }
        let (mut in_pos, mut out_pos, mut adler_pos) = (0usize, 0usize, 0usize);
        if let Err(err) = self.step_loop(input, out, &mut in_pos, &mut out_pos, &mut adler_pos) {
            self.state = State::Failed(err);
            return Err(err);
        }
        if !self.raw_mode && adler_pos < out_pos {
            self.adler.update(&out[adler_pos..out_pos]);
        }
        Ok(InflateProgress { consumed: in_pos, written: out_pos, done: self.is_done() })
    }

    fn step_loop(
        &mut self,
        input: &[u8],
        out: &mut [u8],
        in_pos: &mut usize,
        out_pos: &mut usize,
        adler_pos: &mut usize,
    ) -> Result<(), DeflateError> {
        loop {
            match self.state {
                State::ZlibHeader => {
                    if !self.fill_tmp(2, input, in_pos) { return Ok(()); }
                    let (cmf, flg) = (self.tmp[0], self.tmp[1]);
                    let (cm, cinfo) = (cmf & 0x0f, cmf >> 4);
                    if cm != 8 || cinfo > 7 || ((u16::from(cmf) << 8) | u16::from(flg)) % 31 != 0 {
                        return Err(DeflateError::InvalidHeader);
                    }
                    if flg & 0x20 != 0 { return Err(DeflateError::UnsupportedPresetDict); }
                    self.init_window(1usize << (usize::from(cinfo) + 8))?;
                    self.tmp_len = 0;
                    self.state = State::BlockHeader;
                }
                State::BlockHeader => {
                    let Some(hdr) = self.try_read_bits(3, input, in_pos) else { return Ok(()) };
                    let next = match hdr >> 1 {
                        0 => State::StoredHeader,
                        1 => State::HuffmanSym { fixed: true },
                        2 => State::DynamicCounts,
                        _ => return Err(DeflateError::InvalidBlockType),
                    };
                    if self.window_size == 0 { self.init_window(WINDOW_SIZE)?; }
                    self.bfinal = (hdr & 1) != 0;
                    self.block_emitted = false;
                    if matches!(next, State::StoredHeader) {
                        self.align_byte();
                        self.tmp_len = 0;
                    }
                    self.state = next;
                }
                State::StoredHeader => {
                    if !self.fill_tmp(4, input, in_pos) { return Ok(()); }
                    let len = u16::from_le_bytes([self.tmp[0], self.tmp[1]]);
                    let nlen = u16::from_le_bytes([self.tmp[2], self.tmp[3]]);
                    if len != !nlen { return Err(DeflateError::InvalidStoredLength); }
                    self.tmp_len = 0;
                    if len == 0 {
                        self.finish_block()?;
                    } else {
                        self.check_emit(u64::from(len))?;
                        self.state = State::StoredBody { remaining: len };
                    }
                }
                State::StoredBody { mut remaining } => {
                    while remaining > 0 && *out_pos < out.len() {
                        let Some(b) = self.pop_buffered_byte() else { break };
                        self.push_byte(b, out, out_pos);
                        remaining -= 1;
                    }
                    if remaining > 0 {
                        let take = usize::from(remaining)
                            .min(input.len() - *in_pos)
                            .min(out.len() - *out_pos);
                        if take > 0 {
                            let src = &input[*in_pos..*in_pos + take];
                            out[*out_pos..*out_pos + take].copy_from_slice(src);
                            self.write_window_slice(src);
                            *in_pos += take;
                            *out_pos += take;
                            self.total_out += take as u64;
                            self.block_emitted = true;
                            remaining -= take as u16;
                        }
                    }
                    if remaining == 0 {
                        self.finish_block()?;
                    } else {
                        self.state = State::StoredBody { remaining };
                        return Ok(());
                    }
                }
                State::DynamicCounts => {
                    let Some(hdr) = self.try_read_bits(14, input, in_pos) else { return Ok(()) };
                    let hlit = (hdr & 0x1f) as u16 + 257;
                    let hdist = ((hdr >> 5) & 0x1f) as u8 + 1;
                    let hclen = ((hdr >> 10) & 0x0f) as u8 + 4;
                    if usize::from(hlit) > MAX_LITLEN_SYMS
                        || usize::from(hdist) > MAX_DIST_HEADER_SYMS
                    {
                        return Err(DeflateError::InvalidDynamicHeader);
                    }
                    self.cl_lens = [0; MAX_CL_SYMS];
                    self.state = State::DynamicClLens { hlit, hdist, hclen, idx: 0 };
                }
                State::DynamicClLens { hlit, hdist, hclen, mut idx } => {
                    while idx < hclen {
                        let Some(bits) = self.try_read_bits(3, input, in_pos) else {
                            self.state = State::DynamicClLens { hlit, hdist, hclen, idx };
                            return Ok(());
                        };
                        self.cl_lens[CODE_LEN_ORDER[usize::from(idx)]] = bits as u8;
                        idx += 1;
                    }
                    self.scratch.cl.build(
                        &self.cl_lens, MAX_CL_BITS, CL_ROOT_BITS, TableKind::CodeLength,
                    )?;
                    self.state =
                        State::DynamicCodeLens { hlit, total: hlit + u16::from(hdist), idx: 0 };
                }
                State::DynamicCodeLens { hlit, total, mut idx } => {
                    while idx < total {
                        let cl = self.scratch.cl.as_view();
                        let Some(sym) =
                            try_decode_bits(&mut self.bit_buf, &mut self.bit_len, cl, input, in_pos)?
                        else {
                            self.state = State::DynamicCodeLens { hlit, total, idx };
                            return Ok(());
                        };
                        match sym {
                            0..=15 => {
                                self.scratch.code_lens[usize::from(idx)] = sym as u8;
                                idx += 1;
                            }
                            16..=18 => {
                                if sym == 16 && idx == 0 {
                                    return Err(DeflateError::InvalidDynamicHeader);
                                }
                                let (val, extra_bits, base) = match sym {
                                    16 => (self.scratch.code_lens[usize::from(idx - 1)], 2, 3),
                                    17 => (0, 3, 3),
                                    _ => (0, 7, 11),
                                };
                                self.state = State::DynamicRepeat {
                                    hlit, total, idx, val, extra_bits, base,
                                };
                                break;
                            }
                            _ => return Err(DeflateError::InvalidDynamicHeader),
                        }
                    }
                    if idx == total {
                        if self.scratch.code_lens[usize::from(END_OF_BLOCK)] == 0 {
                            return Err(DeflateError::InvalidHuffmanTree);
                        }
                        let (hlit_u, total_u) = (usize::from(hlit), usize::from(total));
                        let lens = &self.scratch.code_lens;
                        self.scratch.litlen.build(
                            &lens[..hlit_u], MAX_BITS, LITLEN_ROOT_BITS, TableKind::LitLen,
                        )?;
                        self.scratch.dist.build(
                            &lens[hlit_u..total_u], MAX_BITS, DIST_ROOT_BITS, TableKind::Dist,
                        )?;
                        self.state = State::HuffmanSym { fixed: false };
                    }
                }
                State::DynamicRepeat { hlit, total, idx, val, extra_bits, base } => {
                    let Some(extra) = self.try_read_bits(u32::from(extra_bits), input, in_pos)
                    else { return Ok(()) };
                    let (idx_u, repeat) = (usize::from(idx), usize::from(base) + extra as usize);
                    if idx_u + repeat > usize::from(total) {
                        return Err(DeflateError::InvalidDynamicHeader);
                    }
                    self.scratch.code_lens[idx_u..idx_u + repeat].fill(val);
                    self.state = State::DynamicCodeLens { hlit, total, idx: (idx_u + repeat) as u16 };
                }
                State::HuffmanSym { fixed } => {
                    let fast_start = *out_pos;
                    let avail_out = (self.max_output_bytes - self.total_out)
                        .min((out.len() - fast_start) as u64) as usize;
                    if input.len() - *in_pos >= FAST_IN_MARGIN
                        && avail_out >= FAST_OUT_MARGIN
                        && self.bit_len < 64
                    {
                        let (lit, dist) = huffman_views(&self.scratch, fixed);
                        let prev_hist = (self.total_out - self.member_start)
                            .min(self.window_size as u64) as usize;
                        let (consumed, written, eob) = inflate_huffman_fast(
                            &mut self.bit_buf,
                            &mut self.bit_len,
                            lit, dist,
                            &self.window, self.win_pos, prev_hist,
                            &input[*in_pos..],
                            &mut out[fast_start..fast_start + avail_out],
                        );
                        *in_pos += consumed;
                        if written > 0 {
                            // Adler-32 runs once over `out[adler_pos..out_pos]` in `decompress`
                            // and `ZlibTrailer`, so advancing `*out_pos` hashes this burst once.
                            self.write_window_slice(&out[fast_start..fast_start + written]);
                            *out_pos = fast_start + written;
                            self.total_out += written as u64;
                            self.block_emitted = true;
                        }
                        if eob {
                            self.finish_block()?;
                            continue;
                        }
                    }
                    let lit = huffman_views(&self.scratch, fixed).0;
                    let Some(sym) =
                        try_decode_bits(&mut self.bit_buf, &mut self.bit_len, lit, input, in_pos)?
                    else { return Ok(()) };
                    if sym < END_OF_BLOCK {
                        let byte = sym as u8;
                        self.check_emit(1)?;
                        if *out_pos < out.len() {
                            self.push_byte(byte, out, out_pos);
                        } else {
                            self.state = State::PendingLiteral { fixed, byte };
                            return Ok(());
                        }
                    } else if sym == END_OF_BLOCK {
                        self.finish_block()?;
                    } else if sym > 285 {
                        return Err(DeflateError::InvalidSymbol);
                    } else {
                        let lidx = usize::from(sym - 257);
                        let (base, extra_bits) = (LEN_BASE[lidx], LEN_EXTRA[lidx]);
                        self.state = if extra_bits == 0 {
                            State::HuffmanDistSym { fixed, len: base }
                        } else {
                            State::HuffmanLenExtra { fixed, base, extra_bits }
                        };
                    }
                }
                State::PendingLiteral { fixed, byte } => {
                    if *out_pos >= out.len() { return Ok(()); }
                    self.push_byte(byte, out, out_pos);
                    self.state = State::HuffmanSym { fixed };
                }
                State::HuffmanLenExtra { fixed, base, extra_bits } => {
                    let Some(extra) = self.try_read_bits(u32::from(extra_bits), input, in_pos)
                    else { return Ok(()) };
                    self.state = State::HuffmanDistSym { fixed, len: base + extra as u16 };
                }
                State::HuffmanDistSym { fixed, len } => {
                    let dist = huffman_views(&self.scratch, fixed).1;
                    let Some(dsym) =
                        try_decode_bits(&mut self.bit_buf, &mut self.bit_len, dist, input, in_pos)?
                    else { return Ok(()) };
                    let didx = usize::from(dsym);
                    if didx >= MAX_DIST_SYMS { return Err(DeflateError::InvalidSymbol); }
                    let (base, extra_bits) = (DIST_BASE[didx], DIST_EXTRA[didx]);
                    if extra_bits == 0 {
                        self.enter_copy(fixed, len, base)?;
                    } else {
                        self.state = State::HuffmanDistExtra { fixed, len, base, extra_bits };
                    }
                }
                State::HuffmanDistExtra { fixed, len, base, extra_bits } => {
                    let Some(extra) = self.try_read_bits(u32::from(extra_bits), input, in_pos)
                    else { return Ok(()) };
                    self.enter_copy(fixed, len, base + extra as u16)?;
                }
                State::HuffmanCopy { fixed, dist, mut remaining } => {
                    let avail = out.len() - *out_pos;
                    if avail == 0 { return Ok(()); }
                    let (start, d) = (*out_pos, usize::from(dist));
                    let take = usize::from(remaining).min(avail);
                    let from_win = d.min(take);
                    copy_from_window(
                        &self.window, self.win_pos, d, &mut out[start..start + from_win],
                    );
                    if from_win < take {
                        copy_match_within(out, start + from_win, d, take - from_win);
                    }
                    self.write_window_slice(&out[start..start + take]);
                    *out_pos = start + take;
                    self.total_out += take as u64;
                    self.block_emitted = true;
                    remaining -= take as u16;
                    if remaining == 0 {
                        self.state = State::HuffmanSym { fixed };
                    } else {
                        self.state = State::HuffmanCopy { fixed, dist, remaining };
                        return Ok(());
                    }
                }
                State::ZlibTrailer => {
                    if !self.fill_tmp(4, input, in_pos) { return Ok(()); }
                    if *adler_pos < *out_pos {
                        self.adler.update(&out[*adler_pos..*out_pos]);
                        *adler_pos = *out_pos;
                    }
                    if self.adler.checksum() != u32::from_be_bytes(self.tmp) {
                        return Err(DeflateError::ChecksumMismatch);
                    }
                    self.state = State::Done;
                    return Ok(());
                }
                State::Done => return Ok(()),
                State::Failed(err) => return Err(err),
            }
        }
    }

    #[inline(always)]
    fn push_byte(&mut self, byte: u8, out: &mut [u8], out_pos: &mut usize) {
        out[*out_pos] = byte;
        *out_pos += 1;
        self.window[self.win_pos] = byte;
        self.win_pos = (self.win_pos + 1) & self.window_mask;
        self.total_out += 1;
        self.block_emitted = true;
    }

    #[inline]
    fn enter_copy(&mut self, fixed: bool, len: u16, dist: u16) -> Result<(), DeflateError> {
        let max_dist = (self.total_out - self.member_start).min(self.window_size as u64);
        if dist == 0 || u64::from(dist) > max_dist { return Err(DeflateError::InvalidDistance); }
        self.check_emit(u64::from(len))?;
        self.state = State::HuffmanCopy { fixed, dist, remaining: len };
        Ok(())
    }

    #[inline]
    fn check_emit(&self, add: u64) -> Result<(), DeflateError> {
        let next = self.total_out.checked_add(add)
            .ok_or(DeflateError::OutputLimitExceeded { needed: None })?;
        if next > self.max_output_bytes {
            return Err(DeflateError::OutputLimitExceeded { needed: usize::try_from(next).ok() });
        }
        Ok(())
    }

    fn finish_block(&mut self) -> Result<(), DeflateError> {
        if !self.block_emitted {
            self.empty_blocks = self.empty_blocks.saturating_add(1);
            if self.empty_blocks > DEFAULT_MAX_CONSECUTIVE_EMPTY_BLOCKS {
                return Err(DeflateError::TooManyBlocks);
            }
        } else {
            self.empty_blocks = 0;
        }
        if self.bfinal {
            self.align_byte();
            self.tmp_len = 0;
            self.state = if self.raw_mode { State::Done } else { State::ZlibTrailer };
        } else {
            self.state = State::BlockHeader;
        }
        Ok(())
    }

    #[inline]
    fn align_byte(&mut self) {
        let discard = self.bit_len & 7;
        self.bit_buf >>= discard;
        self.bit_len -= discard;
    }

    #[inline]
    fn fill_tmp(&mut self, need: u8, input: &[u8], in_pos: &mut usize) -> bool {
        while self.tmp_len < need {
            let byte = if let Some(b) = self.pop_buffered_byte() {
                b
            } else if *in_pos < input.len() {
                let b = input[*in_pos];
                *in_pos += 1;
                b
            } else {
                return false;
            };
            self.tmp[usize::from(self.tmp_len)] = byte;
            self.tmp_len += 1;
        }
        true
    }

    #[inline(always)]
    fn try_read_bits(&mut self, n: u32, input: &[u8], in_pos: &mut usize) -> Option<u32> {
        if n == 0 { return Some(0); }
        if self.bit_len < n {
            refill_bits(&mut self.bit_buf, &mut self.bit_len, input, in_pos);
            if self.bit_len < n { return None; }
        }
        let val = (self.bit_buf & ((1u64 << n) - 1)) as u32;
        self.bit_buf >>= n;
        self.bit_len -= n;
        Some(val)
    }

    #[inline]
    fn write_window_slice(&mut self, data: &[u8]) {
        if data.len() >= self.window_size {
            self.window.copy_from_slice(&data[data.len() - self.window_size..]);
            self.win_pos = 0;
            return;
        }
        let first = data.len().min(self.window_size - self.win_pos);
        self.window[self.win_pos..self.win_pos + first].copy_from_slice(&data[..first]);
        let rest = data.len() - first;
        if rest > 0 { self.window[..rest].copy_from_slice(&data[first..]); }
        self.win_pos = (self.win_pos + data.len()) & self.window_mask;
    }
}

#[inline(always)]
fn huffman_views(scratch: &InflateScratch, fixed: bool) -> (HuffmanView<'_>, HuffmanView<'_>) {
    if fixed {
        (FIXED_LITLEN_VIEW, FIXED_DIST_VIEW)
    } else {
        (scratch.litlen.as_view(), scratch.dist.as_view())
    }
}

/// Copies `dst.len()` bytes starting `back` bytes before `win_pos` in power-of-two ring `window`.
#[inline(always)]
fn copy_from_window(window: &[u8], win_pos: usize, back: usize, dst: &mut [u8]) {
    let len = dst.len();
    let src = win_pos.wrapping_sub(back) & (window.len() - 1);
    let first = len.min(window.len() - src);
    dst[..first].copy_from_slice(&window[src..src + first]);
    if first < len { dst[first..].copy_from_slice(&window[..len - first]); }
}

/// Copies an LZ77 match of `len` bytes from `out_pos - dist` into `out[out_pos..out_pos + len]`.
#[inline(always)]
fn copy_match_within(out: &mut [u8], out_pos: usize, dist: usize, len: usize) {
    let start = out_pos - dist;
    if dist >= len {
        out.copy_within(start..start + len, out_pos);
    } else if dist == 1 {
        let byte = out[start];
        out[out_pos..out_pos + len].fill(byte);
    } else {
        // Overlapping match (`1 < dist < len`): exponential doubling uses `O(log len)` copies.
        let (mut avail, mut dst, mut rem) = (dist, out_pos, len);
        while rem > avail {
            out.copy_within(start..start + avail, dst);
            dst += avail;
            rem -= avail;
            avail <<= 1;
        }
        out.copy_within(start..start + rem, dst);
    }
}

/// Guarded 64-bit fast Huffman and bulk window-copy loop for `State::HuffmanSym`.
///
/// Caller ensures `input.len() >= FAST_IN_MARGIN`, `out.len() >= FAST_OUT_MARGIN`, `out.len()`
/// fits within remaining `max_output_bytes`, `window.len()` is a non-zero power of two,
/// `*bit_len < 64`, and bits at `>= *bit_len` in `*bit_buf` are zero. Returns `(consumed,
/// written, eob)` with the zero-masked `*bit_buf` invariant restored on every exit; subtables,
/// empty tables, and invalid symbols or distances leave the token unconsumed for the slow path.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn inflate_huffman_fast(
    bit_buf: &mut u64,
    bit_len: &mut u32,
    lit: HuffmanView<'_>,
    dist_table: HuffmanView<'_>,
    window: &[u8],
    win_pos: usize,
    prev_hist: usize,
    input: &[u8],
    out: &mut [u8],
) -> (usize, usize, bool) {
    let (lit_tb, dist_tb) = (usize::from(lit.table_bits), usize::from(dist_table.table_bits));
    if lit_tb == 0 || lit_tb > LITLEN_ROOT_BITS || dist_tb > DIST_ROOT_BITS || *bit_len >= 64 {
        return (0, 0, false);
    }
    let Some(lit_root) = lit.entries.get(..(1usize << lit_tb)) else { return (0, 0, false) };
    let dist_root = if dist_tb == 0 {
        &[]
    } else {
        let Some(s) = dist_table.entries.get(..(1usize << dist_tb)) else { return (0, 0, false) };
        s
    };
    let lit_mask = (lit_root.len() as u64) - 1;
    let dist_mask = (dist_root.len() as u64).saturating_sub(1);
    let (fast_in_end, fast_out_end) = (input.len() - FAST_IN_MARGIN, out.len() - FAST_OUT_MARGIN);
    let (mut pos, mut out_pos, mut eob) = (0usize, 0usize, false);
    let (mut buf, mut blen) = (*bit_buf, *bit_len);

    while pos <= fast_in_end && out_pos <= fast_out_end {
        // Branchless refill (`blen in 0..=63`): loads 8 bytes, advances `pos` by `0..=7`, and
        // raises `blen` into `56..=63`. Any bits at `>= blen` came from `input[pos..]` on a prior
        // refill so OR-ing is idempotent; the exit epilogue masks them back to zero.
        let Some(chunk) = input[pos..].first_chunk::<8>() else { break };
        buf |= u64::from_le_bytes(*chunk) << blen;
        pos += ((63 - blen) >> 3) as usize;
        blen |= 56;

        // Worst-case draw per refill: `10 + 10 = 20` (2 literals) or `10 + 10 + 5 + 8 + 13 = 46`
        // (1 literal + 1 direct-root match), both `<= 56`.
        let mut entry = lit_root[(buf & lit_mask) as usize];
        let mut n = entry & 0xff;
        if entry < LITERAL_LIMIT && n != 0 {
            let b0 = (entry >> 8) as u8;
            buf >>= n; blen -= n;
            entry = lit_root[(buf & lit_mask) as usize];
            n = entry & 0xff;
            if entry < LITERAL_LIMIT && n != 0 {
                out[out_pos] = b0;
                out[out_pos + 1] = (entry >> 8) as u8;
                out_pos += 2;
                buf >>= n; blen -= n;
                continue;
            }
            out[out_pos] = b0;
            out_pos += 1;
            if out_pos > fast_out_end { break; }
        }

        if entry & FLAG_SUBTABLE != 0 || n == 0 { break; }
        let sym = (entry >> 8) as u16;
        if sym == END_OF_BLOCK {
            buf >>= n; blen -= n;
            eob = true;
            break;
        }
        if sym > 285 || dist_root.is_empty() { break; }

        let (tok_buf, tok_blen) = (buf, blen);
        buf >>= n; blen -= n;
        let lidx = usize::from(sym - 257);
        let lextra = u32::from(LEN_EXTRA[lidx]);
        let len = usize::from(LEN_BASE[lidx]) + (buf & ((1u64 << lextra) - 1)) as usize;
        buf >>= lextra; blen -= lextra;

        let dentry = dist_root[(buf & dist_mask) as usize];
        let (dbits, dsym) = (dentry & 0xff, (dentry >> 8) as usize);
        if dentry & FLAG_SUBTABLE != 0 || dbits == 0 || dsym >= MAX_DIST_SYMS {
            buf = tok_buf; blen = tok_blen;
            break;
        }
        buf >>= dbits; blen -= dbits;
        let dextra = u32::from(DIST_EXTRA[dsym]);
        let dist = usize::from(DIST_BASE[dsym]) + (buf & ((1u64 << dextra) - 1)) as usize;
        buf >>= dextra; blen -= dextra;

        if dist == 0 || dist > prev_hist.saturating_add(out_pos).min(window.len()) {
            buf = tok_buf; blen = tok_blen;
            break;
        }
        if dist <= out_pos {
            copy_match_within(out, out_pos, dist, len);
        } else {
            let back = dist - out_pos;
            let from_win = back.min(len);
            copy_from_window(window, win_pos, back, &mut out[out_pos..out_pos + from_win]);
            if from_win < len {
                copy_match_within(out, out_pos + from_win, dist, len - from_win);
            }
        }
        out_pos += len;
    }

    *bit_buf = buf & ((1u64 << blen) - 1);
    *bit_len = blen;
    (pos, out_pos, eob)
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn refill_bits(bit_buf: &mut u64, bit_len: &mut u32, input: &[u8], in_pos: &mut usize) {
    if *bit_len >= 56 { return; }
    if let Some(chunk) = input[*in_pos..].first_chunk::<8>() {
        *bit_buf |= u64::from_le_bytes(*chunk) << *bit_len;
        let consumed = (63 - *bit_len) >> 3;
        *in_pos += consumed as usize;
        *bit_len += consumed * 8;
        *bit_buf &= (1u64 << *bit_len) - 1;
    } else {
        while *bit_len <= 56 && *in_pos < input.len() {
            *bit_buf |= u64::from(input[*in_pos]) << *bit_len;
            *in_pos += 1;
            *bit_len += 8;
        }
    }
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn try_decode_bits(
    bit_buf: &mut u64,
    bit_len: &mut u32,
    table: HuffmanView<'_>,
    input: &[u8],
    in_pos: &mut usize,
) -> Result<Option<u16>, DeflateError> {
    let tb = u32::from(table.table_bits);
    if tb == 0 { return Err(DeflateError::InvalidHuffmanTree); }
    if *bit_len < MAX_BITS as u32 {
        refill_bits(bit_buf, bit_len, input, in_pos);
        if *bit_len == 0 { return Ok(None); }
    }
    let entry = table.entries[(*bit_buf & ((1u64 << tb) - 1)) as usize];
    let (leaf, base, need) = if entry & FLAG_SUBTABLE == 0 {
        (entry, 0, tb)
    } else {
        if *bit_len < tb { return Ok(None); }
        let (sub_bits, sub_off) = (entry & 0xff, ((entry & !FLAG_SUBTABLE) >> 8) as usize);
        let idx = ((*bit_buf >> tb) & ((1u64 << sub_bits) - 1)) as usize;
        (table.entries[sub_off + idx], tb, tb + sub_bits)
    };
    let bits = leaf & 0xff;
    if bits == 0 {
        return if *bit_len < need { Ok(None) } else { Err(DeflateError::InvalidHuffmanTree) };
    }
    let total = base + bits;
    if total > *bit_len { return Ok(None); }
    *bit_buf >>= total;
    *bit_len -= total;
    Ok(Some((leaf >> 8) as u16))
}

#[cfg(test)]
#[path = "inflate_stream_tests.rs"]
mod inflate_stream_tests;
