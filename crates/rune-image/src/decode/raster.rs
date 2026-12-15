//! Still raster image decoding directly through format codecs (`png`, `zune-jpeg`, `image-webp`,
//! `gif`, pure-Rust `bmp`/`ico`, plus opt-in `image/exr`), disabled-codec error reporting, and
//! single-format PNG decode helpers.

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(feature = "gif", feature = "bmp", feature = "ico", feature = "exr")
))]
use crate::mips;
use crate::mips::ResizeTarget;
use crate::{ColorGamut, ImageError, ImageLimits};

use super::DecodedRgba;
#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(feature = "gif", feature = "bmp", feature = "ico", feature = "exr")
))]
use super::over_budget;

#[cfg(feature = "png")]
pub use super::png::{png_rgba_bytes, png_rgba_bytes_srgb, png_rgba8};

/// Decoded still raster pixels in straight-alpha RGBA8 together with colour gamut and optional
/// preserved oriented source `intrinsic` size (populated by `load_resized` / `file_resized`).
pub(crate) struct StillRaster {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
    pub(crate) gamut: ColorGamut,
    pub(crate) intrinsic: Option<[f32; 2]>,
}

impl StillRaster {
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn into_rgba(self) -> DecodedRgba {
        (self.width, self.height, self.rgba, self.gamut)
    }
}

#[allow(dead_code)]
#[inline]
pub(crate) const fn swaps_axes(o: super::orient::Orientation) -> bool {
    matches!(
        o,
        super::orient::Orientation::Rotate90
            | super::orient::Orientation::Rotate270
            | super::orient::Orientation::Rotate90FlipH
            | super::orient::Orientation::Rotate270FlipH
    )
}

#[allow(dead_code)]
#[inline]
pub(crate) fn oriented_intrinsic(
    dw: u32,
    dh: u32,
    o: super::orient::Orientation,
    resize: Option<ResizeTarget>,
) -> Option<[f32; 2]> {
    if resize.is_some_and(|r| r.preserve_intrinsic) {
        Some(if swaps_axes(o) { [dh as f32, dw as f32] } else { [dw as f32, dh as f32] })
    } else {
        None
    }
}

/// Straight-alpha RGBA8 pixel buffer returned by [`png_rgba8`] without exposing `image::RgbaImage`.
///
/// Mirrors the subset of `image::RgbaImage` methods used across Rune crates (`dimensions`, `width`,
/// `height`, `as_raw`, `into_raw`, `get_pixel`, `pixels`, `pixels_mut`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RgbaImage {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

/// Single RGBA pixel wrapper matching `image::Rgba<u8>`'s tuple field `.0` and indexing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RgbaPixel(pub [u8; 4]);

impl std::ops::Index<usize> for RgbaPixel {
    type Output = u8;
    #[inline]
    fn index(&self, index: usize) -> &u8 {
        &self.0[index]
    }
}

impl RgbaImage {
    #[inline]
    #[allow(dead_code)]
    pub(crate) fn new(width: u32, height: u32, data: Vec<u8>) -> Self {
        Self { width, height, data }
    }

    #[inline]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    #[inline]
    pub fn as_raw(&self) -> &[u8] {
        &self.data
    }

    #[inline]
    pub fn into_raw(self) -> Vec<u8> {
        self.data
    }

    #[inline]
    pub fn get_pixel(&self, x: u32, y: u32) -> RgbaPixel {
        let off = ((y as usize) * (self.width as usize) + (x as usize)) * 4;
        RgbaPixel([self.data[off], self.data[off + 1], self.data[off + 2], self.data[off + 3]])
    }

    #[inline]
    pub fn pixels(&self) -> impl Iterator<Item = &[u8; 4]> {
        self.data.as_chunks::<4>().0.iter()
    }

    #[inline]
    pub fn pixels_mut(&mut self) -> impl Iterator<Item = &mut [u8; 4]> {
        self.data.as_chunks_mut::<4>().0.iter_mut()
    }
}

