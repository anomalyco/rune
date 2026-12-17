//! Bounded RFC 1951 raw DEFLATE decompressor and IEEE 802.3 CRC-32 shared by `.lottie` ZIP
//! extraction and downstream crates (`rune-image`, `rune-svg`, `rune-text`, `rune-kit-core`).
//!
//! Delegates decoding and CRC-32 to [`rune_deflate`] while preserving the existing
//! [`DeflateError`] and [`inflate_raw_stream`] contract, mid-stream output byte caps, and block
//! limits until downstream callers cut over directly.

#![forbid(unsafe_code)]

use rune_deflate::{InflateLimits, InflateScratch, inflate_raw_stream_with_limits};

use super::dotlottie::DotLottieLimits;
use super::limits::LottieError;

pub(super) const MIN_RATIO_CHECK_BYTES: usize = 1024;
/// Maximum cumulative (and consecutive) blocks permitted in a single DEFLATE stream that emit
/// zero output bytes.
const MAX_EMPTY_BLOCKS: usize = 64;
/// Baseline block count cap before scaling linearly with `max_out_bytes`.
const MAX_BLOCKS_BASE: usize = 4_096;

/// Computes IEEE 802.3 CRC-32.
#[inline]
pub fn crc32(bytes: &[u8]) -> u32 {
    rune_deflate::crc32(bytes)
}

/// Failure while inflating a bounded RFC 1951 raw DEFLATE stream.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeflateError {
    /// Corrupt, truncated, or invalid RFC 1951 bitstream.
    Malformed,
    /// Output would exceed `max_out_bytes` (`needed: None` on `usize` overflow or allocation failure).
    LimitExceeded { needed: Option<usize> },
}

/// Inflates one RFC 1951 raw DEFLATE stream starting at `src[start_pos..]` into `out`, capping
/// `out.len()` and buffer reservations at `max_out_bytes`. Returns the byte offset in `src`
/// immediately following the byte-aligned end of the stream.
pub fn inflate_raw_stream(
    src: &[u8],
    start_pos: usize,
    out: &mut Vec<u8>,
    max_out_bytes: usize,
) -> Result<usize, DeflateError> {
    let mut limits = InflateLimits::new(max_out_bytes);
    limits.max_blocks = Some(MAX_BLOCKS_BASE.saturating_add(max_out_bytes / 256));
    limits.max_consecutive_empty_blocks = Some(MAX_EMPTY_BLOCKS);
    limits.max_total_empty_blocks = Some(MAX_EMPTY_BLOCKS);
    let mut scratch = InflateScratch::new();
    inflate_raw_stream_with_limits(src, start_pos, out, limits, &mut scratch).map_err(|err| match err {
        rune_deflate::DeflateError::OutputLimitExceeded { needed } => DeflateError::LimitExceeded { needed },
        rune_deflate::DeflateError::OutOfMemory => DeflateError::LimitExceeded { needed: None },
        _ => DeflateError::Malformed,
    })
}

pub(super) fn inflate_raw_bounded(
    src: &[u8],
    hard_cap: usize,
    compressed_len: usize,
    limits: &DotLottieLimits,
) -> Result<Vec<u8>, LottieError> {
    let init_cap = src.len().saturating_mul(2).min(hard_cap).min(64 * 1024);
    let mut out = Vec::with_capacity(init_cap);
    inflate_raw_stream(src, 0, &mut out, hard_cap).map_err(|err| match err {
        DeflateError::Malformed => LottieError::InvalidArchive("malformed DEFLATE stream in zip entry".into()),
        DeflateError::LimitExceeded { needed: None } => {
            LottieError::ArchiveSizeLimitExceeded { bytes: usize::MAX, max: limits.max_entry_bytes }
        }
        DeflateError::LimitExceeded { needed: Some(need) } => {
            if need > MIN_RATIO_CHECK_BYTES
                && limits.max_compression_ratio > 0
                && need > compressed_len.saturating_mul(limits.max_compression_ratio)
            {
                LottieError::ArchiveCompressionRatioExceeded {
                    compressed: compressed_len,
                    decompressed: need,
                    max_ratio: limits.max_compression_ratio,
                }
            } else {
                LottieError::ArchiveSizeLimitExceeded { bytes: need, max: hard_cap }
            }
        }
    })?;
    Ok(out)
}
