//! Zero-dependency, bounded 80-byte KTX2 header sniffing and dimension validation.
//!
//! Compiles under `feature = "runtime"` independently of the `ktx2` decode module so
//! `probe_raster` and `probe_raster_with_format` validate KTX2 headers even when KTX2 decoding is
//! disabled.
#![forbid(unsafe_code)]

use super::le_u32;
use crate::{ImageError, ImageLimits, MAX_SIDE};

/// 12-byte KTX2 file identifier (`«KTX 20»\r\n\x1A\n`).
pub(crate) const KTX2_IDENTIFIER: [u8; 12] = [
    0xAB, 0x4B, 0x54, 0x58, 0x20, 0x32, 0x30, 0xBB, 0x0D, 0x0A, 0x1A, 0x0A,
];

/// Fixed size of the KTX2 binary file header in bytes.
pub(crate) const HEADER_BYTES: usize = 80;
const MAX_METADATA_BYTES: usize = 1024 * 1024;

/// Whether `bytes` begins with the 12-byte KTX2 file identifier.
#[inline]
pub(crate) fn is_ktx2(bytes: &[u8]) -> bool {
    bytes.starts_with(&KTX2_IDENTIFIER)
}

/// Validated raw fields extracted from an 80-byte KTX2 header.
#[derive(Clone, Copy)]
#[allow(dead_code)] // Non-dimension fields are consumed by `crate::ktx2` when enabled.
pub(crate) struct RawKtx2Header {
    pub(crate) vk_format: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) level_count: usize,
    pub(crate) supercompression: u32,
    pub(crate) dfd_offset: u32,
    pub(crate) dfd_length: u32,
    pub(crate) kvd_offset: u32,
    pub(crate) kvd_length: u32,
}

#[inline]
fn is_supported_vk_format(vk_format: u32) -> bool {
    matches!(vk_format, 145 | 146 | 157..=184)
}

#[inline]
fn field_u32(hdr: &[u8; HEADER_BYTES], off: usize) -> u32 {
    le_u32(hdr, off).unwrap_or(0)
}

/// Parses and validates an 80-byte KTX2 file header without allocating or touching pixel levels.
pub(crate) fn parse_raw_header(hdr: &[u8; HEADER_BYTES]) -> Result<RawKtx2Header, ImageError> {
    if hdr[..12] != KTX2_IDENTIFIER {
        return Err(ImageError("invalid KTX2 identifier".into()));
    }
    let vk_format = field_u32(hdr, 12);
    if !is_supported_vk_format(vk_format) {
        return Err(ImageError(format!(
            "unsupported KTX2 vkFormat {vk_format} (expected ASTC LDR or BC7)"
        )));
    }
    let type_size = field_u32(hdr, 16);
    if type_size != 1 {
        return Err(ImageError(format!(
            "invalid KTX2 typeSize {type_size} for block format"
        )));
    }
    let width = field_u32(hdr, 20);
    let height = field_u32(hdr, 24);
    let depth = field_u32(hdr, 28);
    let layers = field_u32(hdr, 32);
    let faces = field_u32(hdr, 36);
    let level_count_raw = field_u32(hdr, 40);
    let supercompression = field_u32(hdr, 44);
    let dfd_offset = field_u32(hdr, 48);
    let dfd_length = field_u32(hdr, 52);
    let kvd_offset = field_u32(hdr, 56);
    let kvd_length = field_u32(hdr, 60);

    if width == 0 || height == 0 {
        return Err(ImageError("KTX2 image has zero dimension".into()));
    }
    if depth != 0 || layers != 0 || faces != 1 {
        return Err(ImageError(format!(
            "unsupported KTX2 dimensionality (depth={depth}, layers={layers}, faces={faces}; 2D single-face only)"
        )));
    }
    if supercompression != 0 && supercompression != 2 {
        return Err(ImageError(format!(
            "unsupported KTX2 supercompressionScheme {supercompression} (expected 0=none or 2=zstd)"
        )));
    }
    let level_count = if level_count_raw == 0 {
        1
    } else {
        level_count_raw as usize
    };
    let max_mips = 32 - width.max(height).leading_zeros() as usize;
    if level_count > max_mips {
        return Err(ImageError(format!(
            "KTX2 levelCount {level_count} exceeds maximum {max_mips} for {width}x{height}"
        )));
    }
    if dfd_length as usize > MAX_METADATA_BYTES || kvd_length as usize > MAX_METADATA_BYTES {
        return Err(ImageError(
            "KTX2 metadata section exceeds size limit".into(),
        ));
    }
    Ok(RawKtx2Header {
        vk_format,
        width,
        height,
        level_count,
        supercompression,
        dfd_offset,
        dfd_length,
        kvd_offset,
        kvd_length,
    })
}

/// Validates a KTX2 header from `bytes` under `limits` and returns its declared `(width, height)`.
pub(crate) fn probe_ktx2_dimensions(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32), ImageError> {
    let hdr_bytes: &[u8; HEADER_BYTES] = bytes
        .get(..HEADER_BYTES)
        .and_then(|s| s.try_into().ok())
        .ok_or_else(|| ImageError("truncated KTX2 header".into()))?;
    let hdr = parse_raw_header(hdr_bytes)?;
    let max_side = limits.max_side().min(MAX_SIDE);
    if hdr.width > max_side
        || hdr.height > max_side
        || u64::from(hdr.width) * u64::from(hdr.height) > limits.max_pixels()
    {
        return Err(ImageError("image exceeds pixel budget".into()));
    }
    Ok((hdr.width, hdr.height))
}
