//! Guarded, multi-literal Huffman decode fast path writing into a pre-sized `&mut [u8]` slice.

use crate::error::DeflateError;
use crate::huffman::{FLAG_SUBTABLE, HuffmanView};
use crate::tables::{DIST_BASE, DIST_EXTRA, END_OF_BLOCK, LEN_BASE, LEN_EXTRA, MAX_DIST_SYMS};

use super::{BitReader, DIST_ROOT_BITS, LITLEN_ROOT_BITS};

/// Bit width of the per-block multi-literal lookup table (`1024` `u32` entries = `4 KiB`).
pub(super) const FAST_LIT_BITS: usize = 10;
pub(super) const FAST_LIT_SIZE: usize = 1 << FAST_LIT_BITS;
const FAST_LIT_MASK: u64 = (FAST_LIT_SIZE as u64) - 1;

/// Minimum unread input bytes required for one fast iteration (up to two 8-byte branchless refills;
/// the first advances `pos` by at most `7`, so the second stays within `pos_start + 15`).
pub(super) const FAST_IN_MARGIN: usize = 16;

/// Minimum output headroom required for one fast iteration: up to 3 packed literal-run lookups
/// (`3 * 3 = 9` bytes) followed by one `258`-byte match and up to `16` bytes of fixed-width copy
/// overshoot (`9 + 258 + 16 = 283 <= 288`).
pub(super) const FAST_OUT_MARGIN: usize = 288;

/// Initial and maximum pre-sized slice window per fast-loop call (ramps `4 -> 16 -> 64 KiB` so
/// tiny DEFLATE blocks avoid zeroing a full `64 KiB` tail).
const FAST_CHUNK_INIT: usize = 4 * 1024;
const FAST_CHUNK_MAX: usize = 64 * 1024;

/// Exclusive upper bound on direct-root literal entries (`(symbol << 8) | bit_length`).
const LITERAL_LIMIT: u32 = (END_OF_BLOCK as u32) << 8;

/// Populates a `FAST_LIT_BITS`-wide lookup table from `lit`'s root entries.
///
/// Entry encoding (`u32`):
/// - `cnt = (entry >> 4) & 3`:
///   - `1..=3` (packed literal run): `bits = entry & 0xf` (`1..=FAST_LIT_BITS`), and
///     `(entry >> 8).to_le_bytes()` holds `[lit0, lit1, lit2, 0]`.
///   - `0` and `entry != 0` (direct length symbol `257..=285`): `code_bits = entry & 0xf`,
///     `extra_bits = (entry >> 6) & 0xf`, `len_base = entry >> 10`.
///   - `0` and `entry == 0`: fallback to `lit.entries` (`FLAG_SUBTABLE`, `END_OF_BLOCK`, invalid
///     symbol `286..=287`, or an unused slot in a single-symbol incomplete table).
///
/// Because every packed symbol is strictly a literal (`< END_OF_BLOCK`) whose complete codeword
/// fits inside the `FAST_LIT_BITS` peeked bits, a run can never cross `END_OF_BLOCK` or depend on
/// bits above `FAST_LIT_BITS`.
pub(super) fn build_fast_lit(lit: HuffmanView<'_>, table: &mut [u32; FAST_LIT_SIZE]) -> bool {
    let lit_tb = usize::from(lit.table_bits);
    if lit_tb == 0 || lit_tb > LITLEN_ROOT_BITS {
        return false;
    }
    let Some(lit_root) = lit.entries.get(..(1usize << lit_tb)) else {
        return false;
    };
    let lit_mask = lit_root.len() - 1;
    for (idx, slot) in table.iter_mut().enumerate() {
        let e0 = lit_root[idx & lit_mask];
        let n0 = e0 & 0xff;
        if e0 < LITERAL_LIMIT && n0 != 0 {
            let mut bits = n0;
            let mut cnt = 1u32;
            let mut packed = e0 & 0xff00;
            if (bits as usize) < FAST_LIT_BITS {
                let e1 = lit_root[(idx >> bits) & lit_mask];
                let n1 = e1 & 0xff;
                if e1 < LITERAL_LIMIT && n1 != 0 && ((bits + n1) as usize) <= FAST_LIT_BITS {
                    packed |= (e1 & 0xff00) << 8;
                    bits += n1;
                    cnt = 2;
                    if (bits as usize) < FAST_LIT_BITS {
                        let e2 = lit_root[(idx >> bits) & lit_mask];
                        let n2 = e2 & 0xff;
                        if e2 < LITERAL_LIMIT && n2 != 0 && ((bits + n2) as usize) <= FAST_LIT_BITS
                        {
                            packed |= (e2 & 0xff00) << 16;
                            bits += n2;
                            cnt = 3;
                        }
                    }
                }
            }
            *slot = packed | (cnt << 4) | bits;
        } else if e0 & FLAG_SUBTABLE == 0 && n0 != 0 {
            let sym = (e0 >> 8) as u16;
            if (257..=285).contains(&sym) {
                let lidx = usize::from(sym - 257);
                let lextra = u32::from(LEN_EXTRA[lidx]);
                let lbase = u32::from(LEN_BASE[lidx]);
                *slot = (lbase << 10) | (lextra << 6) | n0;
            } else {
                *slot = 0;
            }
        } else {
            *slot = 0;
        }
    }
    true
}

