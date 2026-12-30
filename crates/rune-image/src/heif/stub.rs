//! Lightweight fallback `heif` module compiled when `runtime` is off, the opt-in `heif` feature is
//! disabled, or the target lacks runtime `libheif` loading (such as `wasm32`).
//!
//! Preserves the public [`HeifError`], [`heif_available`], and [`heif_release`] API while skipping
//! `heif/mod.rs` and `heif/codec.rs`. When `avif` is enabled on non-Apple, non-32-bit-ARM Unix or
//! Windows, mounts the shared `abi` and `guard` submodules so AVIF's `libheif` fallback remains
//! available without enabling HEVC/HEIF reporting.
#![deny(unsafe_code)]

use std::fmt;

use crate::ImageError;

#[cfg(all(
    feature = "avif",
    any(unix, windows),
    not(any(target_vendor = "apple", target_arch = "arm"))
))]
#[path = "abi.rs"]
pub(crate) mod abi;
#[cfg(all(
    feature = "avif",
    any(unix, windows),
    not(any(target_vendor = "apple", target_arch = "arm"))
))]
#[path = "guard.rs"]
pub(crate) mod guard;

/// Structured error returned by the HEIF/HEIC still decoder.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HeifError {
    /// `rune-image` was compiled without the opt-in `heif` Cargo feature.
    FeatureDisabled,
    /// System `libheif` could not be loaded at runtime or is unavailable on this target.
    CodecUnavailable(String),
    /// Image dimensions or decoded RGBA8 buffer bytes exceed the active [`ImageLimits`](crate::ImageLimits).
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
            Self::OverBudget {
                width: 0,
                height: 0,
            } => f.write_str("HEIF/HEIC image exceeds pixel budget"),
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

/// Reports whether native HEIF/HEIC decoding (including an HEVC decoder in system `libheif`)
/// is available in this build and runtime environment.
#[inline]
pub fn heif_available() -> bool {
    false
}

/// Reports whether animated HEIF/HEIC image-sequence decoding is available in this build and
/// runtime environment.
#[inline]
pub fn heif_sequences_available() -> bool {
    false
}

/// Attempts to unload runtime-loaded system `libheif` when no HEIF decode is currently in flight.
#[inline]
pub fn heif_release() -> bool {
    false
}

/// Decode target mirrored from `heif/thumb.rs` when HEIF decoding is inactive.
#[cfg(feature = "runtime")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum ThumbnailTarget {
    Resize(crate::mips::ResizeTarget),
    Cover(u32),
}

/// Decoded HEIF pixel container mirrored from `heif/mod.rs` when HEIF decoding is inactive.
#[cfg(feature = "runtime")]
#[allow(dead_code)]
pub(crate) struct DecodedHeif {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
    pub(crate) gamut: crate::ColorGamut,
    pub(crate) primary_size: (u32, u32),
}

/// Returns the feature-disabled or target-unavailable error when HEIF/HEIC decoding is inactive.
#[cfg(feature = "runtime")]
#[cold]
#[inline(never)]
pub(crate) fn rgba_for_target_with_limits(
    _: &[u8],
    _: Option<ThumbnailTarget>,
    _: crate::ImageLimits,
) -> Result<DecodedHeif, HeifError> {
    #[cfg(feature = "heif")]
    {
        Err(HeifError::CodecUnavailable(
            "system libheif is not available on this target".into(),
        ))
    }
    #[cfg(not(feature = "heif"))]
    {
        Err(HeifError::FeatureDisabled)
    }
}
