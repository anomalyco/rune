//! RFC 8878 frame header parsing and one-shot/multi-frame slice decompression.

use alloc::vec::Vec;

use crate::block::{BlockHeader, FrameState, decode_block};
use crate::error::{DecodeLimits, MAX_BLOCK_SIZE, ZstdError, try_reserve_exact_cap};
use crate::fse::PredefDecTables;
use crate::huffman::HuffTable;
use crate::xxhash64::xxhash64;

/// Standard Zstandard frame magic number (`0xFD2F_B528` little-endian).
pub const ZSTD_MAGIC: u32 = 0xFD2F_B528;

/// Standard Zstandard 4-byte frame magic in wire (little-endian) order.
pub const ZSTD_MAGIC_BYTES: [u8; 4] = [0x28, 0xB5, 0x2F, 0xFD];

/// Lowest RFC 8878 skippable frame magic number (`0x184D_2A50`).
pub const SKIPPABLE_MAGIC_MIN: u32 = 0x184D_2A50;

/// Highest RFC 8878 skippable frame magic number (`0x184D_2A5F`).
pub const SKIPPABLE_MAGIC_MAX: u32 = 0x184D_2A5F;

const INITIAL_RESERVE_CAP: usize = 64 * 1024;

/// Returns `true` when `bytes` starts with the 4-byte Zstandard frame magic (`28 B5 2F FD`).
#[inline]
pub fn is_zstd(bytes: &[u8]) -> bool {
    bytes.starts_with(&ZSTD_MAGIC_BYTES)
}

/// Parsed RFC 8878 Zstandard frame header metadata.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    /// Effective frame window size in bytes (`content_size` when `single_segment` is `true`).
    pub window_size: u64,
    /// Declared uncompressed frame payload length, if present in the header.
    pub content_size: Option<u64>,
    /// Whether `Single_Segment_flag` was set (no `Window_Descriptor` byte; `content_size` present).
    pub single_segment: bool,
    /// Whether `Content_Checksum_flag` was set (4-byte trailing `xxHash64` checksum).
    pub has_checksum: bool,
    /// Dictionary ID declared by the header (`0` means no dictionary).
    pub dictionary_id: u32,
}

/// Reusable scratch storage for decompression across repeated calls.
#[derive(Clone, Debug, Default)]
pub struct DecodeScratch {
    pub(crate) literals: Vec<u8>,
    pub(crate) huff: HuffTable,
    /// Zero-sized marker retained for internal callers (predefined decode tables are `const`).
    pub(crate) predef: Option<PredefDecTables>,
}

impl DecodeScratch {
    /// Creates an empty scratch buffer (allocates nothing until the first compressed block).
    #[inline]
    pub const fn new() -> Self {
        Self {
            literals: Vec::new(),
            huff: HuffTable::new(),
            predef: None,
        }
    }

    /// Clears buffered literals and the cached Huffman tree while retaining backing capacities.
    #[inline]
    pub fn clear(&mut self) {
        self.literals.clear();
        self.huff.clear();
    }
}

#[inline]
pub(crate) fn header_body_len(fhd: u8) -> usize {
    let fcs_flag = (fhd >> 6) & 3;
    let single_segment = ((fhd >> 5) & 1) != 0;
    let dict_flag = fhd & 3;
    let wd_len = usize::from(!single_segment);
    let dict_len = match dict_flag {
        0 => 0,
        1 => 1,
        2 => 2,
        _ => 4,
    };
    let fcs_len = match (fcs_flag, single_segment) {
        (0, false) => 0,
        (0, true) => 1,
        (1, _) => 2,
        (2, _) => 4,
        _ => 8,
    };
    wd_len + dict_len + fcs_len
}

