//! Opt-in WebM `V_VP9` (including `AlphaMode = 1` / `BlockAdditions` alpha) decoding (`webm`
//! feature) through a pure-Rust EBML demuxer and runtime-loaded `libvpx` (`libvpx.so.*` /
//! `libvpx.dylib` / `vpx.dll`).
//!
//! Designed for silent looping transparent video stickers and inline custom emoji: audio tracks are
//! ignored, frames decode to straight-alpha RGBA8 under [`ImageLimits`], and multi-frame clips plug
//! directly into `rune-image`'s animated pipeline (`ImageCache`, `Image::pixels`,
//! `AnimationControl`, and `StreamMotion`).
#![deny(unsafe_code)]

use std::fmt;

use crate::{ColorGamut, ImageError, ImageLimits};

#[cfg(all(feature = "webm", any(unix, windows)))]
mod abi;
#[cfg(all(feature = "webm", any(unix, windows)))]
mod codec;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod demux;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) mod yuv;
#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[path = "tests.rs"]
mod tests;

#[cfg(all(feature = "webm", any(unix, windows)))]
#[cfg_attr(not(any(feature = "animated", test)), allow(unused_imports))]
pub(crate) use codec::WebmFrames;

/// One decoded straight-alpha RGBA8 frame from a WebM `V_VP9` clip.
#[cfg(all(feature = "webm", any(unix, windows)))]
pub(crate) struct WebmSeqFrame {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
    #[cfg_attr(not(any(feature = "animated", test)), allow(dead_code))]
    pub(crate) delay_ms: f64,
}

/// Opened WebM `V_VP9` sequence decoder and its validated canvas metadata.
#[cfg(all(feature = "webm", any(unix, windows)))]
pub(crate) struct OpenedWebmSequence {
    pub(crate) frames: WebmFrames,
    #[cfg_attr(not(any(feature = "animated", test)), allow(dead_code))]
    pub(crate) size: (u32, u32),
    pub(crate) gamut: ColorGamut,
    #[cfg_attr(not(any(feature = "animated", test)), allow(dead_code))]
    pub(crate) plays: Option<u32>,
}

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
    /// [`ImageLimits`].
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
///
/// Always returns `false` when `rune-image` is built without the opt-in `webm` feature or on
/// targets without runtime `libvpx` loading (such as `wasm32`). When `webm` is enabled on Unix or
/// Windows, the first call probes `libvpx` for `vpx_codec_vp9_dx` with decoder ABI version 12
/// (`libvpx` 1.8+) and caches the result in an atomic flag so subsequent calls perform a single
/// atomic load without re-opening `libvpx`, even after [`webm_release`].
pub fn webm_available() -> bool {
    #[cfg(all(feature = "webm", any(unix, windows)))]
    {
        abi::vp9_decoder_available()
    }
    #[cfg(not(all(feature = "webm", any(unix, windows))))]
    {
        false
    }
}

/// Attempts to unload runtime-loaded `libvpx` when no WebM VP9 decoder is currently alive.
///
/// Non-blocking: returns `true` if `libvpx` was loaded and has been unloaded (`dlclose` /
/// `FreeLibrary`), or `false` if `webm` is disabled, `libvpx` is not loaded, or an active decode
/// still holds the library. A subsequent WebM decode reloads `libvpx` transparently, while
/// [`webm_available`] keeps its cached probe result without reloading the library.
pub fn webm_release() -> bool {
    #[cfg(all(feature = "webm", any(unix, windows)))]
    {
        abi::release()
    }
    #[cfg(not(all(feature = "webm", any(unix, windows))))]
    {
        false
    }
}

/// Decodes the first visible frame of a WebM `V_VP9` clip as straight-alpha RGBA8 under `limits`.
#[cfg(all(feature = "webm", any(unix, windows)))]
pub(crate) fn rgba_with_limits(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32, Vec<u8>, ColorGamut), WebmError> {
    let mut opened = WebmFrames::open_slice(bytes, limits.with_first_frame_only(true), false)?;
    match opened.frames.next_frame() {
        Some(Ok(frame)) => Ok((frame.width, frame.height, frame.rgba, opened.gamut)),
        Some(Err(err)) => Err(err),
        None => Err(WebmError::InvalidInput(
            "WebM clip contains no decodable frames".into(),
        )),
    }
}

