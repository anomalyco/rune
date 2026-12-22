//! OpenEXR scanline-block compression and decompression (`NONE`, `RLE`, `ZIPS`, `ZIP`, `PIZ`).

use alloc::vec::Vec;

use rune_deflate::{DeflateScratch, InflateScratch, compress_zlib_with_scratch, decompress_zlib_with_scratch};

use crate::error::{ExrError, grow_scratch, map_deflate_err, reserve_scratch_clear};
use crate::piz::{PizScratch, decompress_piz};
use crate::types::{Channel, Compression};

/// Uncompressed byte size and pixel geometry of a single scanline or tile chunk.
#[derive(Clone, Copy)]
pub(crate) struct ChunkLayout {
    pub(crate) expected_len: usize,
    pub(crate) width: usize,
    pub(crate) lines: usize,
}

/// Minimum identical-byte run emitted as a repeated token in OpenEXR RLE.
const MIN_RUN_LEN: usize = 3;
/// Maximum run length (repeated or literal) emitted per token in OpenEXR RLE.
const MAX_RUN_LEN: usize = 127;

/// Reusable scratch storage for OpenEXR scanline decoding.
///
/// Reusing a `DecodeScratch` across repeated [`decode_rgba_f32_with_scratch`](crate::decode_rgba_f32_with_scratch)
/// or [`decode_rgba_f16_with_scratch`](crate::decode_rgba_f16_with_scratch) calls eliminates
/// per-chunk heap allocations for inflate tables, decompression buffers, and PIZ workspaces.
#[derive(Clone, Debug, Default)]
pub struct DecodeScratch {
    pub(crate) inflate: InflateScratch,
    pub(crate) raw: Vec<u8>,
    pub(crate) tmp: Vec<u8>,
    pub(crate) piz: PizScratch,
}

impl DecodeScratch {
    /// Creates an empty scratch buffer (allocates nothing until the first decode).
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }
}

/// Mask isolating the low 7 bits of each byte lane so pairwise sums never carry across bytes.
const SWAR_LO_7: u64 = 0x7F7F_7F7F_7F7F_7F7F;
/// Mask isolating bit 7 (the OpenEXR predictor's `±128` offset bit) of each byte lane.
const SWAR_HI_1: u64 = 0x8080_8080_8080_8080;

/// Adds two `u64` words as eight independent unsigned bytes modulo 256 with zero cross-lane carry.
#[inline]
const fn swar_add_u8(a: u64, b: u64) -> u64 {
    ((a & SWAR_LO_7) + (b & SWAR_LO_7)) ^ ((a ^ b) & SWAR_HI_1)
}

/// Computes the inclusive bytewise prefix sum modulo 256 across the eight little-endian bytes of
/// `x` in three carry-free Kogge-Stone steps.
#[inline]
const fn swar_prefix_sum_u8(mut x: u64) -> u64 {
    x = swar_add_u8(x, x << 8);
    x = swar_add_u8(x, x << 16);
    swar_add_u8(x, x << 32)
}

/// Returns the reconstructed final byte of the lower (even) half `lo` without writing it out.
///
/// Caller guarantees `!lo.is_empty()`. Because each of the `lo.len() - 1` predictor steps
/// subtracts 128 modulo 256 (equivalent to `^ 0x80`), pairs cancel and only an even `lo.len()`
/// flips bit 7 of the modulo-256 byte sum.
#[inline]
fn sum_even_end(lo: &[u8]) -> u8 {
    let (chunks, tail) = lo.as_chunks::<8>();
    let (pairs, rem) = chunks.as_chunks::<2>();
    let mut acc0 = 0u64;
    let mut acc1 = 0u64;
    for pair in pairs {
        acc0 = swar_add_u8(acc0, u64::from_le_bytes(pair[0]));
        acc1 = swar_add_u8(acc1, u64::from_le_bytes(pair[1]));
    }
    if let Some(&last) = rem.first() {
        acc0 = swar_add_u8(acc0, u64::from_le_bytes(last));
    }
    let merged = swar_add_u8(acc0, acc1);
    let mut sum = 0u8;
    for b in merged.to_le_bytes() {
        sum = sum.wrapping_add(b);
    }
    for &b in tail {
        sum = sum.wrapping_add(b);
    }
    if lo.len() % 2 == 0 {
        sum ^= 0x80;
    }
    sum
}

