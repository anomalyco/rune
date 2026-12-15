//! Opt-in `rune-svg` adapter for `rune-image` (`native-svg` / `native-svg-text` features).
//!
//! Exposes the same SVG rasterization entry points as `super::imp` (`resvg`), wiring
//! `rune-image`'s raster header validator and optional raster decoder callback so embedded
//! `data:image/{png,jpeg,gif,webp}` images enforce identical dimension & allocation caps.

use std::sync::Arc;

use rune_svg::{CompileBudget, DecodedRaster, SvgOptions};

use super::options::SvgRasterOptions;
use crate::{ImageError, ImageLimits, header};

/// Builds [`SvgOptions`] configured with `limits`, `rune-image`'s raster header validator
/// (always active), and raster decoder callback (when raster codecs are compiled in).
fn build_options(
    limits: ImageLimits,
    #[cfg(feature = "native-svg-text")] fonts: Option<Arc<rune_svg::FontSet>>,
) -> SvgOptions {
    let mut budget = CompileBudget::root();
    budget.max_side = limits.max_side();
    budget.max_pixels = limits.max_pixels();
    budget.max_alloc_bytes = limits.max_alloc();

    let header_check = Arc::new(move |_mime: &str, data: &[u8]| -> Result<(u32, u32), rune_svg::SvgError> {
        header::probe_dimensions_with_limits(data, ImageLimits::new())
            .map_err(|e| rune_svg::SvgError::new(e.0))
    });

    #[cfg(any(
        feature = "png",
        all(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            any(
                feature = "jpeg",
                feature = "gif",
                feature = "webp",
                feature = "bmp",
                feature = "ico",
                feature = "exr"
            )
        )
    ))]
    let raster_decode: Option<rune_svg::RasterDecodeFn> = {
        #[cfg(feature = "svg-raster")]
        {
            Some(Arc::new(move |_mime: &str, data: &[u8]| {
                match crate::decode::decode_still_raster(data, ImageLimits::new(), None) {
                    Ok((width, height, rgba, _gamut)) => Ok(Some(DecodedRaster {
                        width,
                        height,
                        rgba,
                    })),
                    Err(_) => Ok(None),
                }
            }))
        }
        #[cfg(not(feature = "svg-raster"))]
        {
            let _ = DecodedRaster {
                width: 0,
                height: 0,
                rgba: Vec::new(),
            };
            None
        }
    };

    #[cfg(not(any(
        feature = "png",
        all(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            any(
                feature = "jpeg",
                feature = "gif",
                feature = "webp",
                feature = "bmp",
                feature = "ico",
                feature = "exr"
            )
        )
    )))]
    let raster_decode: Option<rune_svg::RasterDecodeFn> = {
        let _ = DecodedRaster {
            width: 0,
            height: 0,
            rgba: Vec::new(),
        };
        None
    };

    SvgOptions {
        budget,
        current_color: [0, 0, 0, 255],
        stroke_scale: 1.0,
        raster_header_check: Some(header_check),
        raster_decode,
        #[cfg(feature = "native-svg-text")]
        fonts,
    }
}

#[inline]
fn map_err(err: rune_svg::SvgError) -> ImageError {
    ImageError(err.0.into_string())
}

/// Pre-flights an SVG or SVGZ document's default rasterized pixel dimensions `(w, h)` against `limits`.
pub fn svg_preflight_dimensions(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32), ImageError> {
    let opts = build_options(
        limits,
        #[cfg(feature = "native-svg-text")]
        None,
    );
    rune_svg::preflight_svg_dimensions(bytes, &opts).map_err(map_err)
}

/// Renders an SVG or SVGZ document fitted inside `px` (or 2× intrinsic when `0`) with default limits.
pub fn svg_rgba_with_size(
    bytes: &[u8],
    px: u32,
) -> Result<(u32, u32, [f32; 2], Vec<u8>), ImageError> {
    svg_rgba_with_size_and_limits(bytes, px, ImageLimits::new())
}

/// Renders an SVG or SVGZ document fitted inside `px` (or 2× intrinsic when `0`) enforcing `limits`.
pub fn svg_rgba_with_size_and_limits(
    bytes: &[u8],
    px: u32,
    limits: ImageLimits,
) -> Result<(u32, u32, [f32; 2], Vec<u8>), ImageError> {
    let opts = build_options(
        limits,
        #[cfg(feature = "native-svg-text")]
        None,
    );
    rune_svg::render_svg_rgba(bytes, px, &opts).map_err(map_err)
}

/// Renders an SVG or SVGZ document fitted inside `px` as straight-alpha sRGB RGBA8.
pub fn svg_rgba(bytes: &[u8], px: u32) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let (w, h, _, rgba) = svg_rgba_with_size(bytes, px)?;
    Ok((w, h, rgba))
}

/// Renders an SVG or SVGZ document center-cropped (`object-fit: cover`) to `px x px` straight RGBA8.
pub fn svg_rgba_cover(bytes: &[u8], px: u32) -> Result<Vec<u8>, ImageError> {
    let opts = build_options(
        ImageLimits::new(),
        #[cfg(feature = "native-svg-text")]
        None,
    );
    rune_svg::render_svg_cover(bytes, px, &opts).map_err(map_err)
}

/// Renders an SVG or SVGZ document with [`SvgRasterOptions`] (including isolated fonts when
/// `native-svg-text` is enabled).
pub fn svg_rgba_with_options(
    bytes: &[u8],
    options: &SvgRasterOptions,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    #[cfg(not(feature = "native-svg-text"))]
    {
        if options.has_text_options() {
            return Err(ImageError(
                "SVG text font rasterization needs rune's `native-svg-text` feature".into(),
            ));
        }
        let opts = build_options(options.limits_value());
        let (w, h, _, rgba) =
            rune_svg::render_svg_rgba(bytes, options.max_side(), &opts).map_err(map_err)?;
        Ok((w, h, rgba))
    }

    #[cfg(feature = "native-svg-text")]
    {
        let fonts = if options.has_text_options() {
            let mut set = rune_svg::FontSet::new();
            for blob in options.fonts() {
                set.add_font_bytes(Arc::clone(blob)).map_err(map_err)?;
            }
            if let Some(fb) = options.fallback_family_ref() {
                set.set_fallback_family(fb);
            }
            Some(Arc::new(set))
        } else {
            None
        };
        let opts = build_options(options.limits_value(), fonts);
        let (w, h, _, rgba) =
            rune_svg::render_svg_rgba(bytes, options.max_side(), &opts).map_err(map_err)?;
        Ok((w, h, rgba))
    }
}