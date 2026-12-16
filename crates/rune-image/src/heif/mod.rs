//! Opt-in HEIF/HEIC still decoding (`heif` feature) through runtime-loaded system `libheif`
//! (`libheif.so.1` / `libheif.1.dylib` / `heif.dll`).
//!
//! ISO-BMFF `ftyp` brand sniffing, dimension/allocation budget enforcement, strided pixel-plane
//! unpacking, and RAII resource guards compile on every target even when `heif` is disabled so
//! untrusted container validation and error paths are tested unconditionally without `libheif`.
#![deny(unsafe_code)]

use std::fmt;

use crate::{ColorGamut, ImageError, ImageLimits};

#[cfg(any(
    all(feature = "heif", any(unix, windows)),
    all(
        feature = "avif",
        any(unix, windows),
        not(any(target_vendor = "apple", target_arch = "arm"))
    )
))]
pub(crate) mod abi;
#[cfg(all(feature = "heif", any(unix, windows)))]
mod codec;
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(crate) mod guard;
mod header;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;

/// Maximum number of compatible brands allowed inside an ISO-BMFF `ftyp` box.
///
/// Every compatible brand in a valid box up to this ceiling is scanned so an `avif`/`avis` brand
/// past entry 32 cannot collide with HEIF, while oversized `ftyp` boxes stay O(1) bounded.
const MAX_COMPATIBLE_BRANDS: usize = 256;

/// ISO-BMFF `ftyp` brands identifying HEIF/HEIC containers.
///
/// `mif1` and `msf1` are generic HEIF structural brands shared with AVIF containers, so
/// [`is_heif`] explicitly excludes any `ftyp` that also advertises `avif` or `avis`.
const HEIF_BRANDS: &[[u8; 4]] = &[
    *b"heic",
    *b"heix",
    *b"hevc",
    *b"hevx",
    *b"heim",
    *b"heis",
    *b"hevm",
    *b"hevs",
    *b"mif1",
    *b"msf1",
];

/// Structured error returned by the HEIF/HEIC still decoder.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HeifError {
    /// `rune-image` was compiled without the opt-in `heif` Cargo feature.
    FeatureDisabled,
    /// System `libheif` could not be loaded at runtime or is unavailable on this target.
    CodecUnavailable(String),
    /// Image dimensions or decoded RGBA8 buffer bytes exceed the active [`ImageLimits`].
    OverBudget {
        /// Width in pixels that exceeded the budget (or `0` when rejected by a zero-pixel budget).
        width: u32,
        /// Height in pixels that exceeded the budget (or `0` when rejected by a zero-pixel budget).
        height: u32,
    },
    /// Truncated, malformed, or unsupported HEIF/HEIC container or image metadata.
    InvalidInput(String),
    /// System `libheif` reported a decoding failure (for example corrupt bitstream or missing codec plugin).
    DecodeFailed(String),
}

impl fmt::Display for HeifError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FeatureDisabled => f.write_str("HEIF/HEIC images need rune's `heif` feature"),
            Self::CodecUnavailable(msg) => write!(f, "HEIF/HEIC codec unavailable: {msg}"),
            Self::OverBudget { width: 0, height: 0 } => {
                f.write_str("HEIF/HEIC image exceeds pixel budget")
            }
            Self::OverBudget { width, height } => {
                write!(f, "HEIF/HEIC image {width}×{height} exceeds pixel budget")
            }
            Self::InvalidInput(msg) => write!(f, "HEIF/HEIC: {msg}"),
            Self::DecodeFailed(msg) => write!(f, "HEIF/HEIC decode failed: {msg}"),
        }
    }
}

impl std::error::Error for HeifError {}

impl From<HeifError> for ImageError {
    fn from(err: HeifError) -> Self {
        ImageError(err.to_string())
    }
}

/// Parses the major brand and compatible-brand slice of a complete ISO-BMFF `ftyp` box.
///
/// Rejects truncated boxes, invalid box sizes (`< 16` for 32-bit boxes, `< 24` for 64-bit wide
/// boxes), compatible-brand payloads whose length is not a multiple of 4 bytes, and oversized
/// boxes declaring more than [`MAX_COMPATIBLE_BRANDS`] compatible brands.
fn parse_ftyp_brands(bytes: &[u8]) -> Option<([u8; 4], &[u8])> {
    if bytes.len() < 16 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let size32 = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
    let (header, end) = match size32 {
        0 => (8usize, bytes.len()),
        1 => {
            if bytes.len() < 24 {
                return None;
            }
            let size64 = u64::from_be_bytes([
                bytes[8], bytes[9], bytes[10], bytes[11],
                bytes[12], bytes[13], bytes[14], bytes[15],
            ]);
            if size64 < 24 {
                return None;
            }
            let end = usize::try_from(size64).ok()?;
            if end > bytes.len() {
                return None;
            }
            (16usize, end)
        }
        size if size < 16 => return None,
        size => {
            let end = size as usize;
            if end > bytes.len() {
                return None;
            }
            (8usize, end)
        }
    };
    let body = bytes.get(header..end)?;
    let major: [u8; 4] = body.get(..4)?.try_into().ok()?;
    let compatible = body.get(8..)?;
    if compatible.len() % 4 != 0 || compatible.len() / 4 > MAX_COMPATIBLE_BRANDS {
        return None;
    }
    Some((major, compatible))
}

