//! Sandboxed SVG and SVGZ decoding and rasterization backed directly by pure-Rust `rune-svg`.
//!
//! Enforces bounded SVGZ decompression, CSS Color 4 (`display-p3`, `srgb`, `oklch`, `currentColor`),
//! iterative XML depth and entity budgets, resource DAG (`<use>`, `<mask>`, `<marker>`,
//! `<clipPath>`, `<pattern>`, `<filter>`, `<feImage>`), CSS, and `<tref>` budgets, bounded `data:`
//! URL validation (validated raster formats plus bounded-depth/size `image/svg+xml`, refusing all
//! external filesystem/FIFO/UNC/HTTP references), output raster side clamping, and live pixel
//! allocation budgets inside `rune-svg` with zero call-stack recursion.

use std::sync::Arc;

use rune_svg::{CompileBudget, SvgOptions};
#[cfg(feature = "svg-raster")]
use rune_svg::DecodedRaster;

#[cfg(any(
    test,
    all(
        all(target_arch = "wasm32", target_os = "unknown"),
        feature = "web-browser",
        not(feature = "svg")
    )
))]
pub(crate) mod header;
mod options;
pub(crate) mod sanitize;

pub use options::SvgRasterOptions;

use crate::{ImageError, ImageLimits, header as raster_header};

/// Builds [`SvgOptions`] configured with `limits`, `rune-image`'s raster header validator
/// (always active), and optional cross-platform raster decoder callback (when `svg-raster` is
/// enabled and `decode_rasters` is true).
fn build_options(
    limits: ImageLimits,
    decode_rasters: bool,
    #[cfg(feature = "svg-text")] fonts: Option<Arc<rune_svg::FontSet>>,
) -> SvgOptions {
    let mut budget = CompileBudget::root();
    budget.max_side = limits.max_side();
    budget.max_pixels = limits.max_pixels();
    budget.max_alloc_bytes = limits.max_alloc();

    let header_check =
        Arc::new(move |_mime: &str, data: &[u8]| -> Result<(u32, u32), rune_svg::SvgError> {
            raster_header::probe_dimensions_with_limits(data, ImageLimits::new())
                .map_err(|e| rune_svg::SvgError::new(e.0))
        });

    #[cfg(feature = "svg-raster")]
    let raster_decode: Option<rune_svg::RasterDecodeFn> = if decode_rasters {
        Some(Arc::new(move |_mime: &str, data: &[u8]| {
            match crate::decode::decode_svg_embedded_raster(data, ImageLimits::new()) {
                Ok((width, height, rgba, _gamut)) => Ok(Some(DecodedRaster {
                    width,
                    height,
                    rgba,
                })),
                Err(_) => Ok(None),
            }
        }))
    } else {
        None
    };

    #[cfg(not(feature = "svg-raster"))]
    let raster_decode: Option<rune_svg::RasterDecodeFn> = {
        let _ = decode_rasters;
        None
    };

    let mut opts = SvgOptions::default();
    opts.budget = budget;
    opts.raster_header_check = Some(header_check);
    opts.raster_decode = raster_decode;
    #[cfg(feature = "svg-text")]
    {
        opts.fonts = fonts;
    }
    opts
}

#[inline]
fn map_err(err: rune_svg::SvgError) -> ImageError {
    ImageError(err.0.into_string())
}

/// Builds sandboxed [`rune_svg::CompileOptions`] for colour SVG icon rasterization (`rune-text`),
/// wiring `rune-image`'s raster header validator and embedded-bitmap decoder callback when
/// `svg-raster` is enabled.
#[doc(hidden)]
pub fn svg_icon_compile_options(current_color: [u8; 4]) -> rune_svg::CompileOptions {
    let mut opts = build_options(
        ImageLimits::new(),
        true,
        #[cfg(feature = "svg-text")]
        None,
    );
    opts.current_color = current_color;
    opts
}

