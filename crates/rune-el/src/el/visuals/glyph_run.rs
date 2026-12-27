//! Owned externally shaped glyph-run view wrapper ([`GlyphRun`], [`glyph_run`], [`El::glyph_run`]).

use std::sync::Arc;

use super::*;
use crate::text::{ExternalFont, ExternalGlyph};

const MAX_SKEW_X: f32 = 4.0;

/// An owned, externally shaped and positioned glyph run (for example from HarfBuzz, HarfRust, or
/// `SkTextBlob`) painted directly onto Rune's glyph atlas without re-shaping.
///
/// By default `size` and each [`ExternalGlyph::pos`] are in element-local points (scaled by the
/// element's effective device scale at paint time); set [`Self::device_pixels`] to `true` to pass
/// raw device-pixel sizes and positions. Defaults to unhinted analytic-AA rasterization,
/// quarter-pixel X and Y positioning, and linear alpha coverage.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct GlyphRun {
    /// Caller-supplied SFNT font bytes with a stable atlas cache ID.
    pub font: ExternalFont,
    /// Zero-based face index inside a font collection (`.ttc`).
    pub face_index: u32,
    /// Font size (em height) in points, or device pixels when `device_pixels` is `true`.
    pub size: f32,
    /// Normalized OpenType variation coordinates in F2Dot14 (`-16384..=16384`).
    pub normalized_coords: Arc<[i16]>,
    /// Positioned glyphs in visual draw order.
    pub glyphs: Arc<[ExternalGlyph]>,
    /// Ink color for monochrome glyphs (alpha also scales color-emoji glyphs).
    pub color: Color,
    /// Enables symmetric Skia `kStdFakeBoldInterpKeys` synthetic bold emboldening.
    pub fake_bold: bool,
    /// Signed horizontal skew tangent in Skia's `SkFont::setSkewX` Y-down convention (negative
    /// leans right, e.g. `-0.25`), clamped to `[-4.0, 4.0]`.
    pub skew_x: f32,
    /// Disables hinting and host-OS coverage gamma (default `true`).
    pub unhinted: bool,
    /// Quantizes vertical pen positions to quarter pixels (default `true`).
    pub subpixel_y: bool,
    /// Treats `size` and glyph positions as raw device pixels instead of points (default `false`).
    pub device_pixels: bool,
}

impl PartialEq for GlyphRun {
    fn eq(&self, other: &Self) -> bool {
        self.font == other.font
            && self.face_index == other.face_index
            && self.size.to_bits() == other.size.to_bits()
            && self.color == other.color
            && self.fake_bold == other.fake_bold
            && self.skew_x.to_bits() == other.skew_x.to_bits()
            && self.unhinted == other.unhinted
            && self.subpixel_y == other.subpixel_y
            && self.device_pixels == other.device_pixels
            && (Arc::ptr_eq(&self.normalized_coords, &other.normalized_coords)
                || self.normalized_coords == other.normalized_coords)
            && (Arc::ptr_eq(&self.glyphs, &other.glyphs) || self.glyphs == other.glyphs)
    }
}

impl GlyphRun {
    /// Creates an unhinted, quarter-pixel-positioned [`GlyphRun`] in `Color::WHITE`.
    #[inline]
    pub fn new(
        font: impl Into<ExternalFont>,
        size: f32,
        glyphs: impl Into<Arc<[ExternalGlyph]>>,
    ) -> Self {
        Self::new_inner(font.into(), size, glyphs.into())
    }

    fn new_inner(font: ExternalFont, size: f32, glyphs: Arc<[ExternalGlyph]>) -> Self {
        Self {
            font,
            face_index: 0,
            size,
            normalized_coords: Arc::from([]),
            glyphs,
            color: Color::WHITE,
            fake_bold: false,
            skew_x: 0.0,
            unhinted: true,
            subpixel_y: true,
            device_pixels: false,
        }
    }

    /// Sets the zero-based face index inside a font collection (`.ttc`).
    #[inline]
    pub const fn face_index(mut self, index: u32) -> Self {
        self.face_index = index;
        self
    }

    /// Sets normalized OpenType variation coordinates in F2Dot14 (`-16384..=16384`).
    #[inline]
    pub fn normalized_coords(mut self, coords: impl Into<Arc<[i16]>>) -> Self {
        self.normalized_coords = coords.into();
        self
    }

    /// Sets the glyph ink color.
    #[inline]
    pub const fn color(mut self, color: Color) -> Self {
        self.color = color;
        self
    }

    /// Enables or disables symmetric synthetic (fake) bold emboldening.
    #[inline]
    pub const fn fake_bold(mut self, enabled: bool) -> Self {
        self.fake_bold = enabled;
        self
    }

    /// Sets a signed horizontal skew tangent matching Skia's `SkFont::setSkewX` (negative leans
    /// right, e.g. `-0.25`). Non-finite values reset to `0.0`; finite values clamp to `[-4.0, 4.0]`.
    #[inline]
    pub fn skew_x(mut self, skew_x: f32) -> Self {
        self.skew_x = if skew_x.is_finite() {
            skew_x.clamp(-MAX_SKEW_X, MAX_SKEW_X) + 0.0
        } else {
            0.0
        };
        self
    }

    /// Enables or disables unhinted analytic-AA rasterization and linear alpha coverage.
    #[inline]
    pub const fn unhinted(mut self, enabled: bool) -> Self {
        self.unhinted = enabled;
        self
    }

    /// Enables or disables quarter-pixel Y subpixel positioning.
    #[inline]
    pub const fn subpixel_y(mut self, enabled: bool) -> Self {
        self.subpixel_y = enabled;
        self
    }

    /// Interprets `size` and glyph positions as raw device pixels instead of points.
    #[inline]
    pub const fn device_pixels(mut self, enabled: bool) -> Self {
        self.device_pixels = enabled;
        self
    }
}

impl El {
    /// Paints an externally shaped, positioned [`GlyphRun`] inside this element's box (origin at
    /// the element's top-left) directly onto Rune's glyph atlas without re-shaping.
    pub fn glyph_run(mut self, run: GlyphRun) -> Self {
        if run.glyphs.is_empty() || run.font.is_empty() {
            if self.vis.cold.rare_extra_get().is_some_and(|e| e.glyph_run.is_some())
                && let Some(r) = self.vis.cold.rare_get_mut_if_some()
            {
                r.glyph_run = None;
            }
            return self;
        }
        self.vis.cold_mut().glyph_run = Some(Box::new(run));
        self
    }
}

/// Creates an element that paints an externally shaped, positioned [`GlyphRun`] without
/// re-shaping (shorthand for `el().glyph_run(run)`).
#[inline]
pub fn glyph_run(run: GlyphRun) -> El {
    crate::el::el().glyph_run(run)
}