/// Fuses OpenEXR's even/odd byte reorder and forward horizontal byte predictor into a single
/// sequential read pass over `raw`, writing `[even..., odd...]` into `dst`.
///
/// Caller guarantees `raw.len() == dst.len()`.
pub(crate) fn reorder_predict(raw: &[u8], dst: &mut [u8]) {
    assert_eq!(raw.len(), dst.len());
    let n = raw.len();
    if n == 0 {
        return;
    }
    let half = n.div_ceil(2);
    let (even_dst, odd_dst) = dst.split_at_mut(half);
    let first_even = raw[0];
    even_dst[0] = first_even;
    if n == 1 {
        return;
    }
    let first_odd = raw[1];
    let mut prev_even = first_even;
    let mut prev_odd = first_odd;
    // Skip pair 0: `even_dst[0]` is `raw[0]` verbatim, while `odd_dst[0]` is differenced against
    // the final even byte and patched in once the loop finishes.
    let (pairs, rem) = raw[2..].as_chunks::<2>();
    for ((pair, e_out), o_out) in
        pairs.iter().zip(even_dst[1..].iter_mut()).zip(odd_dst[1..].iter_mut())
    {
        let e = pair[0];
        let o = pair[1];
        *e_out = e.wrapping_sub(prev_even).wrapping_add(128);
        *o_out = o.wrapping_sub(prev_odd).wrapping_add(128);
        prev_even = e;
        prev_odd = o;
    }
    if let Some(&last_even) = rem.first() {
        even_dst[half - 1] = last_even.wrapping_sub(prev_even).wrapping_add(128);
        prev_even = last_even;
    }
    odd_dst[0] = first_odd.wrapping_sub(prev_even).wrapping_add(128);
}

/// Fuses OpenEXR's inverse horizontal byte predictor and even/odd byte reinterleave, decoding
/// `src` (`[even..., odd...]`) into `raw` without mutating `src`.
///
/// A read-only SWAR pass over the lower half recovers the seed byte for the upper half, then two
/// independent 8-byte Kogge-Stone prefix-sum chains advance in parallel and write 16 interleaved
/// bytes per iteration (with a scalar tail for the remaining `0..15` bytes).
///
/// Caller guarantees `src.len() == raw.len()`.
pub(crate) fn reconstruct_interleave(src: &[u8], raw: &mut [u8]) {
    assert_eq!(src.len(), raw.len());
    let n = src.len();
    if n == 0 {
        return;
    }
    if n == 1 {
        raw[0] = src[0];
        return;
    }
    let half = n.div_ceil(2);
    let (lo, hi) = src.split_at(half);
    // Seeding the even accumulator at `0x80` cancels the `^ 0x80` offset on `lo[0]` because
    // `0x80 + (lo[0] ^ 0x80) == lo[0]` modulo 256, keeping every byte lane uniform.
    let mut acc_e = 0x80u8;
    let mut acc_o = sum_even_end(lo);

    let (dst_blocks, dst_tail) = raw.as_chunks_mut::<16>();
    let (lo_blocks, _) = lo.as_chunks::<8>();
    let (hi_blocks, _) = hi.as_chunks::<8>();
    for ((dst16, &lo8), &hi8) in dst_blocks.iter_mut().zip(lo_blocks).zip(hi_blocks) {
        let e_pref = swar_prefix_sum_u8(u64::from_le_bytes(lo8) ^ SWAR_HI_1);
        let o_pref = swar_prefix_sum_u8(u64::from_le_bytes(hi8) ^ SWAR_HI_1);
        let e_vals = swar_add_u8(u64::from_le_bytes([acc_e; 8]), e_pref);
        let o_vals = swar_add_u8(u64::from_le_bytes([acc_o; 8]), o_pref);
        // Advance each scalar carry by the block's top-lane total so the loop-carried chain is one
        // wrapping byte add per 16 output bytes instead of waiting on the splat and SWAR add.
        acc_e = acc_e.wrapping_add((e_pref >> 56) as u8);
        acc_o = acc_o.wrapping_add((o_pref >> 56) as u8);
        let eb = e_vals.to_le_bytes();
        let ob = o_vals.to_le_bytes();
        *dst16 = [
            eb[0], ob[0], eb[1], ob[1], eb[2], ob[2], eb[3], ob[3], eb[4], ob[4], eb[5], ob[5],
            eb[6], ob[6], eb[7], ob[7],
        ];
    }

    let done_pairs = dst_blocks.len() * 8;
    let (tail_pairs, tail_rem) = dst_tail.as_chunks_mut::<2>();
    for ((pair, &lo_b), &hi_b) in
        tail_pairs.iter_mut().zip(&lo[done_pairs..]).zip(&hi[done_pairs..])
    {
        acc_e = acc_e.wrapping_add(lo_b ^ 0x80);
        acc_o = acc_o.wrapping_add(hi_b ^ 0x80);
        pair[0] = acc_e;
        pair[1] = acc_o;
    }
    if let Some(last) = tail_rem.first_mut() {
        *last = acc_e.wrapping_add(lo[half - 1] ^ 0x80);
    }
}