/// Branchless 8-byte refill: for `blen in 0..=63`, loads 8 bytes, advances `pos` by `0..=7` whole
/// bytes, and raises `blen` into `56..=63`.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn refill_fast(data: &[u8], pos: &mut usize, buf: &mut u64, blen: &mut u32) {
    let p = *pos;
    let s = &data[p..p + 8];
    let word = u64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]);
    *buf |= word << *blen;
    *pos = p + ((63 - *blen) >> 3) as usize;
    *blen |= 56;
}

/// Resolves one root or second-level subtable entry when `buf` already holds at least `15` bits.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn resolve_entry(
    table: HuffmanView<'_>,
    tb: usize,
    raw: u32,
    buf: u64,
) -> Result<(u16, u32), DeflateError> {
    if raw & FLAG_SUBTABLE == 0 {
        let n = raw & 0xff;
        if n == 0 {
            return Err(DeflateError::InvalidHuffmanTree);
        }
        return Ok(((raw >> 8) as u16, n));
    }
    let sub_bits = raw & 0xff;
    let sub_off = ((raw & !FLAG_SUBTABLE) >> 8) as usize;
    let sub_idx = ((buf >> tb) & ((1u64 << sub_bits) - 1)) as usize;
    let sub = table.entries[sub_off + sub_idx];
    let sub_len = sub & 0xff;
    if sub_len == 0 {
        return Err(DeflateError::InvalidHuffmanTree);
    }
    Ok(((sub >> 8) as u16, tb as u32 + sub_len))
}

/// Copies an LZ77 match of `len` (`3..=258`) bytes from `dst[op - dist..]` to `dst[op..]`,
/// allowing up to `16` bytes of overshoot past `op + len` (guaranteed by [`FAST_OUT_MARGIN`]).
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
fn copy_match_fast(dst: &mut [u8], op: usize, dist: usize, len: usize) {
    let start = op - dist;
    if dist >= 16 {
        if len <= 16 {
            let mut tmp = [0u8; 16];
            tmp.copy_from_slice(&dst[start..start + 16]);
            dst[op..op + 16].copy_from_slice(&tmp);
        } else if len > 64 && dist >= len {
            dst.copy_within(start..start + len, op);
        } else {
            let mut off = 0usize;
            while off < len {
                let mut tmp = [0u8; 16];
                tmp.copy_from_slice(&dst[start + off..start + off + 16]);
                dst[op + off..op + off + 16].copy_from_slice(&tmp);
                off += 16;
            }
        }
    } else if dist == 1 {
        let byte = dst[start];
        if len <= 16 {
            dst[op..op + 16].copy_from_slice(&[byte; 16]);
        } else {
            dst[op..op + len].fill(byte);
        }
    } else if dist >= 8 {
        let mut off = 0usize;
        while off < len {
            let mut tmp = [0u8; 8];
            tmp.copy_from_slice(&dst[start + off..start + off + 8]);
            dst[op + off..op + off + 8].copy_from_slice(&tmp);
            off += 8;
        }
    } else if dist == 4 {
        let p = [dst[start], dst[start + 1], dst[start + 2], dst[start + 3]];
        let pat = [
            p[0], p[1], p[2], p[3], p[0], p[1], p[2], p[3],
            p[0], p[1], p[2], p[3], p[0], p[1], p[2], p[3],
        ];
        let mut off = 0usize;
        while off < len {
            dst[op + off..op + off + 16].copy_from_slice(&pat);
            off += 16;
        }
    } else {
        for i in 0..len {
            dst[op + i] = dst[start + i];
        }
    }
}

