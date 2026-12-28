//! RFC 1951 raw DEFLATE decompressor with two-level canonical Huffman tables and strict output caps.

use alloc::vec::Vec;

use crate::error::DeflateError;
use crate::huffman::{
    FIXED_DIST_VIEW, FIXED_LITLEN_VIEW, FLAG_SUBTABLE, HuffmanView, TableKind,
};
use crate::stream::InflateScratch;
use crate::tables::{
    CODE_LEN_ORDER, DIST_BASE, DIST_EXTRA, END_OF_BLOCK, LEN_BASE, LEN_EXTRA, MAX_BITS,
    MAX_CL_BITS, MAX_CL_SYMS, MAX_DIST_HEADER_SYMS, MAX_DIST_SYMS, MAX_LITLEN_SYMS,
};

pub(crate) const LITLEN_ROOT_BITS: usize = 10;
pub(crate) const DIST_ROOT_BITS: usize = 8;
pub(crate) const CL_ROOT_BITS: usize = 7;

pub(crate) const DEFAULT_MAX_CONSECUTIVE_EMPTY_BLOCKS: usize = 64;
const DEFAULT_MAX_WINDOW_BYTES: usize = 32_768;

/// Safety bounds applied while inflating an RFC 1951 raw DEFLATE stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InflateLimits {
    /// Maximum total `out.len()` allowed (inclusive).
    pub max_output_bytes: usize,
    /// Optional cap on total DEFLATE blocks in one stream (`None` allows arbitrary block counts).
    pub max_blocks: Option<usize>,
    /// Optional cap on consecutive zero-output DEFLATE blocks (default `Some(64)`).
    /// Resets to `0` whenever a block emits at least one output byte.
    pub max_consecutive_empty_blocks: Option<usize>,
    /// Optional cap on cumulative zero-output DEFLATE blocks across the whole stream
    /// (default `None` so sync-flushed streams with periodic empty blocks decode normally).
    pub max_total_empty_blocks: Option<usize>,
    /// Maximum LZ77 back-reference window in bytes (default `32_768`).
    pub max_window_bytes: usize,
}

impl InflateLimits {
    /// Creates default limits capped at `max_output_bytes` with no total-block cap,
    /// `Some(64)` consecutive empty blocks, no cumulative empty-block cap, and a
    /// `32_768`-byte sliding window.
    #[inline]
    pub const fn new(max_output_bytes: usize) -> Self {
        Self {
            max_output_bytes,
            max_blocks: None,
            max_consecutive_empty_blocks: Some(DEFAULT_MAX_CONSECUTIVE_EMPTY_BLOCKS),
            max_total_empty_blocks: None,
            max_window_bytes: DEFAULT_MAX_WINDOW_BYTES,
        }
    }
}

impl Default for InflateLimits {
    #[inline]
    fn default() -> Self {
        Self::new(usize::MAX)
    }
}

/// Inflates a raw RFC 1951 DEFLATE stream starting at `src[start_pos..]`, appending decoded bytes
/// to `out` while capping total `out.len()` and buffer reservations at `max_output_bytes`.
///
/// Returns the byte offset in `src` immediately following the byte-aligned end of the stream.
/// Back-references are strictly confined to bytes emitted by this call (cannot read pre-existing
/// prefix bytes already in `out`).
pub fn inflate_raw_stream(
    src: &[u8],
    start_pos: usize,
    out: &mut Vec<u8>,
    max_output_bytes: usize,
) -> Result<usize, DeflateError> {
    let mut scratch = InflateScratch::new();
    inflate_raw_stream_with_scratch(src, start_pos, out, max_output_bytes, &mut scratch)
}

/// Same as [`inflate_raw_stream`], reusing `scratch` Huffman tables without heap churn after warmup.
pub fn inflate_raw_stream_with_scratch(
    src: &[u8],
    start_pos: usize,
    out: &mut Vec<u8>,
    max_output_bytes: usize,
    scratch: &mut InflateScratch,
) -> Result<usize, DeflateError> {
    inflate_raw_stream_with_limits(src, start_pos, out, InflateLimits::new(max_output_bytes), scratch)
}