pub(crate) fn parse_header_body(fhd: u8, body: &[u8]) -> Result<FrameHeader, ZstdError> {
    if (fhd & 0x08) != 0 {
        return Err(ZstdError::ReservedHeaderBit);
    }
    let fcs_flag = (fhd >> 6) & 3;
    let single_segment = ((fhd >> 5) & 1) != 0;
    let has_checksum = ((fhd >> 2) & 1) != 0;
    let dict_flag = fhd & 3;
    let mut pos = 0usize;

    let mut window_size = if !single_segment {
        let &wd = body.get(pos).ok_or(ZstdError::UnexpectedEof)?;
        pos += 1;
        let exp = u32::from(wd >> 3);
        let mant = u64::from(wd & 7);
        let base = 1u64 << (10 + exp);
        base + (base >> 3) * mant
    } else {
        0
    };

    let dictionary_id = match dict_flag {
        0 => 0,
        1 => {
            let &b = body.get(pos).ok_or(ZstdError::UnexpectedEof)?;
            pos += 1;
            u32::from(b)
        }
        2 => {
            let b = body.get(pos..pos + 2).ok_or(ZstdError::UnexpectedEof)?;
            pos += 2;
            u32::from(u16::from_le_bytes([b[0], b[1]]))
        }
        _ => {
            let b = body.get(pos..pos + 4).ok_or(ZstdError::UnexpectedEof)?;
            pos += 4;
            u32::from_le_bytes([b[0], b[1], b[2], b[3]])
        }
    };

    let content_size = match (fcs_flag, single_segment) {
        (0, false) => None,
        (0, true) => {
            let &b = body.get(pos).ok_or(ZstdError::UnexpectedEof)?;
            Some(u64::from(b))
        }
        (1, _) => {
            let b = body.get(pos..pos + 2).ok_or(ZstdError::UnexpectedEof)?;
            Some(u64::from(u16::from_le_bytes([b[0], b[1]])) + 256)
        }
        (2, _) => {
            let b = body.get(pos..pos + 4).ok_or(ZstdError::UnexpectedEof)?;
            Some(u64::from(u32::from_le_bytes([b[0], b[1], b[2], b[3]])))
        }
        _ => {
            let b = body.get(pos..pos + 8).ok_or(ZstdError::UnexpectedEof)?;
            Some(u64::from_le_bytes([
                b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7],
            ]))
        }
    };

    if single_segment {
        window_size = content_size.unwrap_or(0);
    }

    Ok(FrameHeader {
        window_size,
        content_size,
        single_segment,
        has_checksum,
        dictionary_id,
    })
}

/// Parses the RFC 8878 frame header starting at `input[0]` (including the 4-byte magic).
///
/// Returns `(header, header_byte_len)`.
pub fn parse_frame_header(input: &[u8]) -> Result<(FrameHeader, usize), ZstdError> {
    let magic_bytes = input.get(..4).ok_or(ZstdError::UnexpectedEof)?;
    let magic = u32::from_le_bytes([
        magic_bytes[0],
        magic_bytes[1],
        magic_bytes[2],
        magic_bytes[3],
    ]);
    if magic != ZSTD_MAGIC {
        return Err(ZstdError::InvalidMagic(magic));
    }
    let &fhd = input.get(4).ok_or(ZstdError::UnexpectedEof)?;
    if (fhd & 0x08) != 0 {
        return Err(ZstdError::ReservedHeaderBit);
    }
    let body_len = header_body_len(fhd);
    let body = input.get(5..5 + body_len).ok_or(ZstdError::UnexpectedEof)?;
    let header = parse_header_body(fhd, body)?;
    Ok((header, 5 + body_len))
}

pub(crate) fn validate_header(
    header: FrameHeader,
    total_emitted: usize,
    limits: DecodeLimits,
) -> Result<usize, ZstdError> {
    if header.dictionary_id != 0 {
        return Err(ZstdError::UnsupportedDictionary);
    }
    if let Some(fcs) = header.content_size {
        let needed = (total_emitted as u64).checked_add(fcs);
        if needed.is_none_or(|n| n > limits.max_output_bytes as u64) {
            return Err(ZstdError::OutputLimitExceeded {
                needed: needed.and_then(|n| usize::try_from(n).ok()),
            });
        }
    }
    if header.window_size > limits.max_window_bytes {
        return Err(ZstdError::WindowSizeTooLarge {
            window_size: header.window_size,
            max_window_bytes: limits.max_window_bytes,
        });
    }
    Ok(MAX_BLOCK_SIZE.min(usize::try_from(header.window_size).unwrap_or(usize::MAX)))
}

pub(crate) fn check_frame_counts(
    frames: &mut usize,
    empty_frames: &mut usize,
    emitted: u64,
    limits: DecodeLimits,
) -> Result<(), ZstdError> {
    *frames = frames.saturating_add(1);
    if let Some(limit) = limits.max_frames {
        if *frames > limit {
            return Err(ZstdError::TooManyFrames);
        }
    }
    if emitted == 0 {
        *empty_frames = empty_frames.saturating_add(1);
        if let Some(limit) = limits.max_consecutive_empty_frames {
            if *empty_frames > limit {
                return Err(ZstdError::TooManyFrames);
            }
        }
    } else {
        *empty_frames = 0;
    }
    Ok(())
}

