//! Native AVIF still decoder dispatch over OS-native and runtime-loaded backends:
//! - Apple (`target_vendor = "apple"`): `ImageIO` (`CGImageSource`) + `CoreGraphics`.
//! - Unix non-Apple: runtime-loaded `libdav1d.so.7` (API 7.x, verified via `dav1d_version_api`)
//!   with safe-Rust YUV conversion, falling back to `libheif.so.1` (`HEIF_COMPRESSION_AV1 = 4`).
//! - Windows: runtime-loaded `dav1d.dll` (API 7.x) -> `heif.dll` -> Windows Imaging Component
//!   (`CLSID_WICImagingFactory2` to `GUID_WICPixelFormat32bppRGBA`).
//!
//! Callers run `avif::limits::inspect_with` before entering this module so animated `avis`
//! sequences and over-budget headers/OBUs fail pre-decode. Every backend also rejects zero-pixel
//! budgets up front and validates dimensions and checked RGBA8 byte sizes before allocating pixel
//! buffers.
#![deny(unsafe_code)]

#[cfg(target_vendor = "apple")]
use super::color::ColorAction;
use super::color::{NclxColor, parse_av1_seq_hdr_color, resolve_cicp};
use super::limits::too_large;
use crate::{ColorGamut, ImageError, ImageLimits};

#[cfg(target_vendor = "apple")]
mod apple;
#[cfg(all(any(unix, windows), not(target_vendor = "apple")))]
mod convert;
#[cfg(all(any(unix, windows), not(target_vendor = "apple")))]
mod dav1d;
#[cfg(all(any(unix, windows), not(target_vendor = "apple")))]
mod dynlib;
#[cfg(all(any(unix, windows), not(target_vendor = "apple")))]
mod libheif;
#[cfg(all(any(unix, windows), not(target_vendor = "apple")))]
mod picture;
mod sequence;
#[cfg(target_os = "windows")]
mod wic;
#[cfg(test)]
mod validate_tests;

#[cfg(any(feature = "animated", test))]
pub(crate) use sequence::AvifFrames;
#[cfg(any(feature = "animated", test))]
pub(super) use sequence::scan_sequence_ends;
#[cfg(feature = "animated")]
pub(super) use sequence::sequences_available;
pub(super) use sequence::{decode_sequence_first_frame, sequence_dimensions_with_limits};

/// Prefix shared by all graceful codec-unavailable errors returned when no OS/runtime AVIF
/// decoder is present (mirrors `HeifError::CodecUnavailable`).
#[cfg_attr(not(test), allow(dead_code))]
pub(super) const CODEC_UNAVAILABLE_PREFIX: &str = "AVIF codec unavailable: ";

/// Decoded straight-alpha RGBA8 AVIF frame plus flags indicating whether the backend already
/// applied ICC/CICP colour management or container `irot`/`imir` orientation.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct DecodedAvif {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) pixels: Vec<u8>,
    pub(super) color_applied: bool,
    pub(super) orientation_applied: bool,
    pub(super) gamut: ColorGamut,
    pub(super) cicp: NclxColor,
}

#[cfg(all(any(unix, windows), not(target_vendor = "apple")))]
enum BackendError {
    Unavailable(String),
    Fatal(ImageError),
}

#[cold]
#[inline(never)]
fn invalid(msg: &str) -> ImageError {
    ImageError(format!("AVIF: {msg}"))
}

#[cold]
#[inline(never)]
fn avif_err(e: &dyn std::fmt::Display) -> ImageError {
    ImageError(format!("AVIF: {e}"))
}

#[cold]
#[inline(never)]
fn codec_unavailable(msg: &str) -> ImageError {
    ImageError(format!("{CODEC_UNAVAILABLE_PREFIX}{msg}"))
}

/// Parses and validates an AVIF container strictly as a single-frame `av01` still (with an
/// optional `av01` alpha plane) before any OS or runtime decoder backend is loaded or invoked.
pub(super) fn parse_and_validate_avif(bytes: &[u8]) -> Result<rune_avif_parse::AvifData, ImageError> {
    use rune_avif_parse::FourCc;

    let parse_limits = rune_avif_parse::ParseLimits::new()
        .with_ignore_oversized_icc(true)
        .with_max_grid_tiles(0);
    let avif = rune_avif_parse::read_avif_with_limits(bytes, parse_limits)
        .map_err(|e| avif_err(&e))?;
    if avif.file_type.is_animated() {
        return Err(invalid("animated AVIF is not supported"));
    }
    if avif.file_type.major_brand != FourCc::AVIF {
        return Err(invalid("ftyp major brand must be avif"));
    }
    if avif.grid.is_some() || avif.alpha_grid.is_some() {
        return Err(invalid("grid-based AVIF collage is not supported"));
    }
    if avif.has_derived_items {
        return Err(invalid("derived AVIF image items are not supported"));
    }
    if avif.primary_item_type != Some(FourCc::AV01) {
        return Err(invalid(
            "primary_item_id missing or type is not av01 in iinf box",
        ));
    }
    if avif.primary_item.is_empty() {
        return Err(invalid("primary AV1 item payload is empty"));
    }
    if avif.alpha_item.is_some() && avif.alpha_item_type != Some(FourCc::AV01) {
        return Err(invalid("alpha item type is not av01 in iinf box"));
    }
    if avif.alpha_item.as_ref().is_some_and(Vec::is_empty) {
        return Err(invalid("alpha AV1 item payload is empty"));
    }
    Ok(avif)
}

