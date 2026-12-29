//! Immutable snapshot of the process-wide default SVG `<text>` font set, captured once when an
//! `ImageCache` entry key is derived so async decode, fetch, and `gpu_only` reload jobs never
//! race a later [`crate::ImageCache::set_default_svg_fonts`] call.

/// Zero-sized when `svg-text` is disabled; holds an `Arc`-backed font set and its BLAKE3 digest
/// when `svg-text` is enabled.
#[derive(Clone, Default)]
pub(crate) struct SvgFontSnapshot {
    #[cfg(feature = "svg-text")]
    inner: Option<crate::svg::DefaultSvgFonts>,
}

impl SvgFontSnapshot {
    /// Returns an empty snapshot (no default SVG text fonts, zero digest).
    #[inline]
    pub(crate) const fn empty() -> Self {
        Self {
            #[cfg(feature = "svg-text")]
            inner: None,
        }
    }

    /// Snapshots the currently active process-wide default SVG font set once (single atomic load
    /// when unset).
    #[inline]
    pub(crate) fn capture() -> Self {
        Self {
            #[cfg(feature = "svg-text")]
            inner: crate::svg::snapshot_default_svg_fonts(),
        }
    }

    #[cfg(all(test, feature = "svg-text"))]
    #[inline]
    pub(crate) fn from_default(inner: Option<crate::svg::DefaultSvgFonts>) -> Self {
        Self { inner }
    }

    /// Mixes this snapshot's digest into `hasher` when non-empty, leaving keys unchanged when
    /// empty or when `svg-text` is disabled.
    #[inline]
    pub(crate) fn mix_hash(&self, hasher: &mut rune_core::blake3::Hasher) {
        #[cfg(feature = "svg-text")]
        if let Some(ref fonts) = self.inner {
            crate::svg::hash_svg_fonts_digest(hasher, fonts.hash());
        }
        #[cfg(not(feature = "svg-text"))]
        let _ = hasher;
    }

    #[cfg(feature = "svg-text")]
    #[inline]
    pub(crate) fn as_default(&self) -> Option<&crate::svg::DefaultSvgFonts> {
        self.inner.as_ref()
    }
}

#[cfg(feature = "svg-text")]
impl crate::ImageCache {
    /// Registers a lazy fallback font resolver once for default SVG font sets seeded via
    /// `seed_default_svg_fonts_if_unset`. Explicit `set_default_svg_fonts` calls and
    /// `svg_rgba_with_options` remain strictly isolated from host OS fonts.
    #[doc(hidden)]
    pub fn set_seeded_svg_font_fallback_if_unset(resolver: crate::SvgFontFallbackFn) -> bool {
        crate::svg::set_seeded_svg_font_fallback_if_unset(resolver)
    }
}

#[inline]
pub(crate) fn preflight_dimensions(
    bytes: &[u8],
    limits: crate::ImageLimits,
    fonts: &SvgFontSnapshot,
) -> Result<(u32, u32), crate::ImageError> {
    #[cfg(feature = "svg")]
    {
        crate::svg::svg_preflight_dimensions_with_fonts(bytes, limits, fonts)
    }
    #[cfg(not(feature = "svg"))]
    {
        let _ = fonts;
        crate::svg::svg_preflight_dimensions(bytes, limits)
    }
}

#[inline]
pub(crate) fn rgba_with_size_and_limits(
    bytes: &[u8],
    px: u32,
    limits: crate::ImageLimits,
    fonts: &SvgFontSnapshot,
) -> Result<(u32, u32, [f32; 2], Vec<u8>), crate::ImageError> {
    #[cfg(feature = "svg")]
    {
        crate::svg::svg_rgba_with_size_and_limits_with_fonts(bytes, px, limits, fonts)
    }
    #[cfg(not(feature = "svg"))]
    {
        let _ = fonts;
        crate::svg::svg_rgba_with_size_and_limits(bytes, px, limits)
    }
}

#[inline]
pub(crate) fn mip_chain_alive(
    bytes: &[u8],
    px: u32,
    limits: crate::ImageLimits,
    fonts: &SvgFontSnapshot,
    alive: &dyn Fn() -> bool,
) -> Option<Result<crate::Decoded, crate::ImageError>> {
    #[cfg(feature = "svg")]
    {
        crate::svg::svg_mip_chain_alive_with_fonts(bytes, px, limits, fonts, alive)
    }
    #[cfg(not(feature = "svg"))]
    {
        let _ = fonts;
        crate::svg::svg_mip_chain_alive(bytes, px, limits, alive)
    }
}