/// Clears `dst`, ensures exact capacity without zero-filling, and separates even- and odd-indexed
/// bytes of `raw` into the lower and upper halves of `dst`.
#[cfg(test)]
pub(crate) fn reorder_into(raw: &[u8], dst: &mut Vec<u8>) -> Result<(), ExrError> {
    reserve_scratch_clear(dst, raw.len(), isize::MAX as usize)?;
    let pairs = raw.chunks_exact(2);
    let last = pairs.remainder().first().copied();
    dst.extend(pairs.clone().map(|p| p[0]));
    if let Some(byte) = last {
        dst.push(byte);
    }
    dst.extend(pairs.map(|p| p[1]));
    Ok(())
}

/// Reinterleaves the lower (even) and upper (odd) halves of `src` back into `raw`.
///
/// Caller guarantees `src.len() == raw.len()`.
#[cfg(test)]
pub(crate) fn interleave(src: &[u8], raw: &mut [u8]) {
    let half = raw.len().div_ceil(2);
    let (even_src, odd_src) = src.split_at(half);
    let mut pairs = raw.chunks_exact_mut(2);
    for ((pair, &lo), &hi) in (&mut pairs).zip(even_src.iter()).zip(odd_src.iter()) {
        pair[0] = lo;
        pair[1] = hi;
    }
    if let Some(last) = pairs.into_remainder().first_mut() {
        *last = even_src[half - 1];
    }
}

/// Applies OpenEXR's forward horizontal byte predictor in place (`d[i] = cur - prev + 128`).
#[cfg(test)]
pub(crate) fn predictor(buf: &mut [u8]) {
    if let Some((&mut first, rest)) = buf.split_first_mut() {
        let mut prev = first;
        for byte in rest {
            let cur = *byte;
            *byte = cur.wrapping_sub(prev).wrapping_add(128);
            prev = cur;
        }
    }
}

/// Applies OpenEXR's inverse horizontal byte predictor in place (`cur = prev + d[i] - 128`).
#[cfg(test)]
pub(crate) fn reconstruct(buf: &mut [u8]) {
    if let Some((&mut first, rest)) = buf.split_first_mut() {
        let mut prev = first;
        for byte in rest {
            let cur = prev.wrapping_add(*byte).wrapping_sub(128);
            *byte = cur;
            prev = cur;
        }
    }
}

/// Decodes OpenEXR signed-count RLE bytes into `out` (which must already have capacity for
/// `expected_len` bytes).
///
/// Unlike TIFF PackBits, a negative signed count `c < 0` denotes `-c` (`1..=128`) literal bytes,
/// while a non-negative count `c >= 0` denotes `c + 1` (`1..=128`) copies of the following byte.
pub(crate) fn rle_decompress(
    src: &[u8],
    out: &mut Vec<u8>,
    expected_len: usize,
) -> Result<(), ExrError> {
    out.clear();
    let mut pos = 0usize;
    while pos < src.len() {
        let count = i32::from(src[pos] as i8);
        pos += 1;
        if count < 0 {
            let n = (-count) as usize;
            let end = pos.checked_add(n).ok_or(ExrError::UnexpectedEof)?;
            let slice = src.get(pos..end).ok_or(ExrError::UnexpectedEof)?;
            if out.len().checked_add(n).is_none_or(|t| t > expected_len) {
                return Err(ExrError::InvalidData);
            }
            out.extend_from_slice(slice);
            pos = end;
        } else {
            let n = (count + 1) as usize;
            let &val = src.get(pos).ok_or(ExrError::UnexpectedEof)?;
            pos += 1;
            if out.len().checked_add(n).is_none_or(|t| t > expected_len) {
                return Err(ExrError::InvalidData);
            }
            out.resize(out.len() + n, val);
        }
    }
    if out.len() != expected_len {
        return Err(ExrError::InvalidData);
    }
    Ok(())
}

/// Encodes `src` with OpenEXR signed-count RLE into `out`, aborting and returning `false` as soon
/// as the encoded stream would reach or exceed `src.len()`.
pub(crate) fn rle_compress(src: &[u8], out: &mut Vec<u8>) -> bool {
    out.clear();
    let max_out = src.len();
    let mut run_start = 0usize;
    while run_start < max_out {
        let mut run_end = run_start + 1;
        while run_end < max_out
            && src[run_end] == src[run_start]
            && run_end - run_start < MAX_RUN_LEN
        {
            run_end += 1;
        }
        if run_end - run_start >= MIN_RUN_LEN {
            if out.len() + 2 >= max_out {
                return false;
            }
            out.push((run_end - run_start - 1) as u8);
            out.push(src[run_start]);
        } else {
            while run_end < max_out
                && run_end - run_start < MAX_RUN_LEN
                && (run_end + 2 >= max_out
                    || src[run_end] != src[run_end + 1]
                    || src[run_end] != src[run_end + 2])
            {
                run_end += 1;
            }
            let n = run_end - run_start;
            if out.len() + 1 + n >= max_out {
                return false;
            }
            out.push((-(n as i8)) as u8);
            out.extend_from_slice(&src[run_start..run_end]);
        }
        run_start = run_end;
    }
    true
}