/// Whether `bytes` begin with a well-formed ISO-BMFF `ftyp` box advertising a HEIF/HEIC brand
/// (`heic`, `heix`, `hevc`, `hevx`, `heim`, `heis`, `hevm`, `hevs`, `mif1`, or `msf1`) without
/// advertising an AVIF brand (`avif` or `avis`).
pub(crate) fn is_heif(bytes: &[u8]) -> bool {
    let Some((major, compatible)) = parse_ftyp_brands(bytes) else {
        return false;
    };
    let is_avif_brand = |b: &[u8; 4]| b == b"avif" || b == b"avis";
    if is_avif_brand(&major) {
        return false;
    }
    let mut matched = HEIF_BRANDS.contains(&major);
    for brand in compatible.as_chunks::<4>().0 {
        if is_avif_brand(brand) {
            return false;
        }
        if HEIF_BRANDS.contains(brand) {
            matched = true;
        }
    }
    matched
}

/// Reports whether native HEIF/HEIC decoding (including an HEVC decoder in system `libheif`)
/// is available in this build and runtime environment.
///
/// Always returns `false` when `rune-image` is built without the opt-in `heif` feature or on
/// targets without runtime `libheif` loading (such as `wasm32`). When `heif` is enabled on
/// Unix or Windows, the first call probes `heif_have_decoder_for_format(HEIF_COMPRESSION_HEVC)`
/// and caches the result in an atomic flag so subsequent calls perform a single atomic load
/// without re-opening `libheif`, even after [`heif_release`].
pub fn heif_available() -> bool {
    #[cfg(all(feature = "heif", any(unix, windows)))]
    {
        abi::hevc_decoder_available()
    }
    #[cfg(not(all(feature = "heif", any(unix, windows))))]
    {
        false
    }
}

/// Attempts to unload runtime-loaded system `libheif` when no HEIF decode is currently in flight.
///
/// Non-blocking: returns `true` if `libheif` was loaded and has been finalized (`heif_deinit`
/// when exported) and unloaded (`dlclose` / `FreeLibrary`), or `false` if `heif` is disabled,
/// `libheif` is not loaded, or a decode currently holds the library lock. A subsequent HEIF decode
/// reloads `libheif` transparently, while [`heif_available`] keeps its cached probe result without
/// reloading the library.
pub fn heif_release() -> bool {
    #[cfg(all(feature = "heif", any(unix, windows)))]
    {
        abi::release()
    }
    #[cfg(not(all(feature = "heif", any(unix, windows))))]
    {
        false
    }
}

/// Validates a HEIF/HEIC container header against `limits` and returns its declared primary
/// `(width, height)` without loading `libheif`.
pub(crate) fn dimensions_with_limits(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32), ImageError> {
    header::parse_with_limits(bytes, limits).map_err(ImageError::from)
}

/// Returns upright display `[width, height]` for a validated HEIF/HEIC container from its primary
/// item's `irot`/`imir` properties, or `None` when a `clap` clean-aperture crop is associated
/// with the primary item or the container metadata is malformed.
pub(crate) fn upright_size(bytes: &[u8], w: u32, h: u32) -> Option<[u32; 2]> {
    header::upright_size(bytes, w, h)
}

/// Decodes a HEIF/HEIC still image to straight-alpha RGBA8 under `limits`, preserving Display P3
/// when tagged and converting other embedded RGB ICC profiles to sRGB.
#[cfg(all(feature = "heif", any(unix, windows)))]
pub(crate) fn rgba_with_limits(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32, Vec<u8>, ColorGamut), HeifError> {
    codec::decode_heif(bytes, limits)
}

#[cfg(all(feature = "heif", not(any(unix, windows))))]
pub(crate) fn rgba_with_limits(
    _: &[u8],
    _: ImageLimits,
) -> Result<(u32, u32, Vec<u8>, ColorGamut), HeifError> {
    Err(HeifError::CodecUnavailable(
        "system libheif is not available on this target".into(),
    ))
}

#[cfg(not(feature = "heif"))]
pub(crate) fn rgba_with_limits(
    _: &[u8],
    _: ImageLimits,
) -> Result<(u32, u32, Vec<u8>, ColorGamut), HeifError> {
    Err(HeifError::FeatureDisabled)
}