/// Periodic callback invoked roughly every `step` emitted bytes with `&mut out[out_base..]`.
///
/// Callers may read the entire slice (e.g. for incremental Adler-32) and may mutate only bytes
/// strictly older than `limits.max_window_bytes` behind the slice end.
pub(crate) struct InflateProgressHook<'a> {
    step: usize,
    next_flush: usize,
    cb: &'a mut dyn FnMut(&mut [u8]),
}

impl<'a> InflateProgressHook<'a> {
    #[inline]
    pub(crate) fn new(out_base: usize, step: usize, cb: &'a mut dyn FnMut(&mut [u8])) -> Self {
        let step = step.max(1);
        Self { step, next_flush: out_base.saturating_add(step), cb }
    }

    #[inline]
    fn maybe_flush(&mut self, out: &mut [u8], out_base: usize) {
        if out.len() >= self.next_flush {
            (self.cb)(&mut out[out_base..]);
            self.next_flush = out.len().saturating_add(self.step);
        }
    }
}

/// Same as [`inflate_raw_stream_with_scratch`], enforcing custom [`InflateLimits`] (including
/// optional total/consecutive-empty block caps and LZ77 window size).
pub fn inflate_raw_stream_with_limits(
    src: &[u8],
    start_pos: usize,
    out: &mut Vec<u8>,
    limits: InflateLimits,
    scratch: &mut InflateScratch,
) -> Result<usize, DeflateError> {
    inflate_raw_stream_with_progress(src, start_pos, out, limits, scratch, None)
}

pub(crate) fn inflate_raw_stream_with_progress(
    src: &[u8],
    start_pos: usize,
    out: &mut Vec<u8>,
    limits: InflateLimits,
    scratch: &mut InflateScratch,
    mut progress: Option<&mut InflateProgressHook<'_>>,
) -> Result<usize, DeflateError> {
    if start_pos > src.len() {
        return Err(DeflateError::UnexpectedEof);
    }
    if out.len() > limits.max_output_bytes {
        return Err(DeflateError::OutputLimitExceeded {
            needed: Some(out.len()),
        });
    }
    let out_base = out.len();
    let mut bits = BitReader::new(src, start_pos);
    let mut blocks = 0usize;
    let mut empty_blocks = 0usize;
    let mut total_empty_blocks = 0usize;

    loop {
        let header = bits.read_bits(3)?;
        let bfinal = header & 1;
        let btype = header >> 1;
        let before_len = out.len();

        match btype {
            0 => {
                inflate_stored(&mut bits, out, limits.max_output_bytes)?;
                if let Some(hook) = progress.as_deref_mut() {
                    hook.maybe_flush(out, out_base);
                }
            }
            1 => inflate_huffman_inner(
                &mut bits, FIXED_LITLEN_VIEW, FIXED_DIST_VIEW, out, out_base, limits,
                progress.as_deref_mut(),
            )?,
            2 => {
                read_dynamic_tables(&mut bits, scratch)?;
                let lit = scratch.litlen.as_view();
                let dist = scratch.dist.as_view();
                inflate_huffman_inner(
                    &mut bits, lit, dist, out, out_base, limits, progress.as_deref_mut(),
                )?;
            }
            _ => return Err(DeflateError::InvalidBlockType),
        }

        blocks = blocks.saturating_add(1);
        if let Some(limit) = limits.max_blocks
            && blocks > limit
        {
            return Err(DeflateError::TooManyBlocks);
        }
        if out.len() == before_len {
            empty_blocks = empty_blocks.saturating_add(1);
            if let Some(limit) = limits.max_consecutive_empty_blocks
                && empty_blocks > limit
            {
                return Err(DeflateError::TooManyBlocks);
            }
            total_empty_blocks = total_empty_blocks.saturating_add(1);
            if let Some(limit) = limits.max_total_empty_blocks
                && total_empty_blocks > limit
            {
                return Err(DeflateError::TooManyBlocks);
            }
        } else {
            empty_blocks = 0;
        }
        if bfinal != 0 {
            break;
        }
    }

    bits.align_byte();
    Ok(bits.pos)
}

