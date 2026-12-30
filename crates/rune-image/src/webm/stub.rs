//! Lightweight fallback `webm` module compiled when `runtime` is off, the opt-in `webm` feature is
//! disabled, or the target lacks runtime `libvpx` loading (such as `wasm32`).
//!
//! Preserves the public [`WebmError`], [`webm_available`], and [`webm_release`] API with zero
//! decoder or demuxer code.
#![deny(unsafe_code)]

use std::fmt;

use crate::ImageError;

/// Structured error returned by the WebM `V_VP9` decoder.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum WebmError {
    /// `rune-image` was compiled without the opt-in `webm` Cargo feature.
    FeatureDisabled,
    /// Runtime `libvpx` could not be loaded, had an incompatible decoder ABI, or is unavailable on
    /// this target.
    CodecUnavailable(String),
    /// Frame dimensions, encoded payload size, or decoded RGBA8 buffer bytes exceed the active
    /// [`ImageLimits`](crate::ImageLimits).
    OverBudget {
        /// Width in pixels that exceeded the budget (or `0` for a payload/sequence-level limit).
        width: u32,
        /// Height in pixels that exceeded the budget (or `0` for a payload/sequence-level limit).
        height: u32,
    },
    /// Truncated, malformed, or unsupported WebM container or track metadata.
    InvalidInput(String),
    /// Runtime `libvpx` reported a VP9 bitstream decoding failure.
    DecodeFailed(String),
}

impl fmt::Display for WebmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FeatureDisabled => f.write_str("WebM VP9 clips need rune's `webm` feature"),
            Self::CodecUnavailable(msg) => write!(f, "WebM VP9 codec unavailable: {msg}"),
            Self::OverBudget {
                width: 0,
                height: 0,
            } => f.write_str("WebM VP9 clip exceeds budget"),
            Self::OverBudget { width, height } => {
                write!(f, "WebM VP9 frame {width}×{height} exceeds pixel budget")
            }
            Self::InvalidInput(msg) => write!(f, "WebM: {msg}"),
            Self::DecodeFailed(msg) => write!(f, "WebM VP9 decode failed: {msg}"),
        }
    }
}

impl std::error::Error for WebmError {}

impl From<WebmError> for ImageError {
    fn from(err: WebmError) -> Self {
        ImageError(err.to_string())
    }
}

/// Reports whether native WebM `V_VP9` (including alpha) decoding via runtime-loaded `libvpx` is
/// available in this build and runtime environment.
#[inline]
pub fn webm_available() -> bool {
    false
}

/// Attempts to unload runtime-loaded `libvpx` when no WebM VP9 decoder is currently alive.
#[inline]
pub fn webm_release() -> bool {
    false
}

/// Returns the feature-disabled or target-unavailable error when WebM VP9 decoding is inactive.
#[cfg(all(feature = "runtime", not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[cold]
#[inline(never)]
pub(crate) fn rgba_with_limits(
    _: &[u8],
    _: crate::ImageLimits,
) -> Result<(u32, u32, Vec<u8>, crate::ColorGamut), WebmError> {
    #[cfg(feature = "webm")]
    {
        Err(WebmError::CodecUnavailable(
            "runtime libvpx is not available on this target".into(),
        ))
    }
    #[cfg(not(feature = "webm"))]
    {
        Err(WebmError::FeatureDisabled)
    }
}