/// Runs the guarded Huffman decode fast path into `dst[*out_pos..]` while `pos <= fast_in_end`
/// (at least [`FAST_IN_MARGIN`] unread bytes) and `op <= fast_out_end` (at least
/// [`FAST_OUT_MARGIN`] bytes of output headroom).
///
/// Always updates `*out_pos` to the exact number of emitted bytes (including on `Err`) and restores
/// `bits`'s zero-masked `0..bits.len` invariant on `Ok`. Returns `Ok(true)` when `END_OF_BLOCK` is
/// consumed, or `Ok(false)` to hand off the next token to the caller.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub(super) fn inflate_huffman_fast_slice(
    bits: &mut BitReader<'_>,
    lit: HuffmanView<'_>,
    dist_table: HuffmanView<'_>,
    fast_lit: &[u32; FAST_LIT_SIZE],
    dst: &mut [u8],
    out_pos: &mut usize,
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
    // Inside the loop `buf` may retain already-loaded bits above `blen` from overlapping 8-byte
    // refills; because those bits come from the upcoming bytes of `data`, OR-ing the next load is
    // idempotent, and we mask `buf` back to `0..blen` before returning.
    let mut buf = bits.buf;
    let mut blen = bits.len;
    let mut op = *out_pos;
    let mut status: Result<bool, DeflateError> = Ok(false);

    while pos <= fast_in_end && op <= fast_out_end {
        refill_fast(data, &mut pos, &mut buf, &mut blen);

        // Up to 4 packed literal-run lookups consume at most `4 * FAST_LIT_BITS <= 44 <= 56` bits
        // and emit up to `12` literals (plus at most `3` overshoot bytes inside `FAST_OUT_MARGIN`).
        let mut entry = fast_lit[(buf & FAST_LIT_MASK) as usize];
        let mut cnt = (entry >> 4) & 3;
        if cnt != 0 {
            dst[op..op + 4].copy_from_slice(&(entry >> 8).to_le_bytes());
            op += cnt as usize;
            let n = entry & 0xf;
            buf >>= n;
            blen -= n;

            entry = fast_lit[(buf & FAST_LIT_MASK) as usize];
            cnt = (entry >> 4) & 3;
            if cnt != 0 {
                dst[op..op + 4].copy_from_slice(&(entry >> 8).to_le_bytes());
                op += cnt as usize;
                let n = entry & 0xf;
                buf >>= n;
                blen -= n;

                entry = fast_lit[(buf & FAST_LIT_MASK) as usize];
                cnt = (entry >> 4) & 3;
                if cnt != 0 {
                    dst[op..op + 4].copy_from_slice(&(entry >> 8).to_le_bytes());
                    op += cnt as usize;
                    let n = entry & 0xf;
                    buf >>= n;
                    blen -= n;

                    entry = fast_lit[(buf & FAST_LIT_MASK) as usize];
                    cnt = (entry >> 4) & 3;
                    if cnt != 0 {
                        dst[op..op + 4].copy_from_slice(&(entry >> 8).to_le_bytes());
                        op += cnt as usize;
                        let n = entry & 0xf;
                        buf >>= n;
                        blen -= n;
                        continue;
                    }
                }
            }
            // Ensure at least `15 + 5 + 15 + 13 = 48` bits for a worst-case subtable match.
            // `entry` remains valid because `blen >= 56 - 3 * FAST_LIT_BITS > FAST_LIT_BITS`.
            if blen < 48 {
                refill_fast(data, &mut pos, &mut buf, &mut blen);
            }
        }

        let len = if entry != 0 {
            let n = entry & 0xf;
            let lextra = (entry >> 6) & 0xf;
            let lbase = (entry >> 10) as usize;
            buf >>= n;
            blen -= n;
            let l = lbase + (buf & ((1u64 << lextra) - 1)) as usize;
            buf >>= lextra;
            blen -= lextra;
            l
        } else {
            let raw = lit_root[(buf & lit_mask) as usize];
            let (sym, n) = match resolve_entry(lit, lit_tb, raw, buf) {
                Ok(v) => v,
                Err(err) => {
                    status = Err(err);
                    break;
                }
            };
            buf >>= n;
            blen -= n;
            if sym < END_OF_BLOCK {
                dst[op] = sym as u8;
                op += 1;
                continue;
            }
            if sym == END_OF_BLOCK {
                status = Ok(true);
                break;
            }
            if sym > 285 {
                status = Err(DeflateError::InvalidSymbol);
                break;
            }
            let lidx = usize::from(sym - 257);
            let lextra = u32::from(LEN_EXTRA[lidx]);
            let l = usize::from(LEN_BASE[lidx]) + (buf & ((1u64 << lextra) - 1)) as usize;
            buf >>= lextra;
            blen -= lextra;
            l
        };

        if dist_root.is_empty() {
            status = Err(DeflateError::InvalidHuffmanTree);
            break;
        }
        let draw = dist_root[(buf & dist_mask) as usize];
        let (dsym, dbits) = match resolve_entry(dist_table, dist_tb, draw, buf) {
            Ok(v) => (usize::from(v.0), v.1),
            Err(err) => {
                status = Err(err);
                break;
            }
        };
        if dsym >= MAX_DIST_SYMS {
            status = Err(DeflateError::InvalidSymbol);
            break;
        }
        buf >>= dbits;
        blen -= dbits;

        let dextra = u32::from(DIST_EXTRA[dsym]);
        let dist = usize::from(DIST_BASE[dsym]) + (buf & ((1u64 << dextra) - 1)) as usize;
        buf >>= dextra;
        blen -= dextra;

        let max_dist = (op - out_base).min(max_window_bytes);
        if dist == 0 || dist > max_dist {
            status = Err(DeflateError::InvalidDistance);
            break;
        }
        copy_match_fast(dst, op, dist, len);
        op += len;
    }

    *out_pos = op;
    bits.pos = pos;
    bits.buf = buf & ((1u64 << blen) - 1);
    bits.len = blen;
    status
}

