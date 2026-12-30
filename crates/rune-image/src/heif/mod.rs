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
#[cfg(all(feature = "heif", target_vendor = "apple"))]
#[path = "apple.rs"]
mod seq_backend;
#[cfg(all(feature = "heif", any(unix, windows), not(target_vendor = "apple")))]
#[path = "sequence.rs"]
mod seq_backend;
#[cfg(all(feature = "heif", any(unix, windows)))]
mod codec;
pub(crate) mod guard;
mod thumb;
#[cfg(test)]
#[path = "sequence_tests.rs"]
mod sequence_tests;
#[cfg(test)]
#[path = "tests.rs"]
mod tests;
#[cfg(test)]
#[path = "thumb_tests.rs"]
mod thumb_tests;

#[cfg(all(feature = "heif", any(unix, windows)))]
#[cfg_attr(not(any(feature = "animated", test)), allow(unused_imports))]
pub(crate) use seq_backend::HeifFrames;

/// One decoded straight-alpha RGBA8 frame from an animated HEIF/HEIC sequence.
#[cfg(all(feature = "heif", any(unix, windows)))]
pub(crate) struct HeifSeqFrame {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
    #[cfg_attr(not(any(feature = "animated", test)), allow(dead_code))]
    pub(crate) delay_ms: f64,
}

/// Opened HEIF/HEIC sequence decoder and its validated canvas metadata.
#[cfg(all(feature = "heif", any(unix, windows)))]
pub(crate) struct OpenedHeifSequence {
    pub(crate) frames: HeifFrames,
    #[cfg_attr(not(any(feature = "animated", test)), allow(dead_code))]
    pub(crate) size: (u32, u32),
    pub(crate) gamut: ColorGamut,
    #[cfg_attr(not(any(feature = "animated", test)), allow(dead_code))]
    pub(crate) plays: Option<u32>,
}

#[cfg(test)]
pub(crate) use crate::header::bmff::{MAX_COMPATIBLE_BRANDS, is_heif};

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

