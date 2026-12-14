//! Options and isolated font preparation for [`crate::svg_rgba_with_options`].

use std::sync::Arc;

#[cfg(feature = "svg-text")]
use resvg::usvg::{self, fontdb};

#[cfg(feature = "svg-text")]
use crate::ImageError;
use crate::ImageLimits;

/// Maximum number of font blobs accepted by a single [`SvgRasterOptions`] rasterization.
#[cfg(feature = "svg-text")]
pub(super) const MAX_SVG_FONT_BLOBS: usize = 64;

/// Maximum combined byte length across all font blobs in a single [`SvgRasterOptions`]
/// rasterization (64 MiB).
#[cfg(feature = "svg-text")]
pub(super) const MAX_SVG_FONT_BYTES: usize = 64 << 20;

/// Options for rasterizing an SVG or SVGZ document with [`crate::svg_rgba_with_options`].
///
/// Always stays isolated from host system fonts: no system font directories or fontconfig files
/// are scanned. Supplying app-owned TrueType/OpenType font bytes via [`Self::font_bytes`] and
/// optional fallback selection via [`Self::fallback_family`] requires enabling the opt-in
/// `svg-text` feature.
#[derive(Clone, Debug)]
#[cfg_attr(not(feature = "svg"), allow(dead_code))]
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
    /// the isolated font database used for `<text>` elements.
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

    #[cfg(feature = "svg")]
    pub(super) fn max_side(&self) -> u32 {
        self.max_side
    }

    #[cfg(feature = "svg")]
    pub(super) fn limits_value(&self) -> ImageLimits {
        self.limits
    }

    #[cfg(feature = "svg")]
    pub(super) fn has_text_options(&self) -> bool {
        !self.fonts.is_empty() || self.fallback_family.is_some()
    }
}

/// Thin `Sized` wrapper so `Arc<[u8]>` can be passed into `fontdb::Source::Binary` without
/// copying the underlying font bytes.
#[cfg(feature = "svg-text")]
struct SharedFontBytes(Arc<[u8]>);

#[cfg(feature = "svg-text")]
impl AsRef<[u8]> for SharedFontBytes {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}

/// Validated, isolated `fontdb` database and resolved fallback family name ready to share across
/// a root SVG and any embedded `data:image/svg+xml` sub-SVGs.
#[cfg(feature = "svg-text")]
pub(super) struct PreparedSvgFonts {
    db: Arc<fontdb::Database>,
    fallback_family: Option<Box<str>>,
}

#[cfg(feature = "svg-text")]
impl PreparedSvgFonts {
    /// Builds an isolated `fontdb::Database` from `options` with zero host system fonts.
    ///
    /// Returns `Ok(None)` when neither font bytes nor a fallback family were configured.
    pub(super) fn from_options(options: &SvgRasterOptions) -> Result<Option<Self>, ImageError> {
        if !options.has_text_options() {
            return Ok(None);
        }
        if options.fonts.len() > MAX_SVG_FONT_BLOBS {
            return Err(ImageError(format!(
                "SVG exceeds maximum font count of {MAX_SVG_FONT_BLOBS}"
            )));
        }

        let mut total_bytes = 0usize;
        for blob in &options.fonts {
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

        let mut db = fontdb::Database::new();
        let mut first_family: Option<Box<str>> = None;

        for blob in &options.fonts {
            let shared: Arc<dyn AsRef<[u8]> + Sync + Send> =
                Arc::new(SharedFontBytes(Arc::clone(blob)));
            let ids = db.load_font_source(fontdb::Source::Binary(shared));
            if ids.is_empty() {
                return Err(ImageError(
                    "SVG font data contains no valid font faces".into(),
                ));
            }
            if first_family.is_none() {
                first_family = ids.iter().find_map(|&id| {
                    db.face(id)
                        .and_then(|face| face.families.first())
                        .map(|(name, _)| Box::<str>::from(name.as_str()))
                });
            }
        }

        let fallback_family = options.fallback_family.clone().or(first_family);
        if let Some(ref family) = fallback_family {
            let fam = family.as_ref();
            db.set_serif_family(fam);
            db.set_sans_serif_family(fam);
            db.set_monospace_family(fam);
            db.set_cursive_family(fam);
            db.set_fantasy_family(fam);
        }

        Ok(Some(Self {
            db: Arc::new(db),
            fallback_family,
        }))
    }

    /// Installs the isolated font database and default family name into `usvg::Options`.
    pub(super) fn apply(&self, usvg_opts: &mut usvg::Options<'_>) {
        usvg_opts.fontdb = Arc::clone(&self.db);
        if let Some(ref family) = self.fallback_family {
            usvg_opts.font_family = family.to_string();
        }
    }
}
