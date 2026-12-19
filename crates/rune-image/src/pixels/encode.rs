#![forbid(unsafe_code)]
//! Synchronous and asynchronous PNG encoding on [`Pixels`].

use std::sync::Arc;

use super::{FrameData, Pixels, rgba_byte_len, straight_srgb_cow};
use crate::{ColorGamut, ImageError};

#[cold]
#[inline(never)]
fn empty_pixels_error() -> ImageError {
    ImageError("cannot encode empty pixels as PNG".into())
}

impl Pixels {
    /// Encodes the current pixels synchronously as a lossless straight-alpha sRGB RGBA8 PNG
    /// (tagged with a Perceptual `sRGB` chunk) via [`crate::encode_png_rgba8`].
    ///
    /// Straight-alpha sRGB frames (such as those returned by `Tx::capture_subtree` or
    /// `Tx::capture_subtree_with`) borrow their backing buffer directly without copying. Wide-gamut
    /// frames (`DisplayP3`, `Bt2020`) are converted to clamped sRGB, and decoded mip-backed frames
    /// fall back to [`Pixels::to_rgba`]-equivalent conversion. The internal frame lock is released
    /// before encoding begins.
    ///
    /// Returns [`ImageError`] when the handle is empty, its GPU-only CPU bytes were already
    /// released, dimensions exceed the 256 MiB encoding budget, or the `png` Cargo feature is
    /// disabled.
    ///
    /// ```no_run
    /// use rune_image::Pixels;
    ///
    /// let pixels = Pixels::from_rgba(1, 1, vec![255, 0, 0, 255]);
    /// let png = pixels.to_png().expect("encode 1x1 PNG");
    /// assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    /// ```
    pub fn to_png(&self) -> Result<Vec<u8>, ImageError> {
        if !rune_core::render_used::image_used() {
            return Err(empty_pixels_error());
        }
        let (width, height, data) = {
            let frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            (frame.width, frame.height, frame.data.clone())
        };
        match data {
            FrameData::Empty | FrameData::RgbaGpuOnly { bytes: None, .. } => {
                Err(empty_pixels_error())
            }
            FrameData::Mips(decoded) => match crate::readback::decoded_to_rgba(&decoded) {
                Some((w, h, rgba)) => crate::encode_png_rgba8(w, h, &rgba),
                None => Err(empty_pixels_error()),
            },
            FrameData::GpuOnly { decoded, .. } => {
                match decoded.as_deref().and_then(crate::readback::decoded_to_rgba) {
                    Some((w, h, rgba)) => crate::encode_png_rgba8(w, h, &rgba),
                    None => Err(empty_pixels_error()),
                }
            }
            raw @ (FrameData::Rgba(..)
            | FrameData::SharedRgba(..)
            | FrameData::RgbaGpuOnly { bytes: Some(_), .. }) => {
                if width == 0 || height == 0 {
                    return Err(empty_pixels_error());
                }
                let Some(slice) = raw.slice(0, 0, width, height) else {
                    return Err(empty_pixels_error());
                };
                let srgb = straight_srgb_cow(slice, raw.gamut());
                crate::encode_png_rgba8(width, height, &srgb)
            }
        }
    }

    /// Encodes the current pixels asynchronously as a PNG off the UI thread by delegating to
    /// [`crate::to_png`].
    ///
    /// Shared straight-alpha sRGB frames (`Pixels::from_shared` / `Pixels::set_shared`) reuse their
    /// `Arc<[u8]>` without copying; other straight-alpha and mip-backed frames snapshot or convert
    /// to straight-alpha sRGB RGBA8 before handing bytes to [`crate::to_png`]. The internal frame
    /// lock is released before awaiting. On browser `wasm32` builds with `web-browser`, encoding
    /// uses the browser canvas API even when the Rust `png` feature is disabled.
    ///
    /// ```no_run
    /// # async fn _encode() {
    /// use rune_image::Pixels;
    ///
    /// let pixels = Pixels::from_rgba(1, 1, vec![0, 128, 255, 255]);
    /// let png = pixels.to_png_async().await.expect("encode 1x1 PNG");
    /// assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    /// # }
    /// ```
    pub async fn to_png_async(&self) -> Result<Vec<u8>, ImageError> {
        let (width, height, rgba) = self.snapshot_straight_srgb_arc()?;
        crate::to_png(width, height, rgba).await
    }

    fn snapshot_straight_srgb_arc(&self) -> Result<(u32, u32, Arc<[u8]>), ImageError> {
        if !rune_core::render_used::image_used() {
            return Err(empty_pixels_error());
        }
        let (width, height, data) = {
            let frame = self.inner.frame.lock().unwrap_or_else(|e| e.into_inner());
            (frame.width, frame.height, frame.data.clone())
        };
        match data {
            FrameData::Empty | FrameData::RgbaGpuOnly { bytes: None, .. } => {
                Err(empty_pixels_error())
            }
            FrameData::SharedRgba(rgba, ColorGamut::Srgb)
                if width > 0 && height > 0 && rgba_byte_len(width, height) == Some(rgba.len()) =>
            {
                Ok((width, height, Arc::clone(&rgba.data)))
            }
            FrameData::Rgba(rgba, gamut)
                if width > 0 && height > 0 && rgba_byte_len(width, height) == Some(rgba.len()) =>
            {
                Ok((width, height, straight_srgb_cow(&rgba, gamut).into_owned().into()))
            }
            FrameData::SharedRgba(rgba, gamut)
                if width > 0 && height > 0 && rgba_byte_len(width, height) == Some(rgba.len()) =>
            {
                Ok((width, height, straight_srgb_cow(&rgba, gamut).into_owned().into()))
            }
            FrameData::RgbaGpuOnly { bytes: Some(rgba), gamut, .. }
                if width > 0 && height > 0 && rgba_byte_len(width, height) == Some(rgba.as_slice().len()) =>
            {
                Ok((width, height, straight_srgb_cow(rgba.as_slice(), gamut).into_owned().into()))
            }
            FrameData::Rgba(..)
            | FrameData::SharedRgba(..)
            | FrameData::RgbaGpuOnly { bytes: Some(_), .. } => Err(empty_pixels_error()),
            FrameData::Mips(decoded) => crate::readback::decoded_to_rgba(&decoded)
                .map(|(w, h, rgba)| (w, h, rgba.into()))
                .ok_or_else(empty_pixels_error),
            FrameData::GpuOnly { decoded, .. } => decoded
                .as_deref()
                .and_then(crate::readback::decoded_to_rgba)
                .map(|(w, h, rgba)| (w, h, rgba.into()))
                .ok_or_else(empty_pixels_error),
        }
    }
}

#[cfg(test)]
#[path = "encode_tests.rs"]
mod tests;
