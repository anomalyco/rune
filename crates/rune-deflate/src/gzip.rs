//! RFC 1952 gzip framing (including `FEXTRA`, `FNAME`, `FCOMMENT`, `FHCRC`, CRC-32, `ISIZE`,
//! and concatenated multi-member streams).

use alloc::vec::Vec;

use crate::crc32::crc32;
use crate::deflate::compress_raw_with_scratch;
use crate::error::DeflateError;
use crate::inflate::{InflateLimits, inflate_raw_stream_with_limits, initial_buffer};
use crate::stream::{DeflateScratch, InflateScratch};

pub(crate) const DEFAULT_MAX_CONSECUTIVE_EMPTY_MEMBERS: usize = 64;

/// Safety bounds applied while decompressing single or concatenated RFC 1952 gzip streams.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GzipLimits {
    /// Maximum cumulative `out.len()` across all members (inclusive).
    pub max_output_bytes: usize,
    /// Optional cap on total concatenated gzip members (`None` allows arbitrary member counts).
    pub max_members: Option<usize>,
    /// Optional cap on consecutive zero-output gzip members (default `Some(64)`).
    /// Resets to `0` whenever a member emits at least one output byte.
    pub max_consecutive_empty_members: Option<usize>,
    /// Optional cap on cumulative zero-output gzip members across the whole stream (default
    /// `None` so unconstrained concatenated gzip streams decode normally).
    pub max_total_empty_members: Option<usize>,
    /// Optional per-member [`InflateLimits`] applied when inflating each member's raw DEFLATE
    /// payload (default `None`, using `InflateLimits::new(max_output_bytes)`).
    ///
    /// When set, its `max_output_bytes` caps the bytes appended by each individual member
    /// (relative to `out.len()` before that member), clamped to `self.max_output_bytes` so
    /// cumulative `out.len()` never exceeds `GzipLimits::max_output_bytes`.
    pub member_inflate_limits: Option<InflateLimits>,
}

impl GzipLimits {
    /// Creates default limits capped at `max_output_bytes` with no total-member cap,
    /// `Some(64)` consecutive empty members, no cumulative empty-member cap, and default
    /// per-member inflate limits.
    #[inline]
    pub const fn new(max_output_bytes: usize) -> Self {
        Self {
            max_output_bytes,
            max_members: None,
            max_consecutive_empty_members: Some(DEFAULT_MAX_CONSECUTIVE_EMPTY_MEMBERS),
            max_total_empty_members: None,
            member_inflate_limits: None,
        }
    }
}

impl Default for GzipLimits {
    #[inline]
    fn default() -> Self {
        Self::new(usize::MAX)
    }
}

pub(crate) const FLG_FHCRC: u8 = 0x02;
pub(crate) const FLG_FEXTRA: u8 = 0x04;
pub(crate) const FLG_FNAME: u8 = 0x08;
pub(crate) const FLG_FCOMMENT: u8 = 0x10;
pub(crate) const FLG_RESERVED: u8 = 0xe0;

/// Decompresses one or more concatenated RFC 1952 gzip members from `src` with no explicit output cap.
///
/// Prefer [`decompress_gzip_limit`] when decoding untrusted inputs.
pub fn decompress_gzip(src: &[u8]) -> Result<Vec<u8>, DeflateError> {
    decompress_gzip_limit(src, usize::MAX)
}

/// Decompresses one or more concatenated RFC 1952 gzip members from `src`, validating headers
/// (including `FHCRC`), CRC-32, `ISIZE mod 2^32`, trailing bytes, and capping total output at
/// `max_output_bytes`.
pub fn decompress_gzip_limit(src: &[u8], max_output_bytes: usize) -> Result<Vec<u8>, DeflateError> {
    let mut scratch = InflateScratch::new();
    let mut out = initial_buffer(src.len(), max_output_bytes);
    decompress_gzip_with_scratch(src, &mut out, max_output_bytes, &mut scratch)?;
    Ok(out)
}

