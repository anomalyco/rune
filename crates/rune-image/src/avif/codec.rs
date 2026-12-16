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

use super::limits::too_large;
use crate::{ImageError, ImageLimits};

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
#[cfg(target_os = "windows")]
mod wic;

/// Prefix shared by all graceful codec-unavailable errors returned when no OS/runtime AVIF
/// decoder is present (mirrors `HeifError::CodecUnavailable`).
#[cfg_attr(not(test), allow(dead_code))]
pub(super) const CODEC_UNAVAILABLE_PREFIX: &str = "AVIF codec unavailable: ";

/// Decoded straight-alpha RGBA8 AVIF frame plus flags indicating whether the backend already
/// applied embedded ICC colour conversion or container `irot`/`imir` orientation.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct DecodedAvif {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) pixels: Vec<u8>,
    pub(super) icc_applied: bool,
    pub(super) orientation_applied: bool,
}

#[cfg(all(any(unix, windows), not(target_vendor = "apple")))]
enum BackendError {
    Unavailable(String),
    Fatal(ImageError),
}

#[cold]
#[inline(never)]
#[cfg_attr(not(any(target_vendor = "apple", unix, windows)), allow(dead_code))]
fn invalid(msg: &str) -> ImageError {
    ImageError(format!("AVIF: {msg}"))
}

#[cold]
#[inline(never)]
#[cfg_attr(
    not(all(any(unix, windows), not(target_vendor = "apple"))),
    allow(dead_code)
)]
fn avif_err(e: &dyn std::fmt::Display) -> ImageError {
    ImageError(format!("AVIF: {e}"))
}

#[cold]
#[inline(never)]
fn codec_unavailable(msg: &str) -> ImageError {
    ImageError(format!("{CODEC_UNAVAILABLE_PREFIX}{msg}"))
}

/// Decodes an AVIF still to straight-alpha RGBA8 under `limits`.
pub(super) fn decode_avif(
    bytes: &[u8],
    limits: ImageLimits,
    has_icc: bool,
) -> Result<DecodedAvif, ImageError> {
    let frame_size_limit = limits.avif_frame_size_limit().ok_or_else(too_large)?;

    #[cfg(target_vendor = "apple")]
    {
        let _ = frame_size_limit;
        apple::decode_avif(bytes, limits, has_icc)
    }

    #[cfg(all(unix, not(target_vendor = "apple")))]
    {
        let _ = has_icc;
        let dav1d_err = match dav1d::decode_avif(bytes, limits, frame_size_limit) {
            Ok(decoded) => return Ok(decoded),
            Err(BackendError::Fatal(err)) => return Err(err),
            Err(BackendError::Unavailable(msg)) => msg,
        };
        match libheif::decode_avif(bytes, limits) {
            Ok(decoded) => Ok(decoded),
            Err(BackendError::Fatal(err)) => Err(err),
            Err(BackendError::Unavailable(heif_err)) => {
                Err(codec_unavailable(&format!("{dav1d_err}; {heif_err}")))
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        let _ = has_icc;
        let dav1d_err = match dav1d::decode_avif(bytes, limits, frame_size_limit) {
            Ok(decoded) => return Ok(decoded),
            Err(BackendError::Fatal(err)) => return Err(err),
            Err(BackendError::Unavailable(msg)) => msg,
        };
        let heif_err = match libheif::decode_avif(bytes, limits) {
            Ok(decoded) => return Ok(decoded),
            Err(BackendError::Fatal(err)) => return Err(err),
            Err(BackendError::Unavailable(msg)) => msg,
        };
        match wic::decode_avif(bytes, limits) {
            Ok(decoded) => Ok(decoded),
            Err(BackendError::Fatal(err)) => Err(err),
            Err(BackendError::Unavailable(wic_err)) => Err(codec_unavailable(&format!(
                "{dav1d_err}; {heif_err}; {wic_err}"
            ))),
        }
    }

    #[cfg(not(any(target_vendor = "apple", unix, windows)))]
    {
        let _ = (bytes, has_icc, frame_size_limit);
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
