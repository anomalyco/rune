#![forbid(unsafe_code)]
//! Lossless PNG encoding of in-memory straight-alpha sRGB RGBA8 pixels.
//!
//! Encodes straight-alpha sRGB RGBA8 buffers directly via the `png` crate without needing an
//! [`crate::ImageCache`], tagging output streams with an `sRGB` (Perceptual) chunk so straight
//! alpha — including non-zero RGB channels under `alpha == 0` — round-trips bit-exactly across
//! native and `wasm32` targets.

use crate::ImageError;

/// Maximum image width or height allowed by the PNG `IHDR` 31-bit unsigned dimension field
/// (`2^31 - 1`, `i32::MAX`).
#[cfg(feature = "png")]
const MAX_PNG_SIDE: u32 = i32::MAX as u32;

#[cfg(not(feature = "png"))]
#[cold]
#[inline(never)]
fn needs_png_feature() -> ImageError {
    ImageError("PNG encoding needs rune's `png` feature".into())
}

/// Validates dimensions, byte length, and allocation budget for an RGBA8 PNG input buffer.
///
/// Computes `width * height * 4` in `u64` before checking `usize` conversion so 32-bit
/// (`wasm32`) and 64-bit targets enforce identical limits without overflow:
/// 1. Rejects zero width or height.
/// 2. Rejects widths or heights exceeding PNG's `IHDR` 31-bit limit (`i32::MAX as u32`).
/// 3. Verifies `width * height * 4` fits in `usize` and equals `byte_len`.
/// 4. Enforces `expected_u64 <= crate::MAX_ALLOC` (`256 MiB`).
#[cfg(feature = "png")]
pub(crate) fn validate_png_rgba8_dims(
    width: u32,
    height: u32,
    byte_len: usize,
) -> Result<(), ImageError> {
    if width == 0 || height == 0 {
        return Err(ImageError("PNG image dimensions must be non-zero".into()));
    }
    if width > MAX_PNG_SIDE || height > MAX_PNG_SIDE {
        return Err(ImageError(
            "PNG dimensions exceed 2147483647 pixels a side".into(),
        ));
    }
    let expected_u64 = u64::from(width)
        .checked_mul(u64::from(height))
        .and_then(|px| px.checked_mul(4));
    let Some(expected_bytes) = expected_u64.filter(|&n| usize::try_from(n).ok() == Some(byte_len))
    else {
        return Err(ImageError(
            "RGBA buffer length does not match width * height * 4".into(),
        ));
    };
    if expected_bytes > crate::MAX_ALLOC {
        return Err(ImageError(
            "PNG image exceeds maximum 256 MiB input allocation budget".into(),
        ));
    }
    Ok(())
}

/// Encodes in-memory straight-alpha sRGB RGBA8 pixels (`width * height * 4` bytes, rows top first)
/// into a lossless PNG image tagged with an `sRGB` (Perceptual) chunk.
///
/// Validates dimensions and buffer length before invoking the encoder so malformed or oversized
/// inputs return [`ImageError`] instead of panicking:
/// - Rejects zero width or height.
/// - Rejects dimensions exceeding PNG's `IHDR` 31-bit limit (`i32::MAX as u32`, `2,147,483,647`
///   pixels a side).
/// - Rejects buffers whose byte length does not equal `width * height * 4` (checked for overflow
///   in `u64` before converting to `usize`).
/// - Rejects RGBA buffers exceeding `256 MiB` (`8192 × 8192` RGBA8 pixels; `MAX_ALLOC`).
/// - Returns an [`ImageError`] naming `` `png` `` when the `png` Cargo feature is disabled.
#[cfg_attr(not(feature = "png"), cold, inline(never))]
pub fn encode_png_rgba8(
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<Vec<u8>, ImageError> {
    #[cfg(not(feature = "png"))]
    {
        let _ = (width, height, rgba);
        Err(needs_png_feature())
    }
    #[cfg(feature = "png")]
    {
        validate_png_rgba8_dims(width, height, rgba.len())?;

        let mut out = Vec::new();
        let mut enc = png::Encoder::new(&mut out, width, height);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
        let mut writer = enc
            .write_header()
            .map_err(|e| ImageError(format!("PNG encode failed: {e}")))?;
        writer
            .write_image_data(rgba)
            .map_err(|e| ImageError(format!("PNG encode failed: {e}")))?;
        writer
            .finish()
            .map_err(|e| ImageError(format!("PNG encode failed: {e}")))?;
        Ok(out)
    }
}

#[cfg(test)]
#[path = "png_encode_tests.rs"]
mod tests;
