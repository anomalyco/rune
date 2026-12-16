//! Bounded streaming gzip (RFC 1952) decompression for SVGZ inputs, backed by [`rune_deflate`].
//!
//! Stops inflating as soon as the uncompressed output would exceed `max_bytes` and caps buffer
//! reservations to `max_bytes`, so a compressed bomb cannot allocate past the limit.

use rune_deflate::{
    DeflateError, GzipLimits, InflateLimits, InflateScratch, decompress_gzip_stream_with_limits,
};

use crate::ImageError;

const MAX_EMPTY_MEMBERS: usize = 64;
const MAX_MEMBERS: usize = 4_096;
const MAX_EMPTY_BLOCKS: usize = 64;
const MAX_BLOCKS_BASE: usize = 4_096;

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
    let mut scratch = InflateScratch::new();
    let mut member_inflate = InflateLimits::new(max_bytes);
    member_inflate.max_blocks = Some(MAX_BLOCKS_BASE.saturating_add(max_bytes / 256));
    member_inflate.max_consecutive_empty_blocks = Some(MAX_EMPTY_BLOCKS);
    member_inflate.max_total_empty_blocks = Some(MAX_EMPTY_BLOCKS);
    let limits = GzipLimits {
        max_output_bytes: max_bytes,
        max_members: Some(MAX_MEMBERS),
        max_consecutive_empty_members: Some(MAX_EMPTY_MEMBERS),
        max_total_empty_members: Some(MAX_EMPTY_MEMBERS),
        member_inflate_limits: Some(member_inflate),
    };
    decompress_gzip_stream_with_limits(bytes, 0, &mut out, limits, &mut scratch).map_err(|err| {
        match err {
            DeflateError::OutputLimitExceeded { .. } | DeflateError::OutOfMemory => too_large(),
            _ => malformed(),
        }
    })?;
    Ok(out)
}