/// Appends one or more concatenated RFC 1952 gzip members from `src` into `out` (capping total
/// `out.len()` at `max_output_bytes`), reusing `scratch`. Fails with [`DeflateError::TrailingData`]
/// if non-gzip bytes follow the final member.
pub fn decompress_gzip_with_scratch(
    src: &[u8],
    out: &mut Vec<u8>,
    max_output_bytes: usize,
    scratch: &mut InflateScratch,
) -> Result<usize, DeflateError> {
    decompress_gzip_with_limits(src, out, GzipLimits::new(max_output_bytes), scratch)
}

/// Same as [`decompress_gzip_with_scratch`], enforcing custom [`GzipLimits`].
pub fn decompress_gzip_with_limits(
    src: &[u8],
    out: &mut Vec<u8>,
    limits: GzipLimits,
    scratch: &mut InflateScratch,
) -> Result<usize, DeflateError> {
    let consumed = decompress_gzip_stream_with_limits(src, 0, out, limits, scratch)?;
    if consumed != src.len() {
        return Err(DeflateError::TrailingData);
    }
    Ok(consumed)
}

/// Appends one or more concatenated RFC 1952 gzip members starting at `src[start_pos..]` into
/// `out` (capping total `out.len()` at `max_output_bytes`), stopping at the first byte offset that
/// does not begin with `[0x1f, 0x8b]`. Returns the byte offset immediately after the last member.
pub fn decompress_gzip_stream_with_scratch(
    src: &[u8],
    start_pos: usize,
    out: &mut Vec<u8>,
    max_output_bytes: usize,
    scratch: &mut InflateScratch,
) -> Result<usize, DeflateError> {
    decompress_gzip_stream_with_limits(src, start_pos, out, GzipLimits::new(max_output_bytes), scratch)
}

/// Same as [`decompress_gzip_stream_with_scratch`], enforcing custom [`GzipLimits`].
pub fn decompress_gzip_stream_with_limits(
    src: &[u8],
    start_pos: usize,
    out: &mut Vec<u8>,
    limits: GzipLimits,
    scratch: &mut InflateScratch,
) -> Result<usize, DeflateError> {
    if start_pos > src.len() {
        return Err(DeflateError::UnexpectedEof);
    }
    let mut pos = start_pos;
    let mut members = 0usize;
    let mut empty_members = 0usize;
    let mut total_empty_members = 0usize;

    loop {
        let before = out.len();
        let member_limits = match limits.member_inflate_limits {
            Some(mut ml) => {
                ml.max_output_bytes =
                    before.saturating_add(ml.max_output_bytes).min(limits.max_output_bytes);
                ml
            }
            None => InflateLimits::new(limits.max_output_bytes),
        };
        pos = decompress_member(src, pos, out, member_limits, scratch)?;
        members = members.saturating_add(1);
        if let Some(limit) = limits.max_members
            && members > limit
        {
            return Err(DeflateError::TooManyBlocks);
        }
        if out.len() == before {
            empty_members = empty_members.saturating_add(1);
            if let Some(limit) = limits.max_consecutive_empty_members
                && empty_members > limit
            {
                return Err(DeflateError::TooManyBlocks);
            }
            total_empty_members = total_empty_members.saturating_add(1);
            if let Some(limit) = limits.max_total_empty_members
                && total_empty_members > limit
            {
                return Err(DeflateError::TooManyBlocks);
            }
        } else {
            empty_members = 0;
        }
        if pos >= src.len() || !src[pos..].starts_with(&[0x1f, 0x8b]) {
            break;
        }
    }
    Ok(pos)
}