fn decode_frame_slice(
    src: &[u8],
    mut pos: usize,
    out: &mut Vec<u8>,
    limits: DecodeLimits,
    scratch: &mut DecodeScratch,
) -> Result<(usize, u64), ZstdError> {
    let &fhd = src.get(pos).ok_or(ZstdError::UnexpectedEof)?;
    pos += 1;
    if (fhd & 0x08) != 0 {
        return Err(ZstdError::ReservedHeaderBit);
    }
    let body_len = header_body_len(fhd);
    let body = src.get(pos..pos + body_len).ok_or(ZstdError::UnexpectedEof)?;
    pos += body_len;
    let header = parse_header_body(fhd, body)?;
    let max_block_size = validate_header(header, out.len(), limits)?;

    if let Some(fcs) = header.content_size {
        let rem_in = src.len() - pos;
        let rem_out = limits.max_output_bytes - out.len();
        let hint = usize::try_from(fcs)
            .unwrap_or(usize::MAX)
            .min(INITIAL_RESERVE_CAP)
            .min(rem_out)
            .min(rem_in.saturating_mul(8));
        if hint > 0 {
            try_reserve_exact_cap(out, hint, limits.max_output_bytes)?;
        }
    }

    let frame_start = out.len();
    let mut frame_emitted = 0u64;
    let mut state = FrameState::new();
    scratch.huff.clear();
    core::mem::swap(&mut state.huff, &mut scratch.huff);
    loop {
        let bh_bytes = src.get(pos..pos + 3).ok_or(ZstdError::UnexpectedEof)?;
        pos += 3;
        let bh = BlockHeader::parse([bh_bytes[0], bh_bytes[1], bh_bytes[2]], max_block_size)?;
        let pay_len = bh.payload_len();
        let end = pos.checked_add(pay_len).ok_or(ZstdError::UnexpectedEof)?;
        let payload = src.get(pos..end).ok_or(ZstdError::UnexpectedEof)?;
        pos = end;
        let prior_total = out.len();
        let emitted = decode_block(
            bh,
            payload,
            header.window_size,
            max_block_size,
            frame_start,
            prior_total,
            limits.max_output_bytes,
            &mut state,
            &mut scratch.literals,
            &mut scratch.predef,
            out,
        )?;
        frame_emitted = frame_emitted.saturating_add(emitted as u64);
        if let Some(expected) = header.content_size {
            if frame_emitted > expected {
                return Err(ZstdError::ContentSizeMismatch {
                    expected,
                    actual: frame_emitted,
                });
            }
        }
        if bh.last {
            break;
        }
    }

    if let Some(expected) = header.content_size {
        if frame_emitted != expected {
            return Err(ZstdError::ContentSizeMismatch {
                expected,
                actual: frame_emitted,
            });
        }
    }
    if header.has_checksum {
        let cs = src.get(pos..pos + 4).ok_or(ZstdError::UnexpectedEof)?;
        pos += 4;
        let expected = u32::from_le_bytes([cs[0], cs[1], cs[2], cs[3]]);
        let actual = xxhash64(&out[frame_start..], 0) as u32;
        if actual != expected {
            return Err(ZstdError::ChecksumMismatch { expected, actual });
        }
    }
    state.huff.clear();
    core::mem::swap(&mut state.huff, &mut scratch.huff);
    Ok((pos, frame_emitted))
}

fn decode_stream(
    src: &[u8],
    out: &mut Vec<u8>,
    limits: DecodeLimits,
    scratch: &mut DecodeScratch,
    single_frame: bool,
) -> Result<usize, ZstdError> {
    if out.len() > limits.max_output_bytes {
        return Err(ZstdError::OutputLimitExceeded {
            needed: Some(out.len()),
        });
    }
    if src.is_empty() {
        return Err(ZstdError::UnexpectedEof);
    }
    let mut pos = 0usize;
    let mut frames = 0usize;
    let mut empty_frames = 0usize;
    while pos < src.len() {
        if let Some(limit) = limits.max_frames {
            if frames >= limit {
                return Err(ZstdError::TooManyFrames);
            }
        }
        let magic_bytes = src.get(pos..pos + 4).ok_or(ZstdError::UnexpectedEof)?;
        let magic = u32::from_le_bytes([
            magic_bytes[0],
            magic_bytes[1],
            magic_bytes[2],
            magic_bytes[3],
        ]);
        pos += 4;
        if (SKIPPABLE_MAGIC_MIN..=SKIPPABLE_MAGIC_MAX).contains(&magic) {
            let sz_bytes = src.get(pos..pos + 4).ok_or(ZstdError::UnexpectedEof)?;
            let skip = u32::from_le_bytes([sz_bytes[0], sz_bytes[1], sz_bytes[2], sz_bytes[3]]);
            let skip_usize = usize::try_from(skip).map_err(|_| ZstdError::UnexpectedEof)?;
            let next = pos
                .checked_add(4)
                .and_then(|p| p.checked_add(skip_usize))
                .ok_or(ZstdError::UnexpectedEof)?;
            if next > src.len() {
                return Err(ZstdError::UnexpectedEof);
            }
            pos = next;
            check_frame_counts(&mut frames, &mut empty_frames, 0, limits)?;
            continue;
        }
        if magic != ZSTD_MAGIC {
            return Err(ZstdError::InvalidMagic(magic));
        }
        let (next, emitted) = decode_frame_slice(src, pos, out, limits, scratch)?;
        pos = next;
        check_frame_counts(&mut frames, &mut empty_frames, emitted, limits)?;
        if single_frame {
            return Ok(pos);
        }
    }
    if single_frame {
        return Err(ZstdError::UnexpectedEof);
    }
    Ok(pos)
}

