//! AVIF stills and animated `avis` image sequences (`avif` feature, plus `animated` for
//! multi-frame playback), decoded via OS-native or runtime-loaded decoders as straight-alpha sRGB
//! RGBA8. When `animated` is off or `first_frame_only` is set, `avis` decodes frame 0 as a still.
#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
use crate::ColorGamut;
use crate::{ImageError, ImageLimits};

#[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
mod codec;
mod color;
mod limits;
#[cfg_attr(test, allow(dead_code))]
pub(crate) mod orientation;

#[cfg(all(
    feature = "avif",
    any(feature = "animated", test),
    not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))
))]
pub(crate) use codec::AvifFrames;

#[cfg(test)]
pub(super) use crate::header::bmff::{
    avif_dimensions_with_limits as dimensions_with_limits, is_avif, upright_size,
};

/// Returns `true` when native animated AVIF (`avis`) sequence decoding is available in this build
/// and on the current host.
///
/// Requires both the `avif` and `animated` features plus a supported native backend (`ImageIO`
/// with `public.avis` on Apple, or runtime-loaded `libdav1d` API 7.x on non-Apple Unix and
/// Windows). Returns `false` on 32-bit ARM, when either feature is disabled, or on browser
/// `wasm32` (where WebCodecs `ImageDecoder` support is queried asynchronously per load).
pub fn avif_sequences_available() -> bool {
    #[cfg(all(
        feature = "avif",
        feature = "animated",
        not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))
    ))]
    {
        codec::sequences_available()
    }
    #[cfg(not(all(
        feature = "avif",
        feature = "animated",
        not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))
    )))]
    {
        false
    }
}

#[cfg(all(
    feature = "avif",
    not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))
))]
pub(crate) fn sequence_dimensions_with_limits(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32), ImageError> {
    codec::sequence_dimensions_with_limits(bytes, limits)
}

#[cfg(all(
    feature = "avif",
    any(feature = "animated", test),
    not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))
))]
pub(crate) fn scan_sequence_ends(bytes: &[u8]) -> Option<Vec<f64>> {
    codec::scan_sequence_ends(bytes)
}

/// Attempts multi-frame `avis` decoding when `bytes` is an AVIF sequence and `limits`/`resize`
/// allow animation. Returns `Err(bytes)` to fall back to the still/frame-0 AVIF path.
#[cfg(all(
    feature = "avif",
    any(feature = "animated", test),
    not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))
))]
pub(crate) fn try_decode_animated_alive(
    bytes: crate::image::EncodedBytes,
    resize: Option<crate::mips::ResizeTarget>,
    max_px: Option<u32>,
    limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> Result<Option<Result<crate::Decoded, ImageError>>, crate::image::EncodedBytes> {
    if !crate::header::bmff::is_avif_sequence(&bytes)
        || limits.first_frame_only()
        || (resize.is_some() && limits.stream_animations_over().is_none())
    {
        return Err(bytes);
    }
    let orig_size = resize.filter(|r| r.preserve_intrinsic).and_then(|_| {
        sequence_dimensions_with_limits(&bytes, limits.for_source_decode())
            .ok()
            .map(|(w, h)| [w, h])
    });
    let anim_max_px = match (resize, orig_size) {
        (Some(t), Some([ow, oh])) if t.preserve_intrinsic => {
            let (tw, th) = t.dimensions(ow, oh);
            Some(tw.max(th))
        }
        _ => max_px,
    };
    let shared = bytes.into_arc();
    match crate::animated::decode_with_limits(&shared, anim_max_px, limits, alive) {
        crate::animated::AnimatedDecode::Done(mut res) => {
            if let (Ok(decoded), Some([ow, oh])) = (&mut res, orig_size)
                && decoded.intrinsic.is_none()
            {
                decoded.intrinsic = Some([ow as f32, oh as f32]);
            }
            Ok(Some(res))
        }
        crate::animated::AnimatedDecode::Cancelled => Ok(None),
        crate::animated::AnimatedDecode::NotAnimated => {
            Err(crate::image::EncodedBytes::Shared(shared))
        }
    }
}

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
    if crate::header::bmff::is_avif_sequence(bytes) {
        return codec::decode_sequence_first_frame(bytes, limits, preserve_gamut);
    }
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
#[path = "sequence_tests.rs"]
mod sequence_tests;

#[cfg(test)]
#[path = "tests.rs"]
mod tests;

#[cfg(all(test, feature = "png"))]
#[path = "orientation_tests.rs"]
pub(crate) mod orientation_tests;