/// Pre-flights an SVG or SVGZ document's default rasterized pixel dimensions `(w, h)` against
/// `limits` without allocating a pixmap or decoding embedded raster images.
pub fn svg_preflight_dimensions(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32), ImageError> {
    let opts = build_options(
        limits,
        false,
        #[cfg(feature = "svg-text")]
        None,
    );
    rune_svg::preflight_svg_dimensions(bytes, &opts).map_err(map_err)
}

/// Like [`svg_rgba`], also returning the SVG document's resolved intrinsic CSS-pixel dimensions
/// `[width, height]`.
pub fn svg_rgba_with_size(
    bytes: &[u8],
    px: u32,
) -> Result<(u32, u32, [f32; 2], Vec<u8>), ImageError> {
    svg_rgba_with_size_and_limits(bytes, px, ImageLimits::new())
}

/// Like [`svg_rgba_with_size`], enforcing per-load `limits`.
pub fn svg_rgba_with_size_and_limits(
    bytes: &[u8],
    px: u32,
    limits: ImageLimits,
) -> Result<(u32, u32, [f32; 2], Vec<u8>), ImageError> {
    let opts = build_options(
        limits,
        true,
        #[cfg(feature = "svg-text")]
        None,
    );
    rune_svg::render_svg_rgba(bytes, px, &opts).map_err(map_err)
}

#[doc(hidden)]
pub fn svg_rgba(bytes: &[u8], px: u32) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let (w, h, _, rgba) = svg_rgba_with_size(bytes, px)?;
    Ok((w, h, rgba))
}

/// An SVG centre-cropped to fill `px` square (`object-fit: cover`), as straight-alpha sRGB RGBA8,
/// decoded through the same sandboxed options as [`crate::ImageCache`].
pub fn svg_rgba_cover(bytes: &[u8], px: u32) -> Result<Vec<u8>, ImageError> {
    let opts = build_options(
        ImageLimits::new(),
        true,
        #[cfg(feature = "svg-text")]
        None,
    );
    rune_svg::render_svg_cover(bytes, px, &opts).map_err(map_err)
}

/// The refusal [`svg_rgba_with_options`] returns when font bytes or a fallback family are
/// supplied without the opt-in `svg-text` feature.
#[cfg(not(feature = "svg-text"))]
#[cold]
#[inline(never)]
fn needs_svg_text_feature() -> ImageError {
    ImageError("SVG text font rasterization needs rune's `svg-text` feature".into())
}

/// Rasterizes an SVG or SVGZ document to straight-alpha sRGB RGBA8 using `options`.
///
/// Scales the drawing to fit within `options`'s `max_side` (or twice its intrinsic CSS-pixel
/// size when `0`, capped at 4096 px) while enforcing the configured [`crate::ImageLimits`] and
/// Rune's SVG sandbox. When built with the opt-in `svg-text` feature, app-supplied font bytes
/// and fallback family names are loaded into an isolated font set with zero host OS fonts;
/// when built with `svg` alone, vector-only options succeed and any text font options return an
/// [`ImageError`] naming `svg-text`.
pub fn svg_rgba_with_options(
    bytes: &[u8],
    options: &SvgRasterOptions,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    #[cfg(not(feature = "svg-text"))]
    {
        if options.has_text_options() {
            return Err(needs_svg_text_feature());
        }
        let opts = build_options(options.limits_value(), true);
        let (w, h, _, rgba) =
            rune_svg::render_svg_rgba(bytes, options.max_side(), &opts).map_err(map_err)?;
        Ok((w, h, rgba))
    }

    #[cfg(feature = "svg-text")]
    {
        let fonts = options.build_font_set()?;
        let opts = build_options(options.limits_value(), true, fonts);
        let (w, h, _, rgba) =
            rune_svg::render_svg_rgba(bytes, options.max_side(), &opts).map_err(map_err)?;
        Ok((w, h, rgba))
    }
}

#[cfg(test)]
#[path = "svg/budget_tests.rs"]
mod budget_tests;

#[cfg(test)]
#[path = "svg/regression_tests.rs"]
mod regression_tests;

#[cfg(all(test, feature = "png"))]
#[path = "svg_tests.rs"]
mod tests;

#[cfg(all(test, feature = "svg-text"))]
#[path = "svg_text_tests.rs"]
mod text_tests;