/// Decodes an AVIF still to straight-alpha RGBA8 under `limits`.
///
/// Validates container structure with pure-Rust `rune-avif-parse` before loading or invoking any
/// OS/runtime backend so malformed or derived-image containers fail fatally rather than falling
/// through to secondary decoders.
pub(super) fn decode_avif(
    bytes: &[u8],
    limits: ImageLimits,
    has_icc: bool,
) -> Result<DecodedAvif, ImageError> {
    let frame_size_limit = limits.avif_frame_size_limit().ok_or_else(too_large)?;
    let avif = parse_and_validate_avif(bytes)?;
    let container_nclx = avif.nclx().map(NclxColor::from_parsed);
    let seq_cicp = parse_av1_seq_hdr_color(&avif.primary_item)
        .or_else(|| avif.av1c.as_ref().and_then(|c| parse_av1_seq_hdr_color(&c.config_obus)));
    let cicp = resolve_cicp(container_nclx, seq_cicp);
    // Reject BT.2020 constant-luminance (H.273 matrix 10) before dispatching to any backend.
    if cicp.matrix_coefficients == 10 {
        return Err(invalid("unsupported BT.2020 constant-luminance matrix"));
    }

    #[cfg(target_vendor = "apple")]
    {
        let premultiplied_alpha = avif.premultiplied_alpha;
        let _ = (frame_size_limit, avif);
        let transform = if has_icc {
            None
        } else {
            match cicp.action() {
                ColorAction::Transform(tf) => Some(tf),
                ColorAction::SrgbFastPath | ColorAction::PreserveGamut(_) => None,
            }
        };
        let retag_raw_rgb =
            has_icc || transform.is_some() || cicp.is_preserved_srgb_transfer_wide_gamut();
        let mut decoded =
            apple::decode_avif(bytes, limits, premultiplied_alpha, retag_raw_rgb, transform)?;
        decoded.cicp = cicp;
        Ok(decoded)
    }

    #[cfg(all(unix, not(target_vendor = "apple")))]
    {
        let dav1d_err = match dav1d::decode_avif(avif, limits, frame_size_limit, has_icc) {
            Ok(decoded) => return Ok(decoded),
            Err(BackendError::Fatal(err)) => return Err(err),
            Err(BackendError::Unavailable(msg)) => msg,
        };
        match libheif::decode_avif(bytes, limits) {
            Ok(mut decoded) => {
                decoded.cicp = cicp;
                Ok(decoded)
            }
            Err(BackendError::Fatal(err)) => Err(err),
            Err(BackendError::Unavailable(heif_err)) => {
                Err(codec_unavailable(&format!("{dav1d_err}; {heif_err}")))
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        let dav1d_err = match dav1d::decode_avif(avif, limits, frame_size_limit, has_icc) {
            Ok(decoded) => return Ok(decoded),
            Err(BackendError::Fatal(err)) => return Err(err),
            Err(BackendError::Unavailable(msg)) => msg,
        };
        let heif_err = match libheif::decode_avif(bytes, limits) {
            Ok(mut decoded) => {
                decoded.cicp = cicp;
                return Ok(decoded);
            }
            Err(BackendError::Fatal(err)) => return Err(err),
            Err(BackendError::Unavailable(msg)) => msg,
        };
        match wic::decode_avif(bytes, limits) {
            Ok(mut decoded) => {
                decoded.cicp = cicp;
                Ok(decoded)
            }
            Err(BackendError::Fatal(err)) => Err(err),
            Err(BackendError::Unavailable(wic_err)) => Err(codec_unavailable(&format!(
                "{dav1d_err}; {heif_err}; {wic_err}"
            ))),
        }
    }

    #[cfg(not(any(target_vendor = "apple", unix, windows)))]
    {
        let _ = (bytes, has_icc, frame_size_limit, avif, cicp);
        Err(codec_unavailable(
            "no native AVIF decoder backend on this target",
        ))
    }
}

#[cfg(all(test, any(unix, windows), not(target_vendor = "apple")))]
pub(super) fn dav1d_available() -> bool {
    dav1d::is_available()
}

#[cfg(all(test, any(unix, windows), not(target_vendor = "apple")))]
pub(super) fn decode_av1_frame_with_limit(
    av1_bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let frame_size_limit = limits.avif_frame_size_limit().ok_or_else(too_large)?;
    match dav1d::decode_av1_frame_with_limit(av1_bytes, limits, frame_size_limit) {
        Ok(decoded) => Ok(decoded),
        Err(BackendError::Fatal(err)) => Err(err),
        Err(BackendError::Unavailable(msg)) => Err(codec_unavailable(&msg)),
    }
}
