//! Platform colour-glyph rasterization fallback (iOS emoji).
//!
//! COLR v1/v0 glyphs draw through [`super::colr`] and PNG/BGRA embedded bitmaps through
//! [`super::bitmap`]. On iOS, Apple Color Emoji stores its `sbix` strikes in Apple's compressed
//! `emjc` format, which `rune_font` does not decode; [`platform`] / [`platform_rgba`] hands those
//! glyphs to Core Text from the font bytes already in memory and keeps at most `faces::MAX_FACES`
//! open Core Text faces.

use rune_font::FontRef;
use rune_image::pixels::Pixels;
use rune_svg::Placement;

#[cfg(target_os = "ios")]
mod core_text;
#[cfg(any(test, target_os = "ios"))]
mod faces;
#[cfg(test)]
mod faces_tests;
#[cfg(any(test, target_os = "ios"))]
mod sbix;
#[cfg(test)]
mod sbix_tests;

/// The faces Core Text has opened to draw colour glyphs from, at most `faces::MAX_FACES`.
#[cfg(target_os = "ios")]
pub(crate) type ColorFaces = faces::Faces<core_text::Face>;

/// Off iOS no platform rasterizer is used for colour glyphs, so no face is kept.
#[cfg(not(target_os = "ios"))]
#[derive(Default)]
pub(crate) struct ColorFaces;

#[cfg(not(target_os = "ios"))]
impl ColorFaces {
    pub(crate) fn clear(&mut self) {}

    pub(crate) fn heap_bytes(&self) -> usize {
        0
    }
}

/// Converts premultiplied RGBA8 pixels (as Core Graphics draws them) to straight RGBA8 in place,
/// matching the layout of `colr::rasterize` and `bitmap::rasterize_color`.
#[cfg(any(test, target_os = "ios"))]
pub(super) fn unpremultiply_rgba(data: &mut [u8]) {
    for pixel in data.as_chunks_mut::<4>().0 {
        let alpha = pixel[3] as u32;
        if alpha != 0 && alpha != 255 {
            for channel in &mut pixel[..3] {
                *channel = ((*channel as u32 * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
}

/// The colour image RGBA8 bytes of `glyph` of `font` as the platform's text system draws it,
/// `size` px tall, for a glyph `colr` and `bitmap` could not decode. Only a glyph with an
/// embedded `sbix` image in a format `rune_font` can't decode (such as iOS's `emjc`) is asked for;
/// any other returns `None` and draws as its outline.
#[cfg(target_os = "ios")]
pub(crate) fn platform_rgba(
    faces: &mut ColorFaces,
    font: &crate::fonts::blob::FontData,
    font_ref: &FontRef<'_>,
    glyph: u32,
    size: f32,
) -> Option<(Vec<u8>, Placement)> {
    let glyph = u16::try_from(glyph).ok()?;
    if !sbix::needs_platform_ref(font_ref, glyph) {
        return None;
    }
    let face = faces.get((font.data.id(), font.index), || core_text::Face::open(&font.data, font.index))?;
    core_text::rasterize_rgba(face, glyph, size)
}

/// Off iOS no platform rasterizer is used: `None`.
#[cfg(not(target_os = "ios"))]
pub(crate) fn platform_rgba(
    _faces: &mut ColorFaces,
    _font: &crate::fonts::blob::FontData,
    _font_ref: &FontRef<'_>,
    _glyph: u32,
    _size: f32,
) -> Option<(Vec<u8>, Placement)> {
    None
}

/// [`platform_rgba`] wrapped in [`Pixels`] for the colour glyph cache.
pub(crate) fn platform(
    faces: &mut ColorFaces,
    font: &crate::fonts::blob::FontData,
    font_ref: &FontRef<'_>,
    glyph: u32,
    size: f32,
) -> Option<(Pixels, Placement)> {
    let (rgba, at) = platform_rgba(faces, font, font_ref, glyph, size)?;
    let pixels = Pixels::new();
    pixels.set(at.width, at.height, rgba);
    Some((pixels, at))
}