#[cfg(all(feature = "webm", not(any(unix, windows))))]
#[allow(dead_code)]
pub(crate) fn rgba_with_limits(
    _: &[u8],
    _: ImageLimits,
) -> Result<(u32, u32, Vec<u8>, ColorGamut), WebmError> {
    Err(WebmError::CodecUnavailable(
        "runtime libvpx is not available on this target".into(),
    ))
}

#[cfg(not(feature = "webm"))]
#[allow(dead_code)]
pub(crate) fn rgba_with_limits(
    _: &[u8],
    _: ImageLimits,
) -> Result<(u32, u32, Vec<u8>, ColorGamut), WebmError> {
    Err(WebmError::FeatureDisabled)
}

/// Validates frame dimensions and checked RGBA8 byte length against `limits` before decoding or
/// allocating pixel buffers.
#[cfg_attr(not(any(test, all(feature = "webm", any(unix, windows)))), allow(dead_code))]
pub(crate) fn checked_rgba_bytes_with(
    width: u32,
    height: u32,
    limits: ImageLimits,
) -> Result<(u32, u32, usize), WebmError> {
    if width == 0 || height == 0 {
        return Err(WebmError::InvalidInput("frame has zero dimension".into()));
    }
    if width > limits.max_side() || height > limits.max_side() {
        return Err(WebmError::OverBudget { width, height });
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .filter(|&n| n <= limits.max_pixels())
        .ok_or(WebmError::OverBudget { width, height })?;
    let bytes = pixels
        .checked_mul(4)
        .filter(|&n| n <= limits.max_alloc())
        .and_then(|n| usize::try_from(n).ok())
        .ok_or(WebmError::OverBudget { width, height })?;
    Ok((width, height, bytes))
}

/// Computes the exact minimum readable byte span `(height - 1) * stride + row_bytes` for a
/// strided plane with `bytes_per_sample` bytes per sample, ensuring both `stride` and the span fit
/// within `isize::MAX` for safe pointer arithmetic.
#[cfg_attr(not(any(test, all(feature = "webm", any(unix, windows)))), allow(dead_code))]
pub(crate) fn checked_plane_len(
    width: u32,
    height: u32,
    stride: usize,
    bytes_per_sample: usize,
) -> Result<(usize, usize), WebmError> {
    let row_bytes = usize::try_from(width)
        .ok()
        .and_then(|w| w.checked_mul(bytes_per_sample))
        .ok_or_else(|| WebmError::InvalidInput("plane row byte count overflow".into()))?;
    if stride < row_bytes {
        return Err(WebmError::InvalidInput(
            "plane stride smaller than row width".into(),
        ));
    }
    if stride > isize::MAX as usize {
        return Err(WebmError::InvalidInput("plane byte length overflow".into()));
    }
    let rows = usize::try_from(height)
        .ok()
        .filter(|&h| h > 0)
        .ok_or_else(|| WebmError::InvalidInput("plane has zero height".into()))?;
    let plane_len = (rows - 1)
        .checked_mul(stride)
        .and_then(|n| n.checked_add(row_bytes))
        .filter(|&n| n <= isize::MAX as usize)
        .ok_or_else(|| WebmError::InvalidInput("plane byte length overflow".into()))?;
    Ok((row_bytes, plane_len))
}

/// Places a decoded straight-alpha RGBA8 frame onto a transparent `(canvas_w, canvas_h)` buffer at
/// `(0, 0)` when its dimensions differ from the track's declared canvas, returning `rgba` unchanged
/// when they already match.
#[cfg(all(feature = "webm", any(unix, windows)))]
fn fit_to_canvas(
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    canvas_w: u32,
    canvas_h: u32,
    limits: ImageLimits,
) -> Result<Vec<u8>, WebmError> {
    if (width, height) == (canvas_w, canvas_h) {
        return Ok(rgba);
    }
    let (_, _, total_bytes) = checked_rgba_bytes_with(canvas_w, canvas_h, limits)?;
    let mut out = Vec::new();
    out.try_reserve_exact(total_bytes)
        .map_err(|_| WebmError::OverBudget {
            width: canvas_w,
            height: canvas_h,
        })?;
    out.resize(total_bytes, 0);
    let copy_w = (width.min(canvas_w) as usize) * 4;
    let copy_h = height.min(canvas_h) as usize;
    let src_stride = (width as usize) * 4;
    let dst_stride = (canvas_w as usize) * 4;
    for row in 0..copy_h {
        let src = &rgba[row * src_stride..row * src_stride + copy_w];
        out[row * dst_stride..row * dst_stride + copy_w].copy_from_slice(src);
    }
    Ok(out)
}
