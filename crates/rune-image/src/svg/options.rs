//! Options and isolated font preparation for [`crate::svg_rgba_with_options`].

use std::sync::Arc;

#[cfg(feature = "svg-text")]
use crate::ImageError;
use crate::ImageLimits;

/// Maximum number of font blobs accepted by a single [`SvgRasterOptions`] rasterization.
#[cfg(feature = "svg-text")]
pub(super) const MAX_SVG_FONT_BLOBS: usize = rune_svg::MAX_SVG_FONT_BLOBS;

/// Maximum combined byte length across all font blobs in a single [`SvgRasterOptions`]
/// rasterization (64 MiB).
#[cfg(feature = "svg-text")]
pub(super) const MAX_SVG_FONT_BYTES: usize = rune_svg::MAX_SVG_FONT_BYTES;

/// Options for rasterizing an SVG or SVGZ document with [`crate::svg_rgba_with_options`].
///
/// Always stays isolated from host system fonts: no system font directories or fontconfig files
/// are scanned. Supplying app-owned TrueType/OpenType font bytes via [`Self::font_bytes`] and
/// optional fallback selection via [`Self::fallback_family`] requires enabling the opt-in
/// `svg-text` feature.
#[derive(Clone, Debug)]
pub struct SvgRasterOptions {
    max_side: u32,
    limits: ImageLimits,
    fonts: Vec<Arc<[u8]>>,
    fallback_family: Option<Box<str>>,
}

impl SvgRasterOptions {
    /// Creates SVG rasterization options fitting the rendered image inside `max_side` pixels
    /// while preserving aspect ratio.
    ///
    /// Passing `0` rasterizes at twice the SVG's intrinsic CSS-pixel size; every raster side is
    /// capped at 4096 pixels and checked against [`Self::limits`].
    pub fn new(max_side: u32) -> Self {
        Self {
            max_side,
            limits: ImageLimits::new(),
            fonts: Vec::new(),
            fallback_family: None,
        }
    }

    /// Appends an app-supplied TrueType/OpenType font blob (`.ttf`, `.otf`, `.ttc`, `.otc`) to
    /// the isolated font set used for `<text>` elements.
    ///
    /// May be called repeatedly to register multiple faces or weights (up to 64 blobs and 64 MiB
    /// combined). Requires the `svg-text` feature at rasterization time.
    pub fn font_bytes(mut self, bytes: impl Into<Arc<[u8]>>) -> Self {
        self.font_bytes_inner(bytes.into());
        self
    }

    fn font_bytes_inner(&mut self, bytes: Arc<[u8]>) {
        self.fonts.push(bytes);
    }

    /// Sets the fallback font family name used for generic families (`serif`, `sans-serif`,
    /// `monospace`, `cursive`, `fantasy`), `<text>` elements without `font-family`, and unknown
    /// family names.
    ///
    /// Leading and trailing whitespace is trimmed; empty or whitespace-only names are ignored.
    /// When unset, the primary family name of the first loaded font face is used automatically.
    /// Requires the `svg-text` feature at rasterization time.
    pub fn fallback_family(mut self, family: impl AsRef<str>) -> Self {
        self.fallback_family_inner(family.as_ref());
        self
    }

    fn fallback_family_inner(&mut self, family: &str) {
        let trimmed = family.trim();
        if !trimmed.is_empty() {
            self.fallback_family = Some(trimmed.into());
        }
    }

    /// Sets the per-raster output side, pixel count, and allocation limits enforced before and
    /// during SVG rasterization.
    pub fn limits(mut self, limits: ImageLimits) -> Self {
        self.limits = limits;
        self
    }

    pub(super) fn max_side(&self) -> u32 {
        self.max_side
    }

    pub(super) fn limits_value(&self) -> ImageLimits {
        self.limits
    }

    pub(super) fn has_text_options(&self) -> bool {
        !self.fonts.is_empty() || self.fallback_family.is_some()
    }

    /// Builds a validated, isolated [`rune_svg::FontSet`] from `self` with zero host OS fonts.
    #[cfg(feature = "svg-text")]
    pub(super) fn build_font_set(&self) -> Result<Option<Arc<rune_svg::FontSet>>, ImageError> {
        if !self.has_text_options() {
            return Ok(None);
        }
        if self.fonts.len() > MAX_SVG_FONT_BLOBS {
            return Err(ImageError(format!(
                "SVG exceeds maximum font count of {MAX_SVG_FONT_BLOBS}"
            )));
        }
        let mut total_bytes = 0usize;
        for blob in &self.fonts {
            if blob.is_empty() {
                return Err(ImageError("SVG font data is empty".into()));
            }
            total_bytes = total_bytes
                .checked_add(blob.len())
                .filter(|&n| n <= MAX_SVG_FONT_BYTES)
                .ok_or_else(|| {
                    ImageError(format!(
                        "SVG font data exceeds maximum budget of {MAX_SVG_FONT_BYTES} bytes"
                    ))
                })?;
        }
        let mut set = rune_svg::FontSet::new();
        for blob in &self.fonts {
            set.add_font_bytes(Arc::clone(blob))
                .map_err(|e| ImageError(e.0.into_string()))?;
        }
        if let Some(ref fb) = self.fallback_family {
            set.set_fallback_family(fb);
        }
        Ok(Some(Arc::new(set)))
    }
}