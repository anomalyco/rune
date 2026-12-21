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

/// Separates even- and odd-indexed bytes of `raw` into the lower and upper halves of `dst`.
///
/// Caller guarantees `raw.len() == dst.len()`.
pub(crate) fn reorder(raw: &[u8], dst: &mut [u8]) {
    let half = raw.len().div_ceil(2);
    let (even_dst, odd_dst) = dst.split_at_mut(half);
    let mut t1 = 0usize;
    let mut t2 = 0usize;
    let mut i = 0usize;
    while i + 1 < raw.len() {
        even_dst[t1] = raw[i];
        odd_dst[t2] = raw[i + 1];
        t1 += 1;
        t2 += 1;
        i += 2;
    }
    if i < raw.len() {
        even_dst[t1] = raw[i];
    }
}

/// Reinterleaves the lower (even) and upper (odd) halves of `src` back into `raw`.
///
/// Caller guarantees `src.len() == raw.len()`.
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
            reconstruct(&mut scratch.tmp);
            let raw = grow_scratch(&mut scratch.raw, expected_len, max_bytes)?;
            interleave(&scratch.tmp, raw);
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
            reconstruct(&mut scratch.tmp);
            let raw = grow_scratch(&mut scratch.raw, expected_len, max_bytes)?;
            interleave(&scratch.tmp, raw);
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
            tmp.resize(raw.len(), 0);
            reorder(raw, tmp);
            predictor(tmp);
            Ok(rle_compress(tmp, compressed))
        }
        Compression::Zips | Compression::Zip => {
            tmp.resize(raw.len(), 0);
            reorder(raw, tmp);
            predictor(tmp);
            compressed.clear();
            compress_zlib_with_scratch(tmp, zlib_level.min(9), compressed, deflate);
            Ok(compressed.len() < raw.len())
        }
        other => Err(ExrError::UnsupportedCompression(other.to_byte())),
    }
}
