//! AVIF stills (`avif` feature), decoded via OS-native or runtime-loaded decoders as
//! straight-alpha sRGB RGBA8. Animated AVIF (`avis`) is rejected natively; on the web the browser
//! decodes its first frame.
use crate::{ImageError, ImageLimits};

#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
mod codec;
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), feature = "avif")), allow(dead_code))]
mod limits;
pub(crate) mod orientation;

/// An AVIF brand an ISO-BMFF `ftyp` box declares.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum FtypBrand {
    /// `avif`: a still image.
    Still,
    /// `avis`: an image sequence.
    Sequence,
}

/// The `ftyp` box's major brand and its compatible brands (the 4-byte brands after the major
/// brand and minor version, bounded by the box's declared size).
fn ftyp_brands(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    if bytes.len() < 12 || &bytes[4..8] != b"ftyp" {
        return None;
    }
    let size = u32::from_be_bytes(bytes[0..4].try_into().ok()?);
    let (header, end) = match size {
        0 => (8, bytes.len()),
        1 => (16, usize::try_from(u64::from_be_bytes(bytes.get(8..16)?.try_into().ok()?)).ok()?.min(bytes.len())),
        size if size < 8 => return None,
        size => (8, (size as usize).min(bytes.len())),
    };
    let body = bytes.get(header..end)?;
    Some((body.get(..4)?, body.get(8..)?))
}

/// The AVIF brand an ISO-BMFF `ftyp` box declares, checking the major brand and the first 32
/// compatible brands like Chromium's AVIF sniffer. `avis` wins over `avif`.
pub(super) fn ftyp_brand(bytes: &[u8]) -> Option<FtypBrand> {
    let (major, compatible) = ftyp_brands(bytes)?;
    let has = |brand: &[u8]| major == brand || compatible.as_chunks::<4>().0.iter().take(32).any(|b| b == brand);
    if has(b"avis") {
        Some(FtypBrand::Sequence)
    } else if has(b"avif") {
        Some(FtypBrand::Still)
    } else {
        None
    }
}

/// Whether `bytes` are an ISO-BMFF file of an AVIF brand, by its major or a compatible brand.
pub(super) fn is_avif(bytes: &[u8]) -> bool {
    ftyp_brand(bytes).is_some()
}

/// Decodes an AVIF still to straight-alpha sRGB RGBA8 under `limits`, enforcing the budget in
/// preflight, inside the native decoder (`Dav1dSettings::frame_size_limit` / header bounds), and
/// again before allocating the RGBA8 conversion buffer.
#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
pub(super) fn rgba_with_limits(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let icc = limits::inspect_with(bytes, limits)?;
    let orientation = orientation::parse_orientation(bytes).unwrap_or_default();
    let mut decoded = codec::decode_avif(bytes, limits, icc.is_some())?;
    if !decoded.icc_applied {
        super::icc::convert_rgba_to_srgb(icc, &mut decoded.pixels);
    }
    if decoded.orientation_applied {
        Ok((decoded.width, decoded.height, decoded.pixels))
    } else {
        orientation.apply_rgba(decoded.width, decoded.height, decoded.pixels)
    }
}

#[cfg(all(feature = "avif", target_arch = "arm"))]
pub(super) fn rgba_with_limits(_: &[u8], _: ImageLimits) -> Result<(u32, u32, Vec<u8>), ImageError> {
    Err(ImageError("AVIF decoding is not supported on 32-bit ARM targets".into()))
}

#[cfg(any(not(feature = "avif"), all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn rgba_with_limits(_: &[u8], _: ImageLimits) -> Result<(u32, u32, Vec<u8>), ImageError> {
    Err(ImageError("AVIF images need rune's `avif` feature".into()))
}

#[cfg(test)]
#[cfg_attr(not(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown"))))), allow(dead_code))]
pub(super) fn rgba(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), ImageError> {
    rgba_with_limits(bytes, ImageLimits::new())
}

#[cfg(all(test, feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
pub(crate) fn is_codec_unavailable(err: &ImageError) -> bool {
    err.0.starts_with(codec::CODEC_UNAVAILABLE_PREFIX)
}

/// Validates decoded dimensions and checked RGBA8 byte size against [`ImageLimits`] before
/// allocating a conversion buffer.
#[cfg_attr(not(any(test, all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))), allow(dead_code))]
pub(super) fn checked_rgba_bytes_with(w: usize, h: usize, limits: ImageLimits) -> Result<(u32, u32, usize), ImageError> {
    checked_rgba_bytes_raw(w, h, limits.max_side(), limits.max_pixels(), limits.max_alloc())
}

#[cfg_attr(not(any(test, all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))), allow(dead_code))]
pub(super) fn checked_rgba_bytes_raw(
    w: usize,
    h: usize,
    max_dim: u32,
    max_pixels: u64,
    max_alloc: u64,
) -> Result<(u32, u32, usize), ImageError> {
    let (Ok(w32), Ok(h32)) = (u32::try_from(w), u32::try_from(h)) else { return Err(limits::too_large()); };
    if w32 == 0 || h32 == 0 || w32 > max_dim || h32 > max_dim { return Err(limits::too_large()); }
    let pixels = u64::from(w32).checked_mul(u64::from(h32)).filter(|&n| n <= max_pixels).ok_or_else(limits::too_large)?;
    let bytes = pixels
        .checked_mul(4)
        .filter(|&n| n <= max_alloc)
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(limits::too_large)?;
    Ok((w32, h32, bytes))
}

#[cfg(test)]
#[allow(dead_code)]
pub(super) fn checked_rgba_bytes(w: usize, h: usize) -> Result<(u32, u32, usize), ImageError> {
    checked_rgba_bytes_with(w, h, ImageLimits::new())
}

/// Converts one premultiplied RGBA8 row to straight alpha in place, zeroing RGB on fully
/// transparent pixels and rounding translucent channels to the nearest byte.
#[cold]
#[cfg_attr(not(any(test, all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))), allow(dead_code))]
pub(super) fn unpremultiply_row(row: &mut [u8]) {
    for px in row.as_chunks_mut::<4>().0 {
        let a = px[3];
        if a == 0 {
            px[..3].fill(0);
        } else if a < 255 {
            let a16 = u16::from(a);
            for ch in &mut px[..3] {
                *ch = ((u16::from(*ch) * 255 + a16 / 2) / a16).min(255) as u8;
            }
        }
    }
}

/// Validates an AVIF container and returns its declared primary `(width, height)`.
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"), feature = "avif")), allow(dead_code))]
pub(super) fn dimensions_with_limits(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32), ImageError> {
    limits::dimensions_with(bytes, limits)
}

/// Returns display `[width, height]` for an AVIF still from its primary item's `irot` and `imir`
/// properties, or `None` for AVIF sequences (`avis`) or malformed/unbounded containers.
pub(super) fn upright_size(bytes: &[u8], w: u32, h: u32) -> Option<[u32; 2]> {
    if ftyp_brand(bytes) != Some(FtypBrand::Still) {
        return None;
    }
    let orientation = orientation::parse_orientation(bytes)?;
    Some(orientation.upright_dimensions(w, h))
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(all(test, feature = "png"))]
#[path = "orientation_tests.rs"]
pub(crate) mod orientation_tests;