/// Returns an actionable [`ImageError`] naming the required Cargo feature when `bytes` sniff
/// as a recognised native raster format whose decoder feature is disabled in this build.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(unused_variables)]
pub(crate) fn disabled_codec_error(bytes: &[u8]) -> Option<ImageError> {
    #[cfg(not(feature = "png"))]
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(ImageError("PNG images need rune's `png` feature".into()));
    }
    #[cfg(not(feature = "jpeg"))]
    if bytes.starts_with(&[0xff, 0xd8]) {
        return Some(ImageError("JPEG images need rune's `jpeg` feature".into()));
    }
    #[cfg(not(feature = "gif"))]
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(ImageError("GIF images need rune's `gif` feature".into()));
    }
    #[cfg(not(feature = "webp"))]
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(ImageError("WebP images need rune's `webp` feature".into()));
    }
    #[cfg(not(feature = "bmp"))]
    if bytes.starts_with(b"BM") {
        return Some(ImageError("BMP images need rune's `bmp` feature".into()));
    }
    #[cfg(not(feature = "ico"))]
    if bytes.len() >= 4
        && bytes[0] == 0
        && bytes[1] == 0
        && matches!(bytes[2], 1 | 2)
        && bytes[3] == 0
    {
        return Some(ImageError("ICO images need rune's `ico` feature".into()));
    }
    #[cfg(not(feature = "exr"))]
    if crate::exr::is_exr(bytes) {
        return Some(ImageError("OpenEXR images need rune's `exr` feature".into()));
    }
    None
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[allow(unused_variables)]
pub(super) fn decode_still_raster_with_limits(
    bytes: &[u8],
    budget: ImageLimits,
    resize: Option<ResizeTarget>,
    alive: &dyn Fn() -> bool,
) -> Option<Result<StillRaster, ImageError>> {
    if !alive() {
        return None;
    }
    if let Some(err) = disabled_codec_error(bytes) {
        return Some(Err(err));
    }
    if let Some(target) = resize {
        #[cfg(feature = "png")]
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            match crate::scaled::decode_png_scaled(bytes, budget, target, alive) {
                crate::scaled::ResizedDecodeOutcome::Decoded(res) => return Some(res),
                crate::scaled::ResizedDecodeOutcome::Cancelled => return None,
                crate::scaled::ResizedDecodeOutcome::Fallback => {}
            }
        }
        #[cfg(feature = "jpeg")]
        if bytes.starts_with(&[0xff, 0xd8]) {
            match crate::scaled::decode_jpeg_scaled(bytes, budget, target, alive) {
                crate::scaled::ResizedDecodeOutcome::Decoded(res) => return Some(res),
                crate::scaled::ResizedDecodeOutcome::Cancelled => return None,
                crate::scaled::ResizedDecodeOutcome::Fallback => {}
            }
        }
    }
    if !alive() {
        return None;
    }
    #[cfg(any(
        feature = "png",
        feature = "jpeg",
        feature = "gif",
        feature = "webp",
        feature = "bmp",
        feature = "ico",
        feature = "exr"
    ))]
    {
        decode_still_raster_alive(bytes, budget, resize, alive)
    }
    #[cfg(not(any(
        feature = "png",
        feature = "jpeg",
        feature = "gif",
        feature = "webp",
        feature = "bmp",
        feature = "ico",
        feature = "exr"
    )))]
    {
        Some(Err(ImageError(
            "unsupported image format (no raster image codecs enabled)".into(),
        )))
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "png"))]
pub(super) fn decode_still_raster_with_limits(
    bytes: &[u8],
    budget: ImageLimits,
    resize: Option<ResizeTarget>,
    alive: &dyn Fn() -> bool,
) -> Option<Result<StillRaster, ImageError>> {
    if !alive() {
        return None;
    }
    if let Some(target) = resize
        && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
    {
        match crate::scaled::decode_png_scaled(bytes, budget, target, alive) {
            crate::scaled::ResizedDecodeOutcome::Decoded(res) => return Some(res),
            crate::scaled::ResizedDecodeOutcome::Cancelled => return None,
            crate::scaled::ResizedDecodeOutcome::Fallback => {}
        }
    }
    if !alive() {
        return None;
    }
    decode_still_raster_alive(bytes, budget, resize, alive)
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "png")))]
pub(super) fn decode_still_raster_with_limits(
    _bytes: &[u8],
    _budget: ImageLimits,
    _resize: Option<ResizeTarget>,
    _alive: &dyn Fn() -> bool,
) -> Option<Result<StillRaster, ImageError>> {
    Some(Err(ImageError(
        "Rust raster decoding is disabled on wasm32 without the `png` feature".into(),
    )))
}

