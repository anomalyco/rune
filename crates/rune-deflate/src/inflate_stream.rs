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
    fn default() -> Self {
        Self::new()
    }
}

impl ZlibInflater {
    /// Creates a new zlib inflater with no explicit output byte cap.
    pub fn new() -> Self {
        Self::new_with_limit(u64::MAX)
    }

    /// Creates a new zlib inflater that rejects any stream emitting more than `max_output_bytes`.
    pub fn new_with_limit(max_output_bytes: u64) -> Self {
        Self {
            state: State::ZlibHeader,
            bit_buf: 0,
            bit_len: 0,
            tmp: [0; 4],
            tmp_len: 0,
            raw_mode: false,
            bfinal: false,
            block_emitted: false,
            empty_blocks: 0,
            max_output_bytes,
            total_out: 0,
            member_start: 0,
            window: Vec::new(),
            window_size: 0,
            window_mask: 0,
            win_pos: 0,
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
        self.bit_buf = 0;
        self.bit_len = 0;
        self.tmp = [0; 4];
        self.tmp_len = 0;
        self.bfinal = false;
        self.block_emitted = false;
        self.empty_blocks = 0;
        self.member_start = self.total_out;
        self.win_pos = 0;
        self.raw_mode = true;
    }

    #[cfg(feature = "std")]
    #[inline]
    pub(crate) fn pop_buffered_byte(&mut self) -> Option<u8> {
        if self.bit_len < 8 {
            return None;
        }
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
    pub const fn is_done(&self) -> bool {
        matches!(self.state, State::Done)
    }

    /// Returns the total number of decompressed bytes emitted so far.
    #[inline]
    pub const fn total_out(&self) -> u64 {
        self.total_out
    }

    /// Returns the number of whole unread input bytes still buffered internally after alignment.
    #[inline]
    pub const fn buffered_input(&self) -> usize {
        (self.bit_len >> 3) as usize
    }

    /// Feeds `input` and writes up to `out.len()` decompressed bytes into `out`.
    ///
    /// Continues advancing through zero-output transitions (headers, end-of-block markers, and
    /// the trailing Adler-32 checksum) even when `out` is empty, returning as soon as either more
    /// input bytes are needed, `out` is full before emitting the next byte, or the stream reaches
    /// completion (`done == true`).
    pub fn decompress(
        &mut self,
        input: &[u8],
        out: &mut [u8],
    ) -> Result<InflateProgress, DeflateError> {
        if let State::Failed(err) = self.state {
            return Err(err);
        }
        let mut in_pos = 0usize;
        let mut out_pos = 0usize;
        let mut adler_pos = 0usize;
        let res = self.step_loop(input, out, &mut in_pos, &mut out_pos, &mut adler_pos);
        if let Err(err) = res {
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
                    if !self.fill_tmp(2, input, in_pos) {
                        return Ok(());
                    }
                    let cmf = self.tmp[0];
                    let flg = self.tmp[1];
                    let cm = cmf & 0x0f;
                    let cinfo = cmf >> 4;
                    if cm != 8 || cinfo > 7 || ((u16::from(cmf) << 8) | u16::from(flg)) % 31 != 0 {
                        return Err(DeflateError::InvalidHeader);
                    }
                    if flg & 0x20 != 0 {
                        return Err(DeflateError::UnsupportedPresetDict);
                    }
                    let window_size = 1usize << (usize::from(cinfo) + 8);
                    self.init_window(window_size)?;
                    self.tmp_len = 0;
                    self.state = State::BlockHeader;
                }
                State::BlockHeader => {
                    let Some(header) = self.try_read_bits(3, input, in_pos) else {
                        return Ok(());
                    };
                    let next = match header >> 1 {
                        0 => State::StoredHeader,
                        1 => State::HuffmanSym { fixed: true },
                        2 => State::DynamicCounts,
                        _ => return Err(DeflateError::InvalidBlockType),
                    };
                    if self.window_size == 0 {
                        self.init_window(WINDOW_SIZE)?;
                    }
                    self.bfinal = (header & 1) != 0;
                    self.block_emitted = false;
                    if matches!(next, State::StoredHeader) {
                        self.align_byte();
                        self.tmp_len = 0;
                    }
                    self.state = next;
                }
                State::StoredHeader => {
                    if !self.fill_tmp(4, input, in_pos) {
                        return Ok(());
                    }
                    let len = u16::from_le_bytes([self.tmp[0], self.tmp[1]]);
                    let nlen = u16::from_le_bytes([self.tmp[2], self.tmp[3]]);
                    if len != !nlen {
                        return Err(DeflateError::InvalidStoredLength);
                    }
                    self.tmp_len = 0;
                    if len == 0 {
                        self.finish_block()?;
                    } else {
                        self.check_emit(u64::from(len))?;
                        self.state = State::StoredBody { remaining: len };
                    }
                }
                State::StoredBody { mut remaining } => {
                    while remaining > 0 && self.bit_len >= 8 && *out_pos < out.len() {
                        let b = (self.bit_buf & 0xff) as u8;
                        self.bit_buf >>= 8;
                        self.bit_len -= 8;
                        out[*out_pos] = b;
                        *out_pos += 1;
                        self.window[self.win_pos] = b;
                        self.win_pos = (self.win_pos + 1) & self.window_mask;
                        self.total_out += 1;
                        self.block_emitted = true;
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
                    let Some(header) = self.try_read_bits(14, input, in_pos) else {
                        return Ok(());
                    };
                    let hlit = (header & 0x1f) as u16 + 257;
                    let hdist = ((header >> 5) & 0x1f) as u8 + 1;
                    let hclen = ((header >> 10) & 0x0f) as u8 + 4;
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
                        &self.cl_lens,
                        MAX_CL_BITS,
                        CL_ROOT_BITS,
                        TableKind::CodeLength,
                    )?;
                    self.state =
                        State::DynamicCodeLens { hlit, total: hlit + u16::from(hdist), idx: 0 };
                }
                State::DynamicCodeLens { hlit, total, mut idx } => {
                    while idx < total {
                        let cl_view = self.scratch.cl.as_view();
                        let sym = match try_decode_bits(
                            &mut self.bit_buf,
                            &mut self.bit_len,
                            cl_view,
                            input,
                            in_pos,
                        )? {
                            Some(s) => s,
                            None => {
                                self.state = State::DynamicCodeLens { hlit, total, idx };
                                return Ok(());
                            }
                        };
                        match sym {
                            0..=15 => {
                                self.scratch.code_lens[usize::from(idx)] = sym as u8;
                                idx += 1;
                            }
                            16 => {
                                if idx == 0 {
                                    return Err(DeflateError::InvalidDynamicHeader);
                                }
                                let val = self.scratch.code_lens[usize::from(idx - 1)];
                                self.state = State::DynamicRepeat {
                                    hlit,
                                    total,
                                    idx,
                                    val,
                                    extra_bits: 2,
                                    base: 3,
                                };
                                break;
                            }
                            17 => {
                                self.state = State::DynamicRepeat {
                                    hlit,
                                    total,
                                    idx,
                                    val: 0,
                                    extra_bits: 3,
                                    base: 3,
                                };
                                break;
                            }
                            18 => {
                                self.state = State::DynamicRepeat {
                                    hlit,
                                    total,
                                    idx,
                                    val: 0,
                                    extra_bits: 7,
                                    base: 11,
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
                        let hlit_u = usize::from(hlit);
                        let total_u = usize::from(total);
                        self.scratch.litlen.build(
                            &self.scratch.code_lens[..hlit_u],
                            MAX_BITS,
                            LITLEN_ROOT_BITS,
                            TableKind::LitLen,
                        )?;
                        self.scratch.dist.build(
                            &self.scratch.code_lens[hlit_u..total_u],
                            MAX_BITS,
                            DIST_ROOT_BITS,
                            TableKind::Dist,
                        )?;
                        self.state = State::HuffmanSym { fixed: false };
                    }
                }
                State::DynamicRepeat { hlit, total, idx, val, extra_bits, base } => {
                    let Some(extra) = self.try_read_bits(u32::from(extra_bits), input, in_pos)
                    else {
                        return Ok(());
                    };
                    let repeat = usize::from(base) + extra as usize;
                    let idx_u = usize::from(idx);
                    let total_u = usize::from(total);
                    if idx_u + repeat > total_u {
                        return Err(DeflateError::InvalidDynamicHeader);
                    }
                    self.scratch.code_lens[idx_u..idx_u + repeat].fill(val);
                    self.state = State::DynamicCodeLens { hlit, total, idx: (idx_u + repeat) as u16 };
                }
                State::HuffmanSym { fixed } => {
                    let lit = if fixed { FIXED_LITLEN_VIEW } else { self.scratch.litlen.as_view() };
                    let Some(sym) = try_decode_bits(
                        &mut self.bit_buf,
                        &mut self.bit_len,
                        lit,
                        input,
                        in_pos,
                    )?
                    else {
                        return Ok(());
                    };
                    if sym < END_OF_BLOCK {
                        let byte = sym as u8;
                        if *out_pos < out.len() {
                            self.check_emit(1)?;
                            out[*out_pos] = byte;
                            *out_pos += 1;
                            self.window[self.win_pos] = byte;
                            self.win_pos = (self.win_pos + 1) & self.window_mask;
                            self.total_out += 1;
                            self.block_emitted = true;
                        } else {
                            self.check_emit(1)?;
                            self.state = State::PendingLiteral { fixed, byte };
                            return Ok(());
                        }
                    } else if sym == END_OF_BLOCK {
                        self.finish_block()?;
                    } else if sym > 285 {
                        return Err(DeflateError::InvalidSymbol);
                    } else {
                        let lidx = usize::from(sym - 257);
                        let base = LEN_BASE[lidx];
                        let extra_bits = LEN_EXTRA[lidx];
                        if extra_bits == 0 {
                            self.state = State::HuffmanDistSym { fixed, len: base };
                        } else {
                            self.state = State::HuffmanLenExtra { fixed, base, extra_bits };
                        }
                    }
                }
                State::PendingLiteral { fixed, byte } => {
                    if *out_pos >= out.len() {
                        return Ok(());
                    }
                    out[*out_pos] = byte;
                    *out_pos += 1;
                    self.window[self.win_pos] = byte;
                    self.win_pos = (self.win_pos + 1) & self.window_mask;
                    self.total_out += 1;
                    self.block_emitted = true;
                    self.state = State::HuffmanSym { fixed };
                }
                State::HuffmanLenExtra { fixed, base, extra_bits } => {
                    let Some(extra) = self.try_read_bits(u32::from(extra_bits), input, in_pos)
                    else {
                        return Ok(());
                    };
                    self.state = State::HuffmanDistSym { fixed, len: base + extra as u16 };
                }
                State::HuffmanDistSym { fixed, len } => {
                    let dist_view =
                        if fixed { FIXED_DIST_VIEW } else { self.scratch.dist.as_view() };
                    let Some(dsym) = try_decode_bits(
                        &mut self.bit_buf,
                        &mut self.bit_len,
                        dist_view,
                        input,
                        in_pos,
                    )?
                    else {
                        return Ok(());
                    };
                    if usize::from(dsym) >= MAX_DIST_SYMS {
                        return Err(DeflateError::InvalidSymbol);
                    }
                    let didx = usize::from(dsym);
                    let base = DIST_BASE[didx];
                    let extra_bits = DIST_EXTRA[didx];
                    if extra_bits == 0 {
                        self.enter_copy(fixed, len, base)?;
                    } else {
                        self.state = State::HuffmanDistExtra { fixed, len, base, extra_bits };
                    }
                }
                State::HuffmanDistExtra { fixed, len, base, extra_bits } => {
                    let Some(extra) = self.try_read_bits(u32::from(extra_bits), input, in_pos)
                    else {
                        return Ok(());
                    };
                    self.enter_copy(fixed, len, base + extra as u16)?;
                }
                State::HuffmanCopy { fixed, dist, mut remaining } => {
                    let avail = out.len() - *out_pos;
                    if avail == 0 {
                        return Ok(());
                    }
                    let take = usize::from(remaining).min(avail);
                    let d = usize::from(dist);
                    if d >= take {
                        let src_pos = self.win_pos.wrapping_sub(d) & self.window_mask;
                        let first = take.min(self.window_size - src_pos);
                        out[*out_pos..*out_pos + first]
                            .copy_from_slice(&self.window[src_pos..src_pos + first]);
                        if first < take {
                            out[*out_pos + first..*out_pos + take]
                                .copy_from_slice(&self.window[..take - first]);
                        }
                        self.write_window_slice(&out[*out_pos..*out_pos + take]);
                    } else if d == 1 {
                        let byte = self.window[self.win_pos.wrapping_sub(1) & self.window_mask];
                        out[*out_pos..*out_pos + take].fill(byte);
                        self.write_window_slice(&out[*out_pos..*out_pos + take]);
                    } else {
                        let mut src_pos = self.win_pos.wrapping_sub(d) & self.window_mask;
                        for i in 0..take {
                            let b = self.window[src_pos];
                            src_pos = (src_pos + 1) & self.window_mask;
                            out[*out_pos + i] = b;
                            self.window[self.win_pos] = b;
                            self.win_pos = (self.win_pos + 1) & self.window_mask;
                        }
                    }
                    *out_pos += take;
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
                    if !self.fill_tmp(4, input, in_pos) {
                        return Ok(());
                    }
                    if *adler_pos < *out_pos {
                        self.adler.update(&out[*adler_pos..*out_pos]);
                        *adler_pos = *out_pos;
                    }
                    let expected = u32::from_be_bytes(self.tmp);
                    if self.adler.checksum() != expected {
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

    #[inline]
    fn enter_copy(&mut self, fixed: bool, len: u16, dist: u16) -> Result<(), DeflateError> {
        let max_dist = (self.total_out - self.member_start).min(self.window_size as u64);
        if dist == 0 || u64::from(dist) > max_dist {
            return Err(DeflateError::InvalidDistance);
        }
        self.check_emit(u64::from(len))?;
        self.state = State::HuffmanCopy { fixed, dist, remaining: len };
        Ok(())
    }

    #[inline]
    fn check_emit(&self, add: u64) -> Result<(), DeflateError> {
        let next = self
            .total_out
            .checked_add(add)
            .ok_or(DeflateError::OutputLimitExceeded { needed: None })?;
        if next > self.max_output_bytes {
            return Err(DeflateError::OutputLimitExceeded {
                needed: usize::try_from(next).ok(),
            });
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
            let byte = if self.bit_len >= 8 {
                let b = (self.bit_buf & 0xff) as u8;
                self.bit_buf >>= 8;
                self.bit_len -= 8;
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
        if n == 0 {
            return Some(0);
        }
        if self.bit_len < n {
            refill_bits(&mut self.bit_buf, &mut self.bit_len, input, in_pos);
            if self.bit_len < n {
                return None;
            }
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
        if rest > 0 {
            self.window[..rest].copy_from_slice(&data[first..]);
        }
        self.win_pos = (self.win_pos + data.len()) & self.window_mask;
    }
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn refill_bits(bit_buf: &mut u64, bit_len: &mut u32, input: &[u8], in_pos: &mut usize) {
    if *bit_len >= 56 {
        return;
    }
    let avail = input.len() - *in_pos;
    if avail >= 8 {
        let s = &input[*in_pos..*in_pos + 8];
        let word = u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]);
        *bit_buf |= word << *bit_len;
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
    if tb == 0 {
        return Err(DeflateError::InvalidHuffmanTree);
    }
    if *bit_len < MAX_BITS as u32 {
        refill_bits(bit_buf, bit_len, input, in_pos);
        if *bit_len == 0 {
            return Ok(None);
        }
    }
    let root_idx = (*bit_buf & ((1u64 << tb) - 1)) as usize;
    let entry = table.entries[root_idx];
    if entry & FLAG_SUBTABLE == 0 {
        let bits = entry & 0xff;
        if bits == 0 {
            return if *bit_len < tb { Ok(None) } else { Err(DeflateError::InvalidHuffmanTree) };
        }
        if bits > *bit_len {
            return Ok(None);
        }
        *bit_buf >>= bits;
        *bit_len -= bits;
        Ok(Some((entry >> 8) as u16))
    } else {
        if *bit_len < tb {
            return Ok(None);
        }
        let sub_bits = entry & 0xff;
        let sub_offset = ((entry & !FLAG_SUBTABLE) >> 8) as usize;
        let sub_idx = ((*bit_buf >> tb) & ((1u64 << sub_bits) - 1)) as usize;
        let sub_entry = table.entries[sub_offset + sub_idx];
        let sub_len = sub_entry & 0xff;
        if sub_len == 0 {
            return if *bit_len < tb + sub_bits {
                Ok(None)
            } else {
                Err(DeflateError::InvalidHuffmanTree)
            };
        }
        let total = tb + sub_len;
        if total > *bit_len {
            return Ok(None);
        }
        *bit_buf >>= total;
        *bit_len -= total;
        Ok(Some((sub_entry >> 8) as u16))
    }
}