/// Reports whether animated HEIF/HEIC image-sequence decoding is available in this build and
/// runtime environment.
///
/// Requires both the opt-in `heif` feature and the default-on `animated` feature on a supported
/// native target. On Apple platforms this probes `ImageIO` for `public.heics`; on non-Apple Unix
/// and Windows it probes system `libheif` for an HEVC decoder plugin plus the `libheif` 1.20+
/// sequence/track APIs, leaving [`heif_available`] intact for still HEIF support on older
/// `libheif` 1.17–1.19 hosts.
pub fn heif_sequences_available() -> bool {
    #[cfg(all(feature = "heif", feature = "animated", any(unix, windows)))]
    {
        seq_backend::sequences_available()
    }
    #[cfg(not(all(feature = "heif", feature = "animated", any(unix, windows))))]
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

/// Decoded HEIF/HEIC still image plus the primary image's post-transform `[width, height]`.
///
/// When a scaled or resized load selects an embedded `thmb` item, `width`/`height` describe the
/// decoded thumbnail while `primary_size` retains the upright primary dimensions for target sizing
/// and `preserve_intrinsic`.
#[derive(Debug)]
pub(crate) struct HeifStill {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
    pub(crate) gamut: ColorGamut,
    pub(crate) primary_size: [u32; 2],
}

/// Decodes a HEIF/HEIC still image to straight-alpha RGBA8 under `limits`, preferring the smallest
/// qualifying embedded `thmb` item when `target` requests a smaller size, preserving Display P3
/// when tagged, and converting other embedded RGB ICC profiles to sRGB.
#[cfg(all(feature = "heif", any(unix, windows)))]
pub(crate) fn rgba_for_resize(
    bytes: &[u8],
    limits: ImageLimits,
    target: Option<crate::mips::ResizeTarget>,
) -> Result<HeifStill, HeifError> {
    if crate::header::heif_seq::is_heif_sequence(bytes) {
        match decode_sequence_first_frame(bytes, limits) {
            Ok((width, height, rgba, gamut)) => {
                return Ok(HeifStill { width, height, rgba, gamut, primary_size: [width, height] });
            }
            Err(HeifError::CodecUnavailable(_))
                if crate::header::heif_seq::has_top_level_meta(bytes) => {}
            Err(err) => return Err(err),
        }
    }
    codec::decode_heif(bytes, limits, target)
}

/// Decodes a full-resolution HEIF/HEIC still image to straight-alpha RGBA8 under `limits`.
#[cfg(test)]
pub(crate) fn rgba_with_limits(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32, Vec<u8>, ColorGamut), HeifError> {
    rgba_for_resize(bytes, limits, None).map(|s| (s.width, s.height, s.rgba, s.gamut))
}

/// Decodes a HEIF/HEIC still into a [`crate::Decoded`] mip chain, downsampling to the target size
/// computed from the primary image and preserving primary `intrinsic` dimensions when requested.
pub(crate) fn decode_still_alive(
    bytes: &[u8],
    src_limits: ImageLimits,
    resize: Option<crate::mips::ResizeTarget>,
    limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> Option<Result<crate::Decoded, ImageError>> {
    let still = match rgba_for_resize(bytes, src_limits, resize) {
        Ok(v) => v,
        Err(e) => return Some(Err(e.into())),
    };
    finish_still_alive(still, resize, limits, alive)
}

fn finish_still_alive(
    still: HeifStill,
    resize: Option<crate::mips::ResizeTarget>,
    limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> Option<Result<crate::Decoded, ImageError>> {
    if !alive() {
        return None;
    }
    if let Some(target) = resize {
        let [pw, ph] = still.primary_size;
        let (nw, nh) = target.dimensions(pw, ph);
        if !limits.fits(nw, nh, 4) {
            return Some(Err(ImageError("image exceeds pixel budget".into())));
        }
        let (rw, rh, rgba) = match crate::mips::downsample_rgba_to_with_max_source_alive(
            still.width,
            still.height,
            still.rgba,
            nw,
            nh,
            limits.max_source_side(),
            alive,
        )? {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let intrinsic = target.preserve_intrinsic.then_some([pw as f32, ph as f32]);
        crate::mips::mip_chain_from_owned_alive(
            rw,
            rh,
            rgba,
            intrinsic,
            still.gamut,
            limits.mips(),
            alive,
        )
    } else {
        crate::mips::mip_chain_from_owned_alive(
            still.width,
            still.height,
            still.rgba,
            None,
            still.gamut,
            limits.mips(),
            alive,
        )
    }
}

/// Decodes frame 0 of a HEIF/HEIC image sequence as straight-alpha RGBA8 under `limits`.
#[cfg(all(feature = "heif", any(unix, windows)))]
pub(crate) fn decode_sequence_first_frame(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32, Vec<u8>, ColorGamut), HeifError> {
    let mut opened = HeifFrames::open_slice(bytes, limits.with_first_frame_only(true), false)?;
    match opened.frames.next_frame() {
        Some(Ok(frame)) => Ok((frame.width, frame.height, frame.rgba, opened.gamut)),
        Some(Err(err)) => Err(err),
        None => Err(HeifError::InvalidInput(
            "HEIF sequence contains no decodable frames".into(),
        )),
    }
}

/// Places a decoded straight-alpha RGBA8 frame onto a transparent `(canvas_w, canvas_h)` buffer at
/// `(0, 0)` when its dimensions differ from the sequence canvas, returning `rgba` unchanged when
/// they already match.
#[cfg(all(feature = "heif", any(unix, windows)))]
fn fit_to_canvas(
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    canvas_w: u32,
    canvas_h: u32,
    limits: ImageLimits,
) -> Result<Vec<u8>, HeifError> {
    if (width, height) == (canvas_w, canvas_h) {
        return Ok(rgba);
    }
    let (_, _, total_bytes) = checked_rgba_bytes_with(canvas_w, canvas_h, limits)?;
    let mut out = Vec::new();
    out.try_reserve_exact(total_bytes).map_err(|_| HeifError::OverBudget {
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

#[cfg(all(feature = "heif", not(any(unix, windows))))]
pub(crate) fn rgba_for_resize(
    _: &[u8],
    _: ImageLimits,
    _: Option<crate::mips::ResizeTarget>,
) -> Result<HeifStill, HeifError> {
    Err(HeifError::CodecUnavailable(
        "system libheif is not available on this target".into(),
    ))
}

#[cfg(not(feature = "heif"))]
pub(crate) fn rgba_for_resize(
    _: &[u8],
    _: ImageLimits,
    _: Option<crate::mips::ResizeTarget>,
) -> Result<HeifStill, HeifError> {
    Err(HeifError::FeatureDisabled)
}

/// Validates image dimensions and checked RGBA8 byte length against `limits` before decoding or
/// allocating pixel buffers.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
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
/// strided interleaved plane with `bpp` bytes per pixel, ensuring both `stride` and the span fit
/// within `isize::MAX` for safe pointer arithmetic.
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
    if stride > isize::MAX as usize {
        return Err(HeifError::InvalidInput("plane byte length overflow".into()));
    }
    let rows = usize::try_from(height)
        .ok()
        .filter(|&h| h > 0)
        .ok_or_else(|| HeifError::InvalidInput("image has zero height".into()))?;
    let plane_len = (rows - 1)
        .checked_mul(stride)
        .and_then(|n| n.checked_add(row_bytes))
        .filter(|&n| n <= isize::MAX as usize)
        .ok_or_else(|| HeifError::InvalidInput("plane byte length overflow".into()))?;
    Ok((row_bytes, plane_len))
}

/// Copies `height` active RGBA8 rows (each `width * 4` bytes) into a tightly packed straight-alpha
/// RGBA8 buffer under `limits`.
///
/// Callers supply each row slice individually so inter-row FFI stride padding is never sliced.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(crate) fn copy_rgba_rows<'a>(
    width: u32,
    height: u32,
    premultiplied: bool,
    limits: ImageLimits,
    mut row_at: impl FnMut(usize) -> &'a [u8],
) -> Result<Vec<u8>, HeifError> {
    let (w, h, total_bytes) = checked_rgba_bytes_with(width, height, limits)?;
    let row_bytes = (w as usize) * 4;
    let mut out = Vec::new();
    out.try_reserve_exact(total_bytes)
        .map_err(|_| HeifError::OverBudget { width: w, height: h })?;
    for row in 0..h as usize {
        let src_row = row_at(row);
        if src_row.len() < row_bytes {
            return Err(HeifError::InvalidInput("truncated RGBA plane row".into()));
        }
        let dst_start = out.len();
        out.extend_from_slice(&src_row[..row_bytes]);
        if premultiplied {
            unpremultiply_row(&mut out[dst_start..]);
        }
    }
    Ok(out)
}

/// Expands `height` active opaque RGB8 rows (each `width * 3` bytes) into a tightly packed RGBA8
/// buffer (`a = 255`) under `limits`.
///
/// Callers supply each row slice individually so inter-row FFI stride padding is never sliced.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(crate) fn copy_rgb_rows_to_rgba<'a>(
    width: u32,
    height: u32,
    limits: ImageLimits,
    mut row_at: impl FnMut(usize) -> &'a [u8],
) -> Result<Vec<u8>, HeifError> {
    let (w, h, total_bytes) = checked_rgba_bytes_with(width, height, limits)?;
    let row_bytes = (w as usize) * 3;
    let mut out = Vec::new();
    out.try_reserve_exact(total_bytes)
        .map_err(|_| HeifError::OverBudget { width: w, height: h })?;
    for row in 0..h as usize {
        let src_row = row_at(row);
        if src_row.len() < row_bytes {
            return Err(HeifError::InvalidInput("truncated RGB plane row".into()));
        }
        for rgb in src_row[..row_bytes].as_chunks::<3>().0 {
            out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
    }
    Ok(out)
}

/// Converts a single premultiplied RGBA8 row to straight-alpha RGBA8 in place.
#[cfg_attr(not(any(test, all(feature = "heif", any(unix, windows)))), allow(dead_code))]
pub(super) fn unpremultiply_row(row: &mut [u8]) {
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