/// Cross-platform decoder for embedded `data:image/{png,jpeg,gif,webp}` rasters inside SVG
/// documents (works identically on native and browser `wasm32` when `svg-raster` is enabled).
#[cfg(feature = "svg-raster")]
pub(crate) fn decode_svg_embedded_raster(
    bytes: &[u8],
    budget: ImageLimits,
) -> Result<DecodedRgba, ImageError> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return super::png::decode_png_alive(bytes, budget, None, &|| true)
            .expect("always alive")
            .map(StillRaster::into_rgba);
    }
    if bytes.starts_with(&[0xff, 0xd8]) {
        return super::jpeg::decode_jpeg_alive(bytes, budget, None, &|| true)
            .expect("always alive")
            .map(StillRaster::into_rgba);
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return super::webp::decode_webp_alive(bytes, budget, None, &|| true)
            .expect("always alive")
            .map(StillRaster::into_rgba);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return super::gif::decode_gif(bytes, budget, None);
    }
    Err(ImageError("unsupported or unrecognized embedded SVG raster format".into()))
}

#[cfg(any(
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
pub(crate) fn decode_still_raster(
    bytes: &[u8],
    budget: ImageLimits,
    max_px: Option<u32>,
) -> Result<DecodedRgba, ImageError> {
    decode_still_raster_alive(bytes, budget, max_px.map(ResizeTarget::max_square), &|| true)
        .expect("always alive")
        .map(StillRaster::into_rgba)
}

#[cfg(any(
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
pub(crate) fn decode_still_raster_alive(
    bytes: &[u8],
    budget: ImageLimits,
    resize: Option<ResizeTarget>,
    alive: &dyn Fn() -> bool,
) -> Option<Result<StillRaster, ImageError>> {
    if !alive() {
        return None;
    }
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    if let Some(err) = disabled_codec_error(bytes) {
        return Some(Err(err));
    }

    #[cfg(feature = "png")]
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return super::png::decode_png_alive(bytes, budget, resize, alive);
    }

    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg"))]
    if bytes.starts_with(&[0xff, 0xd8]) {
        return super::jpeg::decode_jpeg_alive(bytes, budget, resize, alive);
    }

    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return super::webp::decode_webp_alive(bytes, budget, resize, alive);
    }

    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        let decode_limits = if resize.is_some() { budget.for_source_decode() } else { budget };
        let (w, h, rgba, gamut) = match super::gif::decode_gif(bytes, decode_limits, None) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        return finish_srgb_rgba_alive(w, h, rgba, gamut, budget, resize, alive);
    }

    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "bmp"))]
    if bytes.starts_with(b"BM") {
        let decode_limits = if resize.is_some() { budget.for_source_decode() } else { budget };
        let (w, h, rgba) = match crate::bmp::decode_bmp(bytes, decode_limits) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        return finish_srgb_rgba_alive(w, h, rgba, ColorGamut::Srgb, budget, resize, alive);
    }

    #[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "ico"))]
    if bytes.len() >= 6
        && bytes[0] == 0
        && bytes[1] == 0
        && matches!(bytes[2], 1 | 2)
        && bytes[3] == 0
    {
        let decode_limits = if resize.is_some() { budget.for_source_decode() } else { budget };
        let (w, h, rgba, gamut) = match crate::ico::decode_ico(bytes, decode_limits) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        return finish_srgb_rgba_alive(w, h, rgba, gamut, budget, resize, alive);
    }

    if crate::exr::is_exr(bytes) {
        #[cfg(not(all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown")))))]
        return Some(Err(ImageError("OpenEXR images need rune's `exr` feature".into())));
        #[cfg(all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown"))))]
        return decode_exr_still_alive(bytes, budget, resize, alive);
    }

    Some(Err(ImageError("unsupported or unrecognized image format".into())))
}