/// Outcome of the warmup direct-root fast loop before promoting a block to the multi-literal table.
pub(super) enum DirectOutcome {
    /// Consumed `END_OF_BLOCK`.
    EndOfBlock,
    /// Hand off the next token to the general loop (or flush progress).
    Yield,
    /// Block is literal- or short-match-dense; build the 10-bit multi-literal table and switch to
    /// [`inflate_huffman_fast_slice`].
    Promote,
}

/// Number of literals and short (`<= 16`-byte) matches before checking whether to promote to the
/// 10-bit multi-literal table and pre-sized output slice.
const PROMOTE_SHORT_TOKENS: usize = 256;

/// Maximum average emitted bytes per short token to promote; sparse blocks dominated by long LZ77
/// runs stay on the direct `Vec` loop so they pay neither `build_fast_lit` nor `out.resize`.
const PROMOTE_MAX_BYTES_PER_SHORT: usize = 6;

/// Direct-root Huffman fast path writing straight into `out` without building `fast_lit` or
/// zero-filling a slice tail. Keeps tiny and sparse long-match blocks at zero setup overhead, and
/// returns [`DirectOutcome::Promote`] once the block proves literal- or short-match-dense.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
pub(super) fn inflate_huffman_fast_direct(
    bits: &mut BitReader<'_>,
    lit: HuffmanView<'_>,
    dist_table: HuffmanView<'_>,
    out: &mut alloc::vec::Vec<u8>,
    out_base: usize,
    block_start: usize,
    short_tokens: &mut usize,
    max_window_bytes: usize,
    fast_in_end: usize,
    fast_out_end: usize,
) -> Result<DirectOutcome, DeflateError> {
    let lit_tb = usize::from(lit.table_bits);
    let dist_tb = usize::from(dist_table.table_bits);
    if lit_tb == 0 || lit_tb > LITLEN_ROOT_BITS || dist_tb > DIST_ROOT_BITS || bits.len >= 64 {
        return Ok(DirectOutcome::Yield);
    }
    let Some(lit_root) = lit.entries.get(..(1usize << lit_tb)) else {
        return Ok(DirectOutcome::Yield);
    };
    let dist_root = if dist_tb == 0 {
        &[]
    } else {
        let Some(slice) = dist_table.entries.get(..(1usize << dist_tb)) else {
            return Ok(DirectOutcome::Yield);
        };
        slice
    };
    let lit_mask = (lit_root.len() as u64) - 1;
    let dist_mask = (dist_root.len() as u64).saturating_sub(1);
    let data = bits.data;
    let mut pos = bits.pos;
    let mut buf = bits.buf;
    let mut blen = bits.len;
    let mut shorts = *short_tokens;
    let mut outcome = DirectOutcome::Yield;

    while pos <= fast_in_end && out.len() <= fast_out_end {
        refill_fast(data, &mut pos, &mut buf, &mut blen);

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
                shorts += 2;
                if shorts >= PROMOTE_SHORT_TOKENS
                    && out.len() - block_start <= shorts.saturating_mul(PROMOTE_MAX_BYTES_PER_SHORT)
                {
                    outcome = DirectOutcome::Promote;
                    break;
                }
                continue;
            }
            out.push(b0);
            shorts += 1;
        }

        if entry & FLAG_SUBTABLE != 0 || n == 0 {
            break;
        }
        let sym = (entry >> 8) as u16;
        if sym == END_OF_BLOCK {
            buf >>= n;
            blen -= n;
            outcome = DirectOutcome::EndOfBlock;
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
        super::copy_match(out, dist, len);
        if len <= 16 {
            shorts += 1;
            if shorts >= PROMOTE_SHORT_TOKENS
                && out.len() - block_start <= shorts.saturating_mul(PROMOTE_MAX_BYTES_PER_SHORT)
            {
                outcome = DirectOutcome::Promote;
                break;
            }
        }
    }

    *short_tokens = shorts;
    bits.pos = pos;
    bits.buf = buf & ((1u64 << blen) - 1);
    bits.len = blen;
    Ok(outcome)
}