/// Decompresses a raw RFC 1951 DEFLATE stream from `src` with no explicit output cap.
///
/// Initial reservation is bounded to avoid large speculative allocations on untrusted inputs;
/// prefer [`decompress_raw_limit`] whenever decoding untrusted data.
pub fn decompress_raw(src: &[u8]) -> Result<Vec<u8>, DeflateError> {
    decompress_raw_limit(src, usize::MAX)
}

/// Decompresses a raw RFC 1951 DEFLATE stream from `src`, failing cleanly if output would exceed
/// `max_output_bytes`.
pub fn decompress_raw_limit(src: &[u8], max_output_bytes: usize) -> Result<Vec<u8>, DeflateError> {
    let mut scratch = InflateScratch::new();
    let mut out = initial_buffer(src.len(), max_output_bytes);
    inflate_raw_stream_with_scratch(src, 0, &mut out, max_output_bytes, &mut scratch)?;
    Ok(out)
}

/// Appends decompressed bytes from `src` into `out` (capping total `out.len()` at
/// `max_output_bytes`) and returns the number of input bytes consumed.
pub fn decompress_raw_into(
    src: &[u8],
    out: &mut Vec<u8>,
    max_output_bytes: usize,
) -> Result<usize, DeflateError> {
    inflate_raw_stream(src, 0, out, max_output_bytes)
}

/// Appends decompressed bytes from `src` into `out` using reusable `scratch` tables (capping total
/// `out.len()` at `max_output_bytes`) and returns the number of input bytes consumed.
pub fn decompress_raw_with_scratch(
    src: &[u8],
    out: &mut Vec<u8>,
    max_output_bytes: usize,
    scratch: &mut InflateScratch,
) -> Result<usize, DeflateError> {
    inflate_raw_stream_with_scratch(src, 0, out, max_output_bytes, scratch)
}

#[inline]
pub(crate) fn initial_buffer(src_len: usize, max_output_bytes: usize) -> Vec<u8> {
    let cap = src_len
        .saturating_mul(2)
        .min(max_output_bytes)
        .min(64 * 1024)
        .min(isize::MAX as usize);
    let mut out = Vec::new();
    out.try_reserve_exact(cap).ok();
    out
}

struct BitReader<'a> {
    data: &'a [u8],
    pos: usize,
    /// Valid bits occupy `0..len`; all bits at indices `>= len` are strictly zero.
    buf: u64,
    len: u32,
}

