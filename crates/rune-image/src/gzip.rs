//! Bounded streaming gzip (RFC 1952) decompression for SVGZ inputs, backed by
//! [`rune_core::deflate`].
//!
//! Stops inflating as soon as the uncompressed output would exceed `max_bytes` and caps buffer
//! reservations to `max_bytes`, so a compressed bomb cannot allocate past the limit.

use rune_core::deflate::{DeflateError, crc32, inflate_raw_stream};

use crate::ImageError;

const MAX_EMPTY_MEMBERS: usize = 64;
const MAX_MEMBERS: usize = 4_096;

#[cold]
#[inline(never)]
fn malformed() -> ImageError { ImageError("SVG: provided data has a malformed GZip content".into()) }
#[cold]
#[inline(never)]
fn too_large() -> ImageError { ImageError("SVG is too large".into()) }

/// Decompresses one or more concatenated gzip members into a buffer capped at `max_bytes`.
pub(crate) fn decompress(bytes: &[u8], max_bytes: usize) -> Result<Vec<u8>, ImageError> {
    let init_cap = bytes.len().saturating_mul(2).min(max_bytes).min(64 * 1024);
    let mut out = Vec::with_capacity(init_cap);
    let mut pos = 0usize;
    let mut members = 0usize;
    let mut empty_members = 0usize;
    loop {
        let before = out.len();
        pos = decompress_member(bytes, pos, &mut out, max_bytes)?;
        members += 1;
        if members > MAX_MEMBERS {
            return Err(malformed());
        }
        if out.len() == before {
            empty_members += 1;
            if empty_members > MAX_EMPTY_MEMBERS {
                return Err(malformed());
            }
        }
        if pos >= bytes.len() || !bytes[pos..].starts_with(&[0x1f, 0x8b]) {
            break;
        }
    }
    Ok(out)
}

fn decompress_member(bytes: &[u8], start: usize, out: &mut Vec<u8>, max_bytes: usize) -> Result<usize, ImageError> {
    let head = bytes.get(start..start.checked_add(10).ok_or_else(malformed)?).ok_or_else(malformed)?;
    if head[0] != 0x1f || head[1] != 0x8b || head[2] != 8 || head[3] & 0xe0 != 0 {
        return Err(malformed());
    }
    let flg = head[3];
    let mut pos = start + 10;
    if flg & 0x04 != 0 {
        let len_bytes = bytes.get(pos..pos.checked_add(2).ok_or_else(malformed)?).ok_or_else(malformed)?;
        let xlen = usize::from(u16::from_le_bytes([len_bytes[0], len_bytes[1]]));
        pos = pos.checked_add(2 + xlen).filter(|&p| p <= bytes.len()).ok_or_else(malformed)?;
    }
    if flg & 0x08 != 0 {
        pos = skip_nul(bytes, pos)?;
    }
    if flg & 0x10 != 0 {
        pos = skip_nul(bytes, pos)?;
    }
    if flg & 0x02 != 0 {
        pos = pos.checked_add(2).filter(|&p| p <= bytes.len()).ok_or_else(malformed)?;
    }

    let member_out_start = out.len();
    let end_pos = inflate_raw_stream(bytes, pos, out, max_bytes).map_err(|err| match err {
        DeflateError::Malformed => malformed(),
        DeflateError::LimitExceeded { .. } => too_large(),
    })?;
    let trailer = bytes.get(end_pos..end_pos.checked_add(8).ok_or_else(malformed)?).ok_or_else(malformed)?;
    let want_crc = u32::from_le_bytes([trailer[0], trailer[1], trailer[2], trailer[3]]);
    let want_size = u32::from_le_bytes([trailer[4], trailer[5], trailer[6], trailer[7]]);
    let member_bytes = &out[member_out_start..];
    if crc32(member_bytes) != want_crc || (member_bytes.len() as u32) != want_size {
        return Err(malformed());
    }
    Ok(end_pos + 8)
}

fn skip_nul(bytes: &[u8], pos: usize) -> Result<usize, ImageError> {
    let rel = bytes.get(pos..).ok_or_else(malformed)?.iter().position(|&b| b == 0).ok_or_else(malformed)?;
    Ok(pos + rel + 1)
}