/// Runs the remainder of a promoted (literal- / short-match-dense) Huffman block using a single
/// stack-local 10-bit multi-literal table and ramping pre-sized output slices (`4 -> 16 -> 64 KiB`).
///
/// Outlined with `#[inline(never)]` so the 4 KiB `fast_lit` stack frame and slice-loop registers
/// never bloat `inflate_huffman_inner` for tiny or sparse match-heavy blocks. Returns `Ok(true)`
/// once `END_OF_BLOCK` is consumed, or `Ok(false)` when fewer than [`FAST_IN_MARGIN`] input bytes
/// or [`FAST_OUT_MARGIN`] output bytes remain (handing the tail back to the general loop).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn inflate_huffman_promoted(
    bits: &mut BitReader<'_>,
    lit: HuffmanView<'_>,
    dist_table: HuffmanView<'_>,
    out: &mut alloc::vec::Vec<u8>,
    out_base: usize,
    limits: super::InflateLimits,
    fast_limit: &mut usize,
    fast_in_end: usize,
    mut progress: Option<&mut super::InflateProgressHook<'_>>,
) -> Result<bool, DeflateError> {
    let mut tbl = [0u32; FAST_LIT_SIZE];
    if !build_fast_lit(lit, &mut tbl) {
        return Ok(false);
    }
    let max_output_bytes = limits.max_output_bytes;
    let mut fast_chunk = FAST_CHUNK_INIT;
    loop {
        let step_limit = if let Some(hook) = progress.as_deref_mut() {
            hook.maybe_flush(out, out_base);
            (*fast_limit).min(hook.next_flush.saturating_add(FAST_OUT_MARGIN))
        } else {
            *fast_limit
        };
        if bits.pos > fast_in_end || bits.len >= 64 {
            return Ok(false);
        }
        if step_limit.saturating_sub(out.len()) < FAST_OUT_MARGIN {
            if *fast_limit < max_output_bytes
                && max_output_bytes.saturating_sub(out.len()) >= FAST_OUT_MARGIN
            {
                *fast_limit = super::grow_capped(out, FAST_OUT_MARGIN, max_output_bytes)?;
                continue;
            }
            return Ok(false);
        }
        let chunk_end = step_limit.min(out.len().saturating_add(fast_chunk));
        let out_end = chunk_end - FAST_OUT_MARGIN;
        let mut op = out.len();
        out.resize(chunk_end, 0);
        let res = inflate_huffman_fast_slice(
            bits,
            lit,
            dist_table,
            &tbl,
            &mut out[..chunk_end],
            &mut op,
            out_base,
            limits.max_window_bytes,
            fast_in_end,
            out_end,
        );
        out.truncate(op);
        if res? {
            return Ok(true);
        }
        if op <= out_end {
            return Ok(false);
        }
        fast_chunk = (fast_chunk << 2).min(FAST_CHUNK_MAX);
    }
}
