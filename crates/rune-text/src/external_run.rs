//! Public input types for emitting externally shaped, positioned glyph runs into Rune's glyph
//! atlas without re-shaping ([`crate::TextSystem::glyphs_for_external_run`]).

#![forbid(unsafe_code)]

use crate::FontBlob;

/// Maximum synthetic oblique skew angle (in whole degrees) supported by Rune's packed glyph key.
pub(crate) const MAX_EXTERNAL_SKEW_DEGREES: u8 = 63;

/// One pre-shaped glyph ID and its baseline pen position in device pixels, for
/// [`crate::TextSystem::glyphs_for_external_run`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ExternalGlyph {
    /// Font-local glyph ID (for example from HarfBuzz, HarfRust, or `SkTextBlob`).
    pub glyph_id: u16,
    /// Baseline pen position `[x, y]` in device pixels, relative to the `origin` passed to
    /// [`crate::TextSystem::glyphs_for_external_run`].
    pub pos: [f32; 2],
}

/// A run of externally shaped, positioned glyphs referencing a caller-supplied [`FontBlob`].
///
/// Construct with [`ExternalGlyphRun::new`] and configure optional collection face index,
/// normalized OpenType variation coordinates, synthetic bold, and oblique skew via builder
/// methods. Reuse the same [`FontBlob`] across frames so its stable [`FontBlob::id`] hits the
/// glyph atlas cache.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct ExternalGlyphRun<'a> {
    /// Caller-supplied SFNT font bytes (`.ttf`, `.otf`, or `.ttc`).
    pub font: &'a FontBlob,
    /// Zero-based face index inside a font collection (`.ttc`); `0` for single-face fonts.
    pub face_index: u32,
    /// Font size (em height) in device pixels.
    pub size_px: f32,
    /// Normalized OpenType variation coordinates in F2Dot14 (`-16384..=16384`).
    pub normalized_coords: &'a [i16],
    /// Positioned glyphs in visual draw order.
    pub glyphs: &'a [ExternalGlyph],
    /// Whether to apply synthetic (fake) bold emboldening.
    pub fake_bold: bool,
    /// Synthetic oblique lean in whole degrees, clamped to `0..=63`.
    pub skew_degrees: u8,
}

impl<'a> ExternalGlyphRun<'a> {
    /// Creates an externally shaped glyph run for face `0` of `font` at `size_px` device pixels.
    #[inline]
    pub const fn new(font: &'a FontBlob, size_px: f32, glyphs: &'a [ExternalGlyph]) -> Self {
        Self {
            font,
            face_index: 0,
            size_px,
            normalized_coords: &[],
            glyphs,
            fake_bold: false,
            skew_degrees: 0,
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
    pub const fn normalized_coords(mut self, coords: &'a [i16]) -> Self {
        self.normalized_coords = coords;
        self
    }

    /// Enables or disables synthetic (fake) bold emboldening.
    #[inline]
    pub const fn fake_bold(mut self, enabled: bool) -> Self {
        self.fake_bold = enabled;
        self
    }

    /// Sets synthetic oblique lean in whole degrees, clamped to `0..=63`.
    #[inline]
    pub const fn skew_degrees(mut self, degrees: u8) -> Self {
        self.skew_degrees = if degrees > MAX_EXTERNAL_SKEW_DEGREES {
            MAX_EXTERNAL_SKEW_DEGREES
        } else {
            degrees
        };
        self
    }
}
