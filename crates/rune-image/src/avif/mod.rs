//! AVIF stills (`avif` feature), decoded via OS-native or runtime-loaded decoders as
//! straight-alpha sRGB RGBA8. Animated AVIF (`avis`) is rejected natively; on the web the browser
//! decodes its first frame.
#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
use crate::ColorGamut;
use crate::{ImageError, ImageLimits};

#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
mod codec;
mod color;
mod limits;
#[cfg_attr(test, allow(dead_code))]
pub(crate) mod orientation;

#[cfg(test)]
pub(super) use crate::header::bmff::{
    avif_dimensions_with_limits as dimensions_with_limits, is_avif, upright_size,
};

/// Decodes an AVIF still to straight-alpha sRGB RGBA8 under `limits`, enforcing the budget in
/// preflight, inside the native decoder (`Dav1dSettings::frame_size_limit` / header bounds), and
/// again before allocating the RGBA8 conversion buffer.
#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
pub(super) fn rgba_with_limits(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let (w, h, pixels, _) = decode_rgba_inner(bytes, limits, false)?;
    Ok((w, h, pixels))
}

/// Decodes an AVIF still to straight-alpha RGBA8 under `limits`, preserving Display P3 and
/// BT.2020 SDR gamuts as a tagged [`ColorGamut`] (matching PNG `cICP` and HEIF `nclx`) while
/// converting other ICC profiles and tone-mapping PQ/HLG/linear transfers to SDR sRGB.
#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
pub(super) fn rgba_with_gamut_and_limits(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32, Vec<u8>, ColorGamut), ImageError> {
    decode_rgba_inner(bytes, limits, true)
}

#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
fn decode_rgba_inner(
    bytes: &[u8],
    limits: ImageLimits,
    preserve_gamut: bool,
) -> Result<(u32, u32, Vec<u8>, ColorGamut), ImageError> {
    let icc = limits::inspect_with(bytes, limits)?;
    let orientation = orientation::parse_orientation(bytes).unwrap_or_default();
    let mut decoded = codec::decode_avif(bytes, limits, icc.is_some())?;
    let mut gamut = if decoded.color_applied {
        decoded.gamut
    } else if icc.is_some() {
        if preserve_gamut {
            super::icc::apply_rgba(icc, None, &mut decoded.pixels)
        } else {
            super::icc::convert_rgba_to_srgb(icc, &mut decoded.pixels);
            ColorGamut::Srgb
        }
    } else {
        decoded.cicp.apply_rgba8(&mut decoded.pixels)
    };
    if !preserve_gamut {
        match gamut {
            ColorGamut::Srgb => {}
            ColorGamut::DisplayP3 => crate::mips::convert_straight_p3_to_srgb(&mut decoded.pixels),
            ColorGamut::Bt2020 => crate::mips::convert_straight_bt2020_to_srgb(&mut decoded.pixels),
        }
        gamut = ColorGamut::Srgb;
    }
    let (w, h, pixels) = if decoded.orientation_applied {
        (decoded.width, decoded.height, decoded.pixels)
    } else {
        orientation.apply_rgba(decoded.width, decoded.height, decoded.pixels)?
    };
    Ok((w, h, pixels, gamut))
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
#[cfg_attr(not(any(test, all(feature = "avif", any(target_vendor = "apple", unix, windows), not(target_arch = "arm")))), allow(dead_code))]
pub(super) fn checked_rgba_bytes_with(w: usize, h: usize, limits: ImageLimits) -> Result<(u32, u32, usize), ImageError> {
    checked_rgba_bytes_raw(w, h, limits.max_side(), limits.max_pixels(), limits.max_alloc())
}

#[cfg_attr(not(any(test, all(feature = "avif", any(target_vendor = "apple", unix, windows), not(target_arch = "arm")))), allow(dead_code))]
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
#[cfg_attr(not(any(test, all(feature = "avif", any(target_vendor = "apple", unix, windows), not(target_arch = "arm")))), allow(dead_code))]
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

#[cfg(test)]
#[path = "color_tests.rs"]
mod color_tests;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(all(test, feature = "png"))]
#[path = "orientation_tests.rs"]
pub(crate) mod orientation_tests;