/// Validates image dimensions and checked RGBA8 byte length against `limits` before decoding or
/// allocating pixel buffers.
pub(crate) fn checked_rgba_bytes_with(
    width: u32,
    height: u32,
    limits: ImageLimits,
) -> Result<(u32, u32, usize), HeifError> {
    if width == 0 || height == 0 {
        return Err(HeifError::InvalidInput("image has zero dimension".into()));
    }
    if width > limits.max_side() || height > limits.max_side() {
        return Err(HeifError::OverBudget { width, height });
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .filter(|&n| n <= limits.max_pixels())
        .ok_or(HeifError::OverBudget { width, height })?;
    let bytes = pixels
        .checked_mul(4)
        .filter(|&n| n <= limits.max_alloc())
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(HeifError::OverBudget { width, height })?;
    Ok((width, height, bytes))
}

/// Validates signed `libheif` handle/image dimensions (`c_int`) against `limits` before decoding.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(crate) fn checked_handle_dims(
    raw_width: i32,
    raw_height: i32,
    limits: ImageLimits,
) -> Result<(u32, u32, usize), HeifError> {
    if raw_width <= 0 || raw_height <= 0 {
        return Err(HeifError::InvalidInput(
            "image reported non-positive dimensions".into(),
        ));
    }
    checked_rgba_bytes_with(raw_width as u32, raw_height as u32, limits)
}

/// Computes the exact minimum readable byte span `(height - 1) * stride + row_bytes` for a
/// strided interleaved plane with `bpp` bytes per pixel.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(crate) fn checked_plane_len(
    width: u32,
    height: u32,
    stride: usize,
    bpp: usize,
) -> Result<(usize, usize), HeifError> {
    let row_bytes = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(bpp))
        .ok_or_else(|| HeifError::InvalidInput("row byte count overflow".into()))?;
    if stride < row_bytes {
        return Err(HeifError::InvalidInput("plane stride smaller than row width".into()));
    }
    let rows = usize::try_from(height)
        .ok()
        .filter(|&h| h > 0)
        .ok_or_else(|| HeifError::InvalidInput("image has zero height".into()))?;
    let plane_len = (rows - 1)
        .checked_mul(stride)
        .and_then(|n| n.checked_add(row_bytes))
        .ok_or_else(|| HeifError::InvalidInput("plane byte length overflow".into()))?;
    Ok((row_bytes, plane_len))
}

/// Copies a strided RGBA8 plane into a tightly packed straight-alpha RGBA8 buffer under `limits`.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(crate) fn copy_strided_rgba(
    src: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    premultiplied: bool,
    limits: ImageLimits,
) -> Result<Vec<u8>, HeifError> {
    let (w, h, total_bytes) = checked_rgba_bytes_with(width, height, limits)?;
    let (row_bytes, needed) = checked_plane_len(w, h, stride, 4)?;
    if src.len() < needed {
        return Err(HeifError::InvalidInput("truncated RGBA plane buffer".into()));
    }
    let mut out = Vec::new();
    out.try_reserve_exact(total_bytes)
        .map_err(|_| HeifError::OverBudget { width: w, height: h })?;
    for row in 0..h as usize {
        let start = row * stride;
        let dst_start = out.len();
        out.extend_from_slice(&src[start..start + row_bytes]);
        if premultiplied {
            unpremultiply_row(&mut out[dst_start..]);
        }
    }
    Ok(out)
}

/// Expands a strided opaque RGB8 plane into a tightly packed RGBA8 buffer (`a = 255`) under `limits`.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(crate) fn copy_strided_rgb_to_rgba(
    src: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    limits: ImageLimits,
) -> Result<Vec<u8>, HeifError> {
    let (w, h, total_bytes) = checked_rgba_bytes_with(width, height, limits)?;
    let (row_bytes, needed) = checked_plane_len(w, h, stride, 3)?;
    if src.len() < needed {
        return Err(HeifError::InvalidInput("truncated RGB plane buffer".into()));
    }
    let mut out = Vec::new();
    out.try_reserve_exact(total_bytes)
        .map_err(|_| HeifError::OverBudget { width: w, height: h })?;
    for row in 0..h as usize {
        let start = row * stride;
        for rgb in src[start..start + row_bytes].as_chunks::<3>().0 {
            out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
    }
    Ok(out)
}

/// Converts a single premultiplied RGBA8 row to straight-alpha RGBA8 in place.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
fn unpremultiply_row(row: &mut [u8]) {
    for px in row.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            let a16 = u16::from(a);
            let half = a16 / 2;
            px[0] = ((u16::from(px[0]) * 255 + half) / a16).min(255) as u8;
            px[1] = ((u16::from(px[1]) * 255 + half) / a16).min(255) as u8;
            px[2] = ((u16::from(px[2]) * 255 + half) / a16).min(255) as u8;
        }
    }
}