impl<'a> BitReader<'a> {
    #[inline]
    fn new(data: &'a [u8], start_pos: usize) -> Self {
        Self {
            data,
            pos: start_pos,
            buf: 0,
            len: 0,
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn refill(&mut self) {
        if self.len >= 56 {
            return;
        }
        let avail = self.data.len() - self.pos;
        if avail >= 8 {
            let s = &self.data[self.pos..self.pos + 8];
            let word = u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]);
            self.buf |= word << self.len;
            let consumed = (63 - self.len) >> 3;
            self.pos += consumed as usize;
            self.len += consumed * 8;
            self.buf &= (1u64 << self.len) - 1;
        } else {
            while self.len <= 56 && self.pos < self.data.len() {
                self.buf |= u64::from(self.data[self.pos]) << self.len;
                self.pos += 1;
                self.len += 8;
            }
        }
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn read_bits(&mut self, n: u32) -> Result<u32, DeflateError> {
        if n == 0 {
            return Ok(0);
        }
        if self.len < n {
            self.refill();
            if self.len < n {
                return Err(DeflateError::UnexpectedEof);
            }
        }
        let val = (self.buf & ((1u64 << n) - 1)) as u32;
        self.buf >>= n;
        self.len -= n;
        Ok(val)
    }

    #[cfg_attr(not(target_arch = "wasm32"), inline(always))]
    fn decode(&mut self, table: HuffmanView<'_>) -> Result<u16, DeflateError> {
        let tb = u32::from(table.table_bits);
        if tb == 0 {
            return Err(DeflateError::InvalidHuffmanTree);
        }
        if self.len < MAX_BITS as u32 {
            self.refill();
            if self.len == 0 {
                return Err(DeflateError::UnexpectedEof);
            }
        }
        let root_idx = (self.buf & ((1u64 << tb) - 1)) as usize;
        let entry = table.entries[root_idx];
        if entry & FLAG_SUBTABLE == 0 {
            let bits = entry & 0xff;
            if bits == 0 {
                return Err(DeflateError::InvalidHuffmanTree);
            }
            if bits > self.len {
                return Err(DeflateError::UnexpectedEof);
            }
            self.buf >>= bits;
            self.len -= bits;
            Ok((entry >> 8) as u16)
        } else {
            self.decode_subtable(table, tb, entry)
        }
    }

    #[cold]
    #[inline(never)]
    fn decode_subtable(
        &mut self,
        table: HuffmanView<'_>,
        tb: u32,
        entry: u32,
    ) -> Result<u16, DeflateError> {
        if self.len < tb {
            return Err(DeflateError::UnexpectedEof);
        }
        let sub_bits = entry & 0xff;
        let sub_offset = ((entry & !FLAG_SUBTABLE) >> 8) as usize;
        let sub_idx = ((self.buf >> tb) & ((1u64 << sub_bits) - 1)) as usize;
        let sub_entry = table.entries[sub_offset + sub_idx];
        let sub_len = sub_entry & 0xff;
        if sub_len == 0 {
            return Err(DeflateError::InvalidHuffmanTree);
        }
        let total = tb + sub_len;
        if total > self.len {
            return Err(DeflateError::UnexpectedEof);
        }
        self.buf >>= total;
        self.len -= total;
        Ok((sub_entry >> 8) as u16)
    }

    #[inline]
    fn align_byte(&mut self) {
        let discard = self.len & 7;
        self.buf >>= discard;
        self.len -= discard;
        self.pos -= (self.len >> 3) as usize;
        self.buf = 0;
        self.len = 0;
    }

    #[inline]
    fn read_bytes(&mut self, n: usize) -> Result<&'a [u8], DeflateError> {
        let end = self.pos.checked_add(n).ok_or(DeflateError::UnexpectedEof)?;
        let slice = self.data.get(self.pos..end).ok_or(DeflateError::UnexpectedEof)?;
        self.pos = end;
        Ok(slice)
    }
}

fn read_dynamic_tables(
    bits: &mut BitReader<'_>,
    scratch: &mut InflateScratch,
) -> Result<(), DeflateError> {
    let header = bits.read_bits(14)?;
    let hlit = (header & 0x1f) as usize + 257;
    let hdist = ((header >> 5) & 0x1f) as usize + 1;
    let hclen = ((header >> 10) & 0x0f) as usize + 4;
    if hlit > MAX_LITLEN_SYMS || hdist > MAX_DIST_HEADER_SYMS {
        return Err(DeflateError::InvalidDynamicHeader);
    }

    let mut cl_lens = [0u8; MAX_CL_SYMS];
    for &slot in &CODE_LEN_ORDER[..hclen] {
        cl_lens[slot] = bits.read_bits(3)? as u8;
    }
    scratch
        .cl
        .build(&cl_lens, MAX_CL_BITS, CL_ROOT_BITS, TableKind::CodeLength)?;
    let cl_view = scratch.cl.as_view();

    let total = hlit + hdist;
    let lens = &mut scratch.code_lens[..total];
    let mut idx = 0usize;
    while idx < total {
        let sym = bits.decode(cl_view)?;
        match sym {
            0..=15 => {
                lens[idx] = sym as u8;
                idx += 1;
            }
            16 => {
                if idx == 0 {
                    return Err(DeflateError::InvalidDynamicHeader);
                }
                let prev = lens[idx - 1];
                let repeat = bits.read_bits(2)? as usize + 3;
                if idx + repeat > total {
                    return Err(DeflateError::InvalidDynamicHeader);
                }
                lens[idx..idx + repeat].fill(prev);
                idx += repeat;
            }
            17 => {
                let repeat = bits.read_bits(3)? as usize + 3;
                if idx + repeat > total {
                    return Err(DeflateError::InvalidDynamicHeader);
                }
                lens[idx..idx + repeat].fill(0);
                idx += repeat;
            }
            18 => {
                let repeat = bits.read_bits(7)? as usize + 11;
                if idx + repeat > total {
                    return Err(DeflateError::InvalidDynamicHeader);
                }
                lens[idx..idx + repeat].fill(0);
                idx += repeat;
            }
            _ => return Err(DeflateError::InvalidDynamicHeader),
        }
    }

    if lens[usize::from(END_OF_BLOCK)] == 0 {
        return Err(DeflateError::InvalidHuffmanTree);
    }

    scratch.litlen.build(
        &scratch.code_lens[..hlit],
        MAX_BITS,
        LITLEN_ROOT_BITS,
        TableKind::LitLen,
    )?;
    scratch.dist.build(
        &scratch.code_lens[hlit..total],
        MAX_BITS,
        DIST_ROOT_BITS,
        TableKind::Dist,
    )?;
    Ok(())
}