fn decompress_member(
    src: &[u8],
    start: usize,
    out: &mut Vec<u8>,
    member_limits: InflateLimits,
    scratch: &mut InflateScratch,
) -> Result<usize, DeflateError> {
    let head_end = start.checked_add(10).ok_or(DeflateError::UnexpectedEof)?;
    let head = src.get(start..head_end).ok_or(DeflateError::UnexpectedEof)?;
    if head[0] != 0x1f || head[1] != 0x8b || head[2] != 8 || head[3] & FLG_RESERVED != 0 {
        return Err(DeflateError::InvalidHeader);
    }
    let flg = head[3];
    let mut pos = head_end;

    if flg & FLG_FEXTRA != 0 {
        let len_end = pos.checked_add(2).ok_or(DeflateError::UnexpectedEof)?;
        let len_bytes = src.get(pos..len_end).ok_or(DeflateError::UnexpectedEof)?;
        let xlen = usize::from(u16::from_le_bytes([len_bytes[0], len_bytes[1]]));
        pos = len_end
            .checked_add(xlen)
            .filter(|&p| p <= src.len())
            .ok_or(DeflateError::UnexpectedEof)?;
    }
    if flg & FLG_FNAME != 0 {
        pos = skip_nul(src, pos)?;
    }
    if flg & FLG_FCOMMENT != 0 {
        pos = skip_nul(src, pos)?;
    }
    if flg & FLG_FHCRC != 0 {
        let crc_end = pos.checked_add(2).ok_or(DeflateError::UnexpectedEof)?;
        let crc_bytes = src.get(pos..crc_end).ok_or(DeflateError::UnexpectedEof)?;
        let expected_hcrc = u16::from_le_bytes([crc_bytes[0], crc_bytes[1]]);
        let actual_hcrc = (crc32(&src[start..pos]) & 0xffff) as u16;
        if actual_hcrc != expected_hcrc {
            return Err(DeflateError::InvalidHeader);
        }
        pos = crc_end;
    }

    let member_out_start = out.len();
    let end_pos = inflate_raw_stream_with_limits(src, pos, out, member_limits, scratch)?;
    let trailer_end = end_pos.checked_add(8).ok_or(DeflateError::UnexpectedEof)?;
    let trailer = src.get(end_pos..trailer_end).ok_or(DeflateError::UnexpectedEof)?;
    let expected_crc = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    let expected_size = u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]);
    let member_bytes = &out[member_out_start..];
    if crc32(member_bytes) != expected_crc {
        return Err(DeflateError::ChecksumMismatch);
    }
    if (member_bytes.len() as u32) != expected_size {
        return Err(DeflateError::LengthMismatch);
    }
    Ok(trailer_end)
}

#[inline]
fn skip_nul(src: &[u8], pos: usize) -> Result<usize, DeflateError> {
    let rel = src
        .get(pos..)
        .ok_or(DeflateError::UnexpectedEof)?
        .iter()
        .position(|&b| b == 0)
        .ok_or(DeflateError::UnexpectedEof)?;
    Ok(pos + rel + 1)
}

/// Compresses `src` into a deterministic RFC 1952 gzip stream (`MTIME = 0`, `OS = 3` Unix) at
/// `level` (`0..=9`).
pub fn compress_gzip(src: &[u8], level: u8) -> Vec<u8> {
    let mut scratch = DeflateScratch::new();
    let mut out = Vec::with_capacity(src.len().min(64 * 1024).saturating_add(18));
    compress_gzip_with_scratch(src, level, &mut out, &mut scratch);
    out
}

pub(crate) fn write_gzip_header(level: u8, out: &mut Vec<u8>) {
    let level = level.min(9);
    let xfl = if level >= 9 {
        2
    } else if level <= 1 {
        4
    } else {
        0
    };
    out.extend_from_slice(&[0x1f, 0x8b, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00, xfl, 0x03]);
}

/// Appends a deterministic RFC 1952 gzip stream (`MTIME = 0`, `OS = 3` Unix) for `src` at `level`
/// (`0..=9`) into `out`, reusing `scratch`.
pub fn compress_gzip_with_scratch(
    src: &[u8],
    level: u8,
    out: &mut Vec<u8>,
    scratch: &mut DeflateScratch,
) {
    write_gzip_header(level, out);
    compress_raw_with_scratch(src, level, out, scratch);
    out.extend_from_slice(&crc32(src).to_le_bytes());
    out.extend_from_slice(&(src.len() as u32).to_le_bytes());
}