/// Decompresses one or more concatenated RFC 8878 Zstandard frames (skipping skippable frames)
/// with the default [`DecodeLimits`] (`128 MiB` window, no explicit output byte cap).
///
/// Prefer [`decompress_limit`] or [`decompress_with_limits`] for untrusted inputs.
pub fn decompress(src: &[u8]) -> Result<Vec<u8>, ZstdError> {
    decompress_limit(src, usize::MAX)
}

/// Decompresses one or more concatenated RFC 8878 Zstandard frames from `src`, rejecting outputs
/// exceeding `max_output_bytes`.
pub fn decompress_limit(src: &[u8], max_output_bytes: usize) -> Result<Vec<u8>, ZstdError> {
    decompress_with_limits(src, DecodeLimits::new(max_output_bytes))
}

/// Decompresses one or more concatenated RFC 8878 Zstandard frames from `src`, enforcing `limits`.
pub fn decompress_with_limits(src: &[u8], limits: DecodeLimits) -> Result<Vec<u8>, ZstdError> {
    let mut out = Vec::new();
    let mut scratch = DecodeScratch::new();
    decompress_into(src, &mut out, limits, &mut scratch)?;
    Ok(out)
}

/// Appends one or more concatenated RFC 8878 Zstandard frames from `src` into `out`, enforcing
/// `limits` (capping total `out.len()` at `limits.max_output_bytes`) and reusing `scratch`.
///
/// Returns the total byte count consumed (`src.len()`).
pub fn decompress_into(
    src: &[u8],
    out: &mut Vec<u8>,
    limits: DecodeLimits,
    scratch: &mut DecodeScratch,
) -> Result<usize, ZstdError> {
    decode_stream(src, out, limits, scratch, false)
}

/// Skips any leading skippable frames, decompresses exactly one Zstandard frame from `src` into
/// `out`, and returns the byte offset immediately following that frame.
pub fn decompress_single_frame(
    src: &[u8],
    out: &mut Vec<u8>,
    limits: DecodeLimits,
    scratch: &mut DecodeScratch,
) -> Result<usize, ZstdError> {
    decode_stream(src, out, limits, scratch, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn windowed_frame(block_payload: &[u8]) -> Vec<u8> {
        let mut frame = Vec::with_capacity(9 + block_payload.len());
        frame.extend_from_slice(&ZSTD_MAGIC_BYTES);
        frame.push(0x00); // Single_Segment=0, no FCS/checksum/dict
        frame.push(0x00); // Window_Descriptor=0 -> 1 KiB window (max_block_size = 1024)
        let bh = 1u32 | (2u32 << 1) | ((block_payload.len() as u32) << 3);
        frame.extend_from_slice(&bh.to_le_bytes()[..3]);
        frame.extend_from_slice(block_payload);
        frame
    }

    #[test]
    fn scratch_reuses_huffman_capacity_without_leaking_tree_across_frames() {
        // Direct Huffman table `[1, 1]` -> sym 2 has 1-bit code `1`; `0x1F` is four `2`s + sentinel.
        let hdr = 2u32 | (4u32 << 4) | (3u32 << 14);
        let mut block = hdr.to_le_bytes()[..3].to_vec();
        block.extend_from_slice(&[129, 0x11, 0x1F, 0x00]);
        let frame = windowed_frame(&block);

        let mut scratch = DecodeScratch::new();
        let mut out = Vec::new();
        decompress_into(&frame, &mut out, DecodeLimits::default(), &mut scratch).unwrap();
        assert_eq!(out, [2u8; 4]);
        let cap = scratch.huff.capacity();
        assert!(cap >= 4);
        assert!(scratch.huff.is_empty());

        out.clear();
        decompress_into(&frame, &mut out, DecodeLimits::default(), &mut scratch).unwrap();
        assert_eq!(out, [2u8; 4]);
        assert_eq!(scratch.huff.capacity(), cap);

        // Treeless literals (`lit_type = 3`) in a new frame must still fail with MissingHuffmanTable.
        let treeless_hdr = 3u32 | (4u32 << 4) | (1u32 << 14);
        let mut treeless_block = treeless_hdr.to_le_bytes()[..3].to_vec();
        treeless_block.extend_from_slice(&[0x1F, 0x00]);
        let treeless_frame = windowed_frame(&treeless_block);
        assert_eq!(
            decompress_into(&treeless_frame, &mut out, DecodeLimits::default(), &mut scratch),
            Err(ZstdError::MissingHuffmanTable)
        );
    }
}