/// Decompresses one OpenEXR scanline or tile chunk, returning a slice of exact length
/// `layout.expected_len`.
///
/// Per OpenEXR semantics, when `packed.len() == layout.expected_len` for any supported codec the
/// chunk was stored uncompressed because compression did not reduce its size, so `packed` is
/// borrowed directly without allocating, zeroing, or copying into `scratch.raw`.
pub(crate) fn decompress_chunk<'a>(
    compression: Compression,
    packed: &'a [u8],
    layout: ChunkLayout,
    channels: &[Channel],
    max_bytes: usize,
    scratch: &'a mut DecodeScratch,
) -> Result<&'a [u8], ExrError> {
    let expected_len = layout.expected_len;
    if packed.len() > expected_len
        || (compression == Compression::None && packed.len() != expected_len)
    {
        return Err(ExrError::InvalidData);
    }
    if !matches!(
        compression,
        Compression::None
            | Compression::Rle
            | Compression::Zips
            | Compression::Zip
            | Compression::Piz
    ) {
        return Err(ExrError::UnsupportedCompression(compression.to_byte()));
    }
    if expected_len > (isize::MAX as usize) {
        return Err(ExrError::MemoryLimitExceeded { needed: None, max: max_bytes });
    }
    if expected_len > max_bytes {
        return Err(ExrError::MemoryLimitExceeded { needed: Some(expected_len), max: max_bytes });
    }
    if packed.len() == expected_len {
        return Ok(packed);
    }
    match compression {
        Compression::Rle => {
            reserve_scratch_clear(&mut scratch.tmp, expected_len, max_bytes)?;
            rle_decompress(packed, &mut scratch.tmp, expected_len)?;
            let raw = grow_scratch(&mut scratch.raw, expected_len, max_bytes)?;
            reconstruct_interleave(&scratch.tmp, raw);
            Ok(raw)
        }
        Compression::Zips | Compression::Zip => {
            reserve_scratch_clear(&mut scratch.tmp, expected_len, max_bytes)?;
            let consumed = decompress_zlib_with_scratch(
                packed,
                &mut scratch.tmp,
                expected_len,
                &mut scratch.inflate,
            )
            .map_err(|e| map_deflate_err(e, max_bytes))?;
            if consumed != packed.len() {
                return Err(ExrError::TrailingData);
            }
            if scratch.tmp.len() != expected_len {
                return Err(ExrError::InvalidData);
            }
            let raw = grow_scratch(&mut scratch.raw, expected_len, max_bytes)?;
            reconstruct_interleave(&scratch.tmp, raw);
            Ok(raw)
        }
        Compression::Piz => {
            let raw = grow_scratch(&mut scratch.raw, expected_len, max_bytes)?;
            decompress_piz(
                packed,
                layout.width,
                layout.lines,
                channels,
                raw,
                &mut scratch.piz,
                max_bytes,
            )?;
            Ok(raw)
        }
        Compression::None => Err(ExrError::InvalidData),
        other => Err(ExrError::UnsupportedCompression(other.to_byte())),
    }
}

/// Compresses one raw scanline chunk into `compressed`, returning `true` if the compressed bytes
/// are strictly shorter than `raw` (otherwise the caller emits `raw` verbatim).
pub(crate) fn compress_chunk(
    compression: Compression,
    zlib_level: u8,
    raw: &[u8],
    tmp: &mut Vec<u8>,
    compressed: &mut Vec<u8>,
    deflate: &mut DeflateScratch,
) -> Result<bool, ExrError> {
    match compression {
        Compression::None => Ok(false),
        Compression::Rle => {
            let pred = grow_scratch(tmp, raw.len(), isize::MAX as usize)?;
            reorder_predict(raw, pred);
            Ok(rle_compress(pred, compressed))
        }
        Compression::Zips | Compression::Zip => {
            let pred = grow_scratch(tmp, raw.len(), isize::MAX as usize)?;
            reorder_predict(raw, pred);
            compressed.clear();
            compress_zlib_with_scratch(pred, zlib_level.min(9), compressed, deflate);
            Ok(compressed.len() < raw.len())
        }
        other => Err(ExrError::UnsupportedCompression(other.to_byte())),
    }
}

#[cfg(test)]
#[path = "compress_fast_tests.rs"]
mod fast_tests;
