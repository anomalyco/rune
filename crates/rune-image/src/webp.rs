#![forbid(unsafe_code)]
//! Lossless WebP (`VP8L`) encoding of in-memory straight-alpha RGBA8 pixels.

use crate::ImageError;

/// Maximum image width or height allowed by the lossless WebP (`VP8L`) bitstream format
/// (14-bit dimension minus one).
#[cfg(feature = "webp")]
const MAX_WEBP_LOSSLESS_SIDE: u32 = 16_384;

#[cfg(not(feature = "webp"))]
#[cold]
#[inline(never)]
fn needs_webp_feature() -> ImageError {
    ImageError("WebP encoding needs rune's `webp` feature".into())
}

/// Encodes in-memory straight-alpha sRGB RGBA8 pixels (`width * height * 4` bytes, rows top first)
/// into a lossless WebP (`VP8L`) image.
///
/// Validates dimensions and buffer length before invoking the encoder so malformed or oversized
/// inputs return [`ImageError`] instead of panicking:
/// - Rejects zero width or height.
/// - Rejects buffers whose byte length does not equal `width * height * 4` (checked for overflow).
/// - Rejects dimensions exceeding WebP lossless's 16,384 px-per-side limit.
/// - Rejects RGBA buffers exceeding Rune's 256 MiB allocation budget.
/// - Returns an [`ImageError`] naming `` `webp` `` when the `webp` Cargo feature is disabled.
pub fn encode_webp_lossless(
    width: u32,
    height: u32,
    rgba: &[u8],
) -> Result<Vec<u8>, ImageError> {
    #[cfg(not(feature = "webp"))]
    {
        let _ = (width, height, rgba);
        Err(needs_webp_feature())
    }
    #[cfg(feature = "webp")]
    {
        if width == 0 || height == 0 {
            return Err(ImageError("WebP image dimensions must be non-zero".into()));
        }
        let expected = usize::try_from(width)
            .ok()
            .and_then(|w| usize::try_from(height).ok().and_then(|h| w.checked_mul(h)?.checked_mul(4)));
        if expected != Some(rgba.len()) {
            return Err(ImageError(
                "RGBA buffer length does not match width * height * 4".into(),
            ));
        }
        if width > MAX_WEBP_LOSSLESS_SIDE || height > MAX_WEBP_LOSSLESS_SIDE {
            return Err(ImageError(
                "WebP lossless dimensions exceed 16384 pixels a side".into(),
            ));
        }
        if (rgba.len() as u64) > crate::MAX_ALLOC {
            return Err(ImageError(
                "WebP image exceeds maximum allocation budget".into(),
            ));
        }

        let mut out = Vec::new();
        ::image::codecs::webp::WebPEncoder::new_lossless(&mut out)
            .encode(rgba, width, height, ::image::ExtendedColorType::Rgba8)
            .map_err(|e| ImageError(format!("WebP encode failed: {e}")))?;
        Ok(out)
    }
}

#[cfg(test)]
#[path = "webp_tests.rs"]
mod tests;
