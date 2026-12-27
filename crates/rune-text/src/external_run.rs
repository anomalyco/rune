//! Public input types for emitting externally shaped, positioned glyph runs into Rune's glyph
//! atlas without re-shaping ([`crate::TextSystem::glyphs_for_external_run`]).

#![forbid(unsafe_code)]

use crate::FontBlob;
pub use rune_text_types::{ExternalFont, ExternalGlyph};

/// Maximum synthetic oblique skew angle (in whole degrees) supported by Rune's packed glyph key.
pub(crate) const MAX_EXTERNAL_SKEW_DEGREES: u8 = 63;

/// Maximum finite `|skew_x|` tangent accepted by [`ExternalGlyphRun::skew_x`].
pub const MAX_EXTERNAL_SKEW_X: f32 = 4.0;

/// A run of externally shaped, positioned glyphs referencing a caller-supplied [`FontBlob`].
///
/// Construct with [`ExternalGlyphRun::new`] and configure optional collection face index,
/// normalized OpenType variation coordinates, synthetic bold, oblique skew, unhinted
/// rasterization, and quarter-pixel Y positioning via builder methods. Reuse the same [`FontBlob`]
/// across frames so its stable [`FontBlob::id`] hits the glyph atlas cache.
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
    /// Whether to apply synthetic (fake) bold emboldening (uses symmetric Skia
    /// `kStdFakeBoldInterpKeys` stroking on the unhinted path).
    pub fake_bold: bool,
    /// Synthetic oblique lean in whole degrees, clamped to `0..=63` (used when `skew_x` is `None`).
    pub skew_degrees: u8,
    /// Optional signed horizontal skew tangent in Skia's `SkFont::setSkewX` Y-down convention
    /// (negative leans right, e.g. `-0.25`), clamped to `[-4.0, 4.0]`. Setting this routes the
    /// run through the unhinted analytic-AA rasterizer and stores the exact `f32` bits inside the
    /// existing 32-byte glyph atlas key.
    pub skew_x: Option<f32>,
    /// Disables TrueType/CJK hinting, CoreGraphics autohinting, and host-OS mask gamma, using
    /// unhinted analytic-AA outline coverage with quarter-pixel X positioning and symmetric Skia
    /// fake bold.
    pub unhinted: bool,
    /// Quantizes vertical pen positions to quarter pixels (`0, 0.25, 0.5, 0.75`) instead of
    /// rounding to whole pixels (takes effect on the unhinted path, which it also enables).
    pub subpixel_y: bool,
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
            skew_x: None,
            unhinted: false,
            subpixel_y: false,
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

    /// Sets a signed horizontal skew tangent matching Skia's `SkFont::setSkewX` (negative leans
    /// right, e.g. `-0.25`). Non-finite values become `0.0`; finite values clamp to `[-4.0, 4.0]`.
    #[inline]
    pub fn skew_x(mut self, skew_x: f32) -> Self {
        self.skew_x = Some(if skew_x.is_finite() {
            skew_x.clamp(-MAX_EXTERNAL_SKEW_X, MAX_EXTERNAL_SKEW_X) + 0.0
        } else {
            0.0
        });
        self
    }

    /// Enables or disables dedicated unhinted analytic-AA rasterization with quarter-pixel X
    /// positioning and symmetric Skia fake bold.
    #[inline]
    pub const fn unhinted(mut self, enabled: bool) -> Self {
        self.unhinted = enabled;
        self
    }

    /// Enables or disables quarter-pixel Y subpixel positioning (also routes through the unhinted
    /// rasterizer).
    #[inline]
    pub const fn subpixel_y(mut self, enabled: bool) -> Self {
        self.subpixel_y = enabled;
        self
    }
}