#[cfg(all(
    not(all(target_arch = "wasm32", target_os = "unknown")),
    any(feature = "gif", feature = "bmp", feature = "ico")
))]
fn finish_srgb_rgba_alive(
    w: u32,
    h: u32,
    rgba: Vec<u8>,
    gamut: ColorGamut,
    budget: ImageLimits,
    resize: Option<ResizeTarget>,
    alive: &dyn Fn() -> bool,
) -> Option<Result<StillRaster, ImageError>> {
    if !alive() {
        return None;
    }
    let source_side = if resize.is_some() { budget.max_source_side() } else { budget.max_side() };
    let (tw, th) = resize.map_or((w, h), |r| r.dimensions(w, h));
    let intrinsic = resize.filter(|r| r.preserve_intrinsic).map(|_| [w as f32, h as f32]);
    if (tw, th) != (w, h) {
        if !budget.fits(tw, th, 4) {
            return Some(Err(over_budget()));
        }
        let (sw, sh, rgba) = match mips::downsample_rgba_to_with_max_source_alive(
            w,
            h,
            rgba,
            tw,
            th,
            source_side,
            alive,
        )? {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        Some(Ok(StillRaster { width: sw, height: sh, rgba, gamut, intrinsic }))
    } else {
        if !budget.fits(w, h, 4) {
            return Some(Err(over_budget()));
        }
        Some(Ok(StillRaster { width: w, height: h, rgba, gamut, intrinsic }))
    }
}

#[cfg(all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown"))))]
fn decode_exr_still_alive(
    bytes: &[u8],
    budget: ImageLimits,
    resize: Option<ResizeTarget>,
    alive: &dyn Fn() -> bool,
) -> Option<Result<StillRaster, ImageError>> {
    use ::image::{self as image, ImageDecoder};

    if !alive() {
        return None;
    }
    let exr_budget = if resize.is_some() { budget.for_source_decode() } else { budget };
    if let Err(e) = crate::exr::dimensions_with_limits(bytes, exr_budget) {
        return Some(Err(e));
    }

    let error = |e: image::ImageError| ImageError(e.to_string());
    let mut reader = image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::OpenExr);
    let source_side = if resize.is_some() { budget.max_source_side() } else { budget.max_side() };
    let source_alloc = if resize.is_some() { budget.max_source_alloc() } else { budget.max_alloc() };
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(source_side);
    limits.max_image_height = Some(source_side);
    limits.max_alloc = Some(source_alloc);
    reader.limits(limits.clone());

    let mut decoder = match reader.into_decoder().map_err(error) {
        Ok(d) => d,
        Err(e) => return Some(Err(e)),
    };
    let (dw, dh) = decoder.dimensions();
    let total_bytes = decoder.total_bytes();
    if let Some(target) = resize {
        if !budget.source_fits_dimensions(dw, dh) {
            return Some(Err(over_budget()));
        }
        let (tw, th) = target.dimensions(dw, dh);
        if !budget.fits(tw, th, 4) || !budget.source_fits_alloc(dw, dh, 4) || total_bytes > source_alloc {
            return Some(Err(over_budget()));
        }
    } else if !budget.fits(dw, dh, 4) || total_bytes > source_alloc {
        return Some(Err(over_budget()));
    }
    if let Err(e) = limits.reserve(total_bytes).map_err(error) {
        return Some(Err(e));
    }
    if let Err(e) = decoder.set_limits(limits).map_err(error) {
        return Some(Err(e));
    }
    if !alive() {
        return None;
    }

    let img = match image::DynamicImage::from_decoder(decoder).map_err(error) {
        Ok(i) => i,
        Err(e) => return Some(Err(e)),
    };
    if !alive() {
        return None;
    }
    let (w, h) = (img.width(), img.height());
    let (tw, th) = resize.map_or((w, h), |r| r.dimensions(w, h));
    let intrinsic = resize.filter(|r| r.preserve_intrinsic).map(|_| [w as f32, h as f32]);
    if (tw, th) != (w, h) {
        let (sw, sh, rgba) = match img {
            image::DynamicImage::ImageRgb32F(rgb) => {
                match crate::exr::downsample_linear_rgb32f_to_srgb_rgba(w, h, rgb.as_raw(), tw, th) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                }
            }
            image::DynamicImage::ImageRgba32F(rgba) => {
                match crate::exr::downsample_linear_rgba32f_to_srgb_rgba(w, h, rgba.as_raw(), tw, th) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                }
            }
            other => {
                let raw = other.into_rgba8().into_raw();
                match mips::downsample_rgba_to_with_max_source_alive(w, h, raw, tw, th, source_side, alive)? {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                }
            }
        };
        if !budget.fits(sw, sh, 4) {
            return Some(Err(over_budget()));
        }
        Some(Ok(StillRaster { width: sw, height: sh, rgba, gamut: ColorGamut::Srgb, intrinsic }))
    } else {
        if !budget.fits(w, h, 4) {
            return Some(Err(over_budget()));
        }
        let raw = match img {
            image::DynamicImage::ImageRgb32F(rgb) => {
                match crate::exr::linear_rgb32f_to_srgb_rgba(w, h, rgb.as_raw()) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                }
            }
            image::DynamicImage::ImageRgba32F(rgba) => {
                match crate::exr::linear_rgba32f_to_srgb_rgba(w, h, rgba.as_raw()) {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                }
            }
            other => other.into_rgba8().into_raw(),
        };
        Some(Ok(StillRaster { width: w, height: h, rgba: raw, gamut: ColorGamut::Srgb, intrinsic }))
    }
}

#[cfg(all(
    test,
    not(all(target_arch = "wasm32", target_os = "unknown")),
    feature = "png",
    feature = "jpeg",
    feature = "gif",
    feature = "webp",
    feature = "bmp",
    feature = "ico"
))]
#[path = "codec_tests.rs"]
mod codec_tests;