#[cold]
#[inline(never)]
fn grow_capped(out: &mut Vec<u8>, add: usize, max_output_bytes: usize) -> Result<usize, DeflateError> {
    let need = out
        .len()
        .checked_add(add)
        .ok_or(DeflateError::OutputLimitExceeded { needed: None })?;
    if need > max_output_bytes {
        return Err(DeflateError::OutputLimitExceeded { needed: Some(need) });
    }
    let max_alloc = max_output_bytes.min(isize::MAX as usize);
    if need > max_alloc {
        return Err(DeflateError::OutOfMemory);
    }
    if need > out.capacity() {
        let target = out
            .capacity()
            .saturating_mul(2)
            .max(need)
            .max(4096)
            .min(max_alloc);
        if out.try_reserve_exact(target - out.len()).is_err() {
            out.try_reserve_exact(add)
                .map_err(|_| DeflateError::OutOfMemory)?;
        }
    }
    Ok(out.capacity().min(max_output_bytes))
}

#[inline(always)]
fn ensure_space(
    out: &mut Vec<u8>,
    add: usize,
    max_output_bytes: usize,
    fast_limit: &mut usize,
) -> Result<(), DeflateError> {
    if *fast_limit - out.len() < add {
        *fast_limit = grow_capped(out, add, max_output_bytes)?;
    }
    Ok(())
}

fn inflate_stored(
    bits: &mut BitReader<'_>,
    out: &mut Vec<u8>,
    max_output_bytes: usize,
) -> Result<(), DeflateError> {
    bits.align_byte();
    let head = bits.read_bytes(4)?;
    let len = u16::from_le_bytes([head[0], head[1]]);
    let nlen = u16::from_le_bytes([head[2], head[3]]);
    if len != !nlen {
        return Err(DeflateError::InvalidStoredLength);
    }
    let payload = bits.read_bytes(usize::from(len))?;
    let mut fast_limit = out.capacity().min(max_output_bytes);
    ensure_space(out, payload.len(), max_output_bytes, &mut fast_limit)?;
    out.extend_from_slice(payload);
    Ok(())
}

/// Minimum output headroom (`2` literals plus `258`-byte max match) required for one fast iteration.
const FAST_OUT_MARGIN: usize = 260;
/// Exclusive upper bound on direct-root literal entries (`(symbol << 8) | bit_length`).
const LITERAL_LIMIT: u32 = (END_OF_BLOCK as u32) << 8;

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn copy_match(out: &mut Vec<u8>, dist: usize, len: usize) {
    let start = out.len() - dist;
    if dist >= len {
        out.extend_from_within(start..start + len);
    } else if dist == 1 {
        let byte = out[start];
        out.resize(out.len() + len, byte);
    } else {
        // Overlapping match (`1 < dist < len`): exponential doubling turns it into `O(log len)` copies.
        let mut avail = dist;
        let mut remaining = len;
        while remaining > avail {
            out.extend_from_within(start..start + avail);
            remaining -= avail;
            avail <<= 1;
        }
        out.extend_from_within(start..start + remaining);
    }
}

/// Runs the guarded Huffman decode fast path while at least 8 unread input bytes and
/// `FAST_OUT_MARGIN` bytes of output headroom remain (at most 1 literal plus 1 `258`-byte match,
/// or 2 literals, per iteration).
///
/// Returns `Ok(true)` when `END_OF_BLOCK` is consumed, or `Ok(false)` to hand off the next token
/// to the general loop with `bits` restored to its exact zero-masked invariant.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn inflate_huffman_fast(
    bits: &mut BitReader<'_>,
    lit: HuffmanView<'_>,
    dist_table: HuffmanView<'_>,
    out: &mut Vec<u8>,
    out_base: usize,
    max_window_bytes: usize,
    fast_in_end: usize,
    fast_out_end: usize,
) -> Result<bool, DeflateError> {
    let lit_tb = usize::from(lit.table_bits);
    let dist_tb = usize::from(dist_table.table_bits);
    if lit_tb == 0 || lit_tb > LITLEN_ROOT_BITS || dist_tb > DIST_ROOT_BITS || bits.len >= 64 {
        return Ok(false);
    }
    let Some(lit_root) = lit.entries.get(..(1usize << lit_tb)) else {
        return Ok(false);
    };
    let dist_root = if dist_tb == 0 {
        &[]
    } else {
        let Some(slice) = dist_table.entries.get(..(1usize << dist_tb)) else {
            return Ok(false);
        };
        slice
    };
    let lit_mask = (lit_root.len() as u64) - 1;
    let dist_mask = (dist_root.len() as u64).saturating_sub(1);
    let data = bits.data;
    let mut pos = bits.pos;
    // Inside the loop `buf` may retain already-loaded bits above `blen` from the overlapping
    // 8-byte refill; because those bits come from the upcoming bytes of `data`, OR-ing the next
    // load is idempotent, and we mask `buf` back to `0..blen` before returning.
    let mut buf = bits.buf;
    let mut blen = bits.len;
    let mut eob = false;

    while pos <= fast_in_end && out.len() <= fast_out_end {
        // Branchless refill: for `blen in 0..=63`, loads 8 bytes, advances `pos` by `0..=7` whole
        // bytes, and raises `blen` into `56..=63`.
        let s = &data[pos..pos + 8];
        let word = u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]);
        buf |= word << blen;
        pos += ((63 - blen) >> 3) as usize;
        blen |= 56;

        // `FLAG_SUBTABLE` (`1 << 31`) exceeds `LITERAL_LIMIT`, so `entry < LITERAL_LIMIT` with
        // `n != 0` matches exclusively valid direct-root literal leaves. Worst-case consumption
        // without another refill: `10 + 10 = 20` bits (2 literals) or `10 + 10 + 5 + 8 + 13 = 46`
        // bits (1 literal + 1 root-table match), both `<= 56`.
        let mut entry = lit_root[(buf & lit_mask) as usize];
        let mut n = entry & 0xff;
        if entry < LITERAL_LIMIT && n != 0 {
            let b0 = (entry >> 8) as u8;
            buf >>= n;
            blen -= n;

            entry = lit_root[(buf & lit_mask) as usize];
            n = entry & 0xff;
            if entry < LITERAL_LIMIT && n != 0 {
                let b1 = (entry >> 8) as u8;
                buf >>= n;
                blen -= n;
                out.extend_from_slice(&[b0, b1]);
                continue;
            }
            out.push(b0);
        }

        if entry & FLAG_SUBTABLE != 0 || n == 0 {
            break;
        }
        let sym = (entry >> 8) as u16;
        if sym == END_OF_BLOCK {
            buf >>= n;
            blen -= n;
            eob = true;
            break;
        }
        if sym > 285 {
            return Err(DeflateError::InvalidSymbol);
        }

        let tok_buf = buf;
        let tok_blen = blen;
        buf >>= n;
        blen -= n;

        let lidx = usize::from(sym - 257);
        let lextra = u32::from(LEN_EXTRA[lidx]);
        let len = usize::from(LEN_BASE[lidx]) + (buf & ((1u64 << lextra) - 1)) as usize;
        buf >>= lextra;
        blen -= lextra;

        if dist_root.is_empty() {
            buf = tok_buf;
            blen = tok_blen;
            break;
        }
        let dentry = dist_root[(buf & dist_mask) as usize];
        let dbits = dentry & 0xff;
        if dentry & FLAG_SUBTABLE != 0 || dbits == 0 {
            buf = tok_buf;
            blen = tok_blen;
            break;
        }
        let dsym = (dentry >> 8) as usize;
        if dsym >= MAX_DIST_SYMS {
            return Err(DeflateError::InvalidSymbol);
        }
        buf >>= dbits;
        blen -= dbits;

        let dextra = u32::from(DIST_EXTRA[dsym]);
        let dist = usize::from(DIST_BASE[dsym]) + (buf & ((1u64 << dextra) - 1)) as usize;
        buf >>= dextra;
        blen -= dextra;

        let max_dist = (out.len() - out_base).min(max_window_bytes);
        if dist == 0 || dist > max_dist {
            return Err(DeflateError::InvalidDistance);
        }
        copy_match(out, dist, len);
    }

    bits.pos = pos;
    bits.buf = buf & ((1u64 << blen) - 1);
    bits.len = blen;
    Ok(eob)
}

#[cfg(test)]
fn inflate_huffman(
    bits: &mut BitReader<'_>,
    lit: HuffmanView<'_>,
    dist_table: HuffmanView<'_>,
    out: &mut Vec<u8>,
    out_base: usize,
    limits: InflateLimits,
) -> Result<(), DeflateError> {
    inflate_huffman_inner(bits, lit, dist_table, out, out_base, limits, None)
}

fn inflate_huffman_inner(
    bits: &mut BitReader<'_>,
    lit: HuffmanView<'_>,
    dist_table: HuffmanView<'_>,
    out: &mut Vec<u8>,
    out_base: usize,
    limits: InflateLimits,
    mut progress: Option<&mut InflateProgressHook<'_>>,
) -> Result<(), DeflateError> {
    let max_output_bytes = limits.max_output_bytes;
    let mut fast_limit = out.capacity().min(max_output_bytes);
    let fast_in_end = bits.data.len().checked_sub(8);
    loop {
        let step_limit = if let Some(hook) = progress.as_deref_mut() {
            hook.maybe_flush(out, out_base);
            fast_limit.min(hook.next_flush.saturating_add(FAST_OUT_MARGIN))
        } else {
            fast_limit
        };
        if let (Some(in_end), Some(out_end)) =
            (fast_in_end, step_limit.checked_sub(FAST_OUT_MARGIN))
            && bits.pos <= in_end
            && out.len() <= out_end
        {
            if inflate_huffman_fast(
                bits,
                lit,
                dist_table,
                out,
                out_base,
                limits.max_window_bytes,
                in_end,
                out_end,
            )? {
                return Ok(());
            }
            if progress.as_ref().is_some_and(|hook| out.len() >= hook.next_flush) {
                continue;
            }
        }
        if bits.len < 48 {
            bits.refill();
        }
        let sym = bits.decode(lit)?;
        if sym < END_OF_BLOCK {
            if out.len() == fast_limit {
                fast_limit = grow_capped(out, 1, max_output_bytes)?;
            }
            out.push(sym as u8);
            continue;
        }
        if sym == END_OF_BLOCK {
            return Ok(());
        }
        if sym > 285 {
            return Err(DeflateError::InvalidSymbol);
        }

        let lidx = usize::from(sym - 257);
        let len = usize::from(LEN_BASE[lidx]) + bits.read_bits(u32::from(LEN_EXTRA[lidx]))? as usize;

        let dsym = bits.decode(dist_table)?;
        if usize::from(dsym) >= MAX_DIST_SYMS {
            return Err(DeflateError::InvalidSymbol);
        }
        let didx = usize::from(dsym);
        let dist =
            usize::from(DIST_BASE[didx]) + bits.read_bits(u32::from(DIST_EXTRA[didx]))? as usize;

        let max_dist = (out.len() - out_base).min(limits.max_window_bytes);
        if dist == 0 || dist > max_dist {
            return Err(DeflateError::InvalidDistance);
        }

        ensure_space(out, len, max_output_bytes, &mut fast_limit)?;
        copy_match(out, dist, len);
    }
}

#[cfg(test)]
#[path = "inflate_fast_tests.rs"]
mod inflate_fast_tests;