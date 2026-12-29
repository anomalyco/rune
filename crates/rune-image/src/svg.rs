//! Sandboxed SVG and SVGZ decoding and rasterization backed directly by pure-Rust `rune-svg`.
//!
//! Enforces bounded SVGZ decompression, CSS Color 4 (`display-p3`, `srgb`, `oklch`, `currentColor`),
//! iterative XML depth and entity budgets, resource DAG (`<use>`, `<mask>`, `<marker>`,
//! `<clipPath>`, `<pattern>`, `<filter>`, `<feImage>`), CSS, and `<tref>` budgets, bounded `data:`
//! URL validation (validated raster formats plus bounded-depth/size `image/svg+xml`, refusing all
//! external filesystem/FIFO/UNC/HTTP references), output raster side clamping, and live pixel
//! allocation budgets inside `rune-svg` with zero call-stack recursion.

use std::sync::{Arc, LazyLock, Mutex};

use rune_svg::{CompileBudget, CompiledSvg, SvgOptions};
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

pub use options::SvgRasterOptions;
#[cfg(feature = "svg-text")]
pub use rune_svg::{
    FontFallbackFn as SvgFontFallbackFn, SharedFontBytes as SvgSharedFontBytes,
};
#[cfg(feature = "svg-text")]
pub(crate) use options::{
    DefaultSvgFonts, has_default_svg_fonts, hash_svg_fonts_digest, seed_default_svg_fonts_if_unset,
    set_default_svg_fonts_if_unset, set_seeded_svg_font_fallback_if_unset,
    snapshot_default_svg_fonts,
};
pub use rune_core::svg_sanitize as sanitize;

use crate::{Decoded, ImageError, ImageLimits, header as raster_header};

/// Bounded compiled-SVG cache capacity: at most 64 entries and 4 MiB total estimated heap.
const MAX_COMPILED_SVG_ENTRIES: usize = 64;
const MAX_COMPILED_SVG_BYTES: usize = 4 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct CompiledSvgKey {
    bytes_hash: [u8; 32],
    fonts_hash: [u8; 32],
    bytes_len: usize,
    max_side: u32,
    max_pixels: u64,
    max_alloc_bytes: u64,
    decode_rasters: bool,
}

struct CompiledSvgEntry {
    key: CompiledSvgKey,
    compiled: Arc<CompiledSvg>,
    bytes: usize,
    last_used: u64,
}

#[derive(Default)]
struct CompiledSvgCache {
    entries: Vec<CompiledSvgEntry>,
    total_bytes: usize,
    tick: u64,
    #[cfg(test)]
    hits: usize,
}

impl CompiledSvgCache {
    fn get(&mut self, key: CompiledSvgKey) -> Option<Arc<CompiledSvg>> {
        let pos = self.entries.iter().position(|e| e.key == key)?;
        self.tick = self.tick.wrapping_add(1);
        self.entries[pos].last_used = self.tick;
        #[cfg(test)]
        {
            self.hits = self.hits.saturating_add(1);
        }
        Some(Arc::clone(&self.entries[pos].compiled))
    }

    fn insert(&mut self, key: CompiledSvgKey, compiled: Arc<CompiledSvg>) {
        let est = compiled.estimated_bytes().max(1);
        if est > MAX_COMPILED_SVG_BYTES {
            return;
        }
        if let Some(pos) = self.entries.iter().position(|e| e.key == key) {
            self.total_bytes = self.total_bytes.saturating_sub(self.entries[pos].bytes);
            self.entries.swap_remove(pos);
        }
        while self.entries.len() >= MAX_COMPILED_SVG_ENTRIES
            || self.total_bytes.saturating_add(est) > MAX_COMPILED_SVG_BYTES
        {
            let Some((victim, _)) = self.entries.iter().enumerate().min_by_key(|(_, e)| e.last_used) else {
                break;
            };
            let removed = self.entries.swap_remove(victim);
            self.total_bytes = self.total_bytes.saturating_sub(removed.bytes);
        }
        self.tick = self.tick.wrapping_add(1);
        self.total_bytes = self.total_bytes.saturating_add(est);
        self.entries.push(CompiledSvgEntry {
            key,
            compiled,
            bytes: est,
            last_used: self.tick,
        });
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to(0);
        self.total_bytes = 0;
    }
}

static COMPILED_SVG_CACHE: LazyLock<Mutex<CompiledSvgCache>> =
    LazyLock::new(|| Mutex::new(CompiledSvgCache::default()));

/// Clears cached compiled SVG documents on idle rest or trim so resting windows hold zero bytes.
pub(crate) fn clear_compiled_svg_cache() {
    if let Ok(mut cache) = COMPILED_SVG_CACHE.lock() {
        cache.clear();
    }
}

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

#[cfg(feature = "svg-text")]
fn unpack_snapshot(
    fonts: &crate::cache::SvgFontSnapshot,
) -> ([u8; 32], Option<Arc<rune_svg::FontSet>>) {
    match fonts.as_default() {
        Some(f) => (f.hash(), Some(f.font_set())),
        None => (options::NO_SVG_FONTS_HASH, None),
    }
}

fn compiled_svg_cached(
    bytes: &[u8],
    fonts_hash: [u8; 32],
    limits: ImageLimits,
    decode_rasters: bool,
    opts: &SvgOptions,
) -> Result<Arc<CompiledSvg>, ImageError> {
    let key = CompiledSvgKey {
        bytes_hash: *rune_core::blake3::hash(bytes).as_bytes(),
        fonts_hash,
        bytes_len: bytes.len(),
        max_side: limits.max_side(),
        max_pixels: limits.max_pixels(),
        max_alloc_bytes: limits.max_alloc(),
        decode_rasters,
    };
    if let Ok(mut cache) = COMPILED_SVG_CACHE.lock()
        && let Some(hit) = cache.get(key)
    {
        return Ok(hit);
    }
    let compiled = Arc::new(rune_svg::compile_svg(bytes, opts).map_err(map_err)?);
    rune_core::render_used::mark_image();
    if let Ok(mut cache) = COMPILED_SVG_CACHE.lock() {
        cache.insert(key, Arc::clone(&compiled));
    }
    Ok(compiled)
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

pub(crate) fn svg_preflight_dimensions_with_fonts(
    bytes: &[u8],
    limits: ImageLimits,
    fonts: &crate::cache::SvgFontSnapshot,
) -> Result<(u32, u32), ImageError> {
    #[cfg(feature = "svg-text")]
    let (fonts_hash, font_set) = unpack_snapshot(fonts);
    #[cfg(not(feature = "svg-text"))]
    let fonts_hash = {
        let _ = fonts;
        [0u8; 32]
    };
    let opts = build_options(
        limits,
        false,
        #[cfg(feature = "svg-text")]
        font_set,
    );
    let compiled = compiled_svg_cached(bytes, fonts_hash, limits, false, &opts)?;
    rune_svg::preflight_compiled_svg_dimensions(&compiled, &opts).map_err(map_err)
}

/// Pre-flights an SVG or SVGZ document's default rasterized pixel dimensions `(w, h)` against
/// `limits` without allocating a pixmap or decoding embedded raster images.
pub fn svg_preflight_dimensions(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32), ImageError> {
    svg_preflight_dimensions_with_fonts(bytes, limits, &crate::cache::SvgFontSnapshot::capture())
}

pub(crate) fn svg_pixmap_with_fonts(
    bytes: &[u8],
    px: u32,
    limits: ImageLimits,
    fonts: &crate::cache::SvgFontSnapshot,
) -> Result<(u32, u32, [f32; 2], rune_svg::Pixmap), ImageError> {
    svg_pixmap_checked(bytes, px, limits, fonts, false)
}

fn svg_pixmap_checked(
    bytes: &[u8],
    px: u32,
    limits: ImageLimits,
    fonts: &crate::cache::SvgFontSnapshot,
    reject_dropped_text: bool,
) -> Result<(u32, u32, [f32; 2], rune_svg::Pixmap), ImageError> {
    #[cfg(feature = "svg-text")]
    let (fonts_hash, font_set) = unpack_snapshot(fonts);
    #[cfg(not(feature = "svg-text"))]
    let fonts_hash = {
        let _ = fonts;
        [0u8; 32]
    };
    let opts = build_options(
        limits,
        true,
        #[cfg(feature = "svg-text")]
        font_set,
    );
    let compiled = compiled_svg_cached(bytes, fonts_hash, limits, true, &opts)?;
    if reject_dropped_text && compiled.has_dropped_text() {
        return Err(dropped_text_error());
    }
    rune_svg::render_compiled_svg_pixmap(&compiled, px, &opts).map_err(map_err)
}

#[cold]
#[inline(never)]
fn dropped_text_error() -> ImageError {
    ImageError(
        "SVG contains visible <text> or <foreignObject> content omitted because `svg-text` is disabled or no SVG fonts were supplied"
            .into(),
    )
}

/// Rasterizes an SVG or SVGZ directly into a linear-premultiplied `Decoded` mip chain using the
/// caller-supplied `fonts` snapshot (reusing the compiled-SVG cache without reading global state).
pub(crate) fn svg_mip_chain_alive_with_fonts(
    bytes: &[u8],
    px: u32,
    limits: ImageLimits,
    fonts: &crate::cache::SvgFontSnapshot,
    alive: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    if !alive() {
        return None;
    }
    let (w, h, intrinsic, pm) = match svg_pixmap_with_fonts(bytes, px, limits, fonts) {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    crate::mips::mip_chain_from_pixmap_alive(w, h, pm, Some(intrinsic), limits.mips(), alive)
}

pub(crate) fn svg_rgba_with_size_and_limits_with_fonts(
    bytes: &[u8],
    px: u32,
    limits: ImageLimits,
    fonts: &crate::cache::SvgFontSnapshot,
) -> Result<(u32, u32, [f32; 2], Vec<u8>), ImageError> {
    let (w, h, intrinsic, pm) = svg_pixmap_with_fonts(bytes, px, limits, fonts)?;
    Ok((w, h, intrinsic, pm.into_straight_rgba()))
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
    svg_rgba_with_size_and_limits_with_fonts(
        bytes,
        px,
        limits,
        &crate::cache::SvgFontSnapshot::capture(),
    )
}

/// Rasterizes an SVG or SVGZ to straight-alpha sRGB RGBA8 fitting `px`.
///
/// `<text>` and `<foreignObject>` elements require the opt-in `svg-text` feature and fonts
/// registered via [`crate::ImageCache::set_default_svg_fonts`] (or `AppSpec::fonts`); host OS
/// fonts are never scanned. Without them, text is omitted and a text-only SVG returns `Ok` with
/// transparent pixels. Use [`svg_rgba_with_options`] with
/// [`SvgRasterOptions::reject_dropped_text`] to return an error instead.
#[doc(hidden)]
pub fn svg_rgba(bytes: &[u8], px: u32) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let (w, h, _, rgba) = svg_rgba_with_size(bytes, px)?;
    Ok((w, h, rgba))
}

/// An SVG centre-cropped to fill `px` square (`object-fit: cover`), as straight-alpha sRGB RGBA8,
/// decoded through the same sandboxed options as [`crate::ImageCache`]. `<text>` elements require
/// `svg-text` and fonts registered via [`crate::ImageCache::set_default_svg_fonts`]; without them
/// text is omitted.
pub fn svg_rgba_cover(bytes: &[u8], px: u32) -> Result<Vec<u8>, ImageError> {
    let limits = ImageLimits::new();
    #[cfg(feature = "svg-text")]
    let fonts = crate::cache::SvgFontSnapshot::capture();
    #[cfg(feature = "svg-text")]
    let (fonts_hash, font_set) = unpack_snapshot(&fonts);
    #[cfg(not(feature = "svg-text"))]
    let fonts_hash = [0u8; 32];
    let opts = build_options(
        limits,
        true,
        #[cfg(feature = "svg-text")]
        font_set,
    );
    let compiled = compiled_svg_cached(bytes, fonts_hash, limits, true, &opts)?;
    let pm = rune_svg::render_compiled_svg_cover_pixmap(&compiled, px, &opts).map_err(map_err)?;
    Ok(pm.into_straight_rgba())
}

pub(crate) fn set_default_svg_fonts(options: &SvgRasterOptions) -> Result<(), ImageError> {
    #[cfg(not(feature = "svg-text"))]
    {
        if options.has_text_options() {
            return Err(needs_svg_text_feature());
        }
        Ok(())
    }

    #[cfg(feature = "svg-text")]
    {
        options::set_default_svg_fonts(options)
    }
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
///
/// Without `svg-text` and at least one supplied font face, visible `<text>` and `<foreignObject>`
/// elements are omitted (so a text-only SVG rasterizes as fully transparent) unless
/// [`SvgRasterOptions::reject_dropped_text`] is enabled, in which case an [`ImageError`] is
/// returned.
pub fn svg_rgba_with_options(
    bytes: &[u8],
    options: &SvgRasterOptions,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    #[cfg(not(feature = "svg-text"))]
    {
        if options.has_text_options() {
            return Err(needs_svg_text_feature());
        }
        let (w, h, _, pm) = svg_pixmap_checked(
            bytes,
            options.max_side(),
            options.limits_value(),
            &crate::cache::SvgFontSnapshot::capture(),
            options.rejects_dropped_text(),
        )?;
        Ok((w, h, pm.into_straight_rgba()))
    }

    #[cfg(feature = "svg-text")]
    {
        let fonts = options.build_font_set()?;
        if fonts.is_none() {
            let (w, h, _, pm) = svg_pixmap_checked(
                bytes,
                options.max_side(),
                options.limits_value(),
                &crate::cache::SvgFontSnapshot::empty(),
                options.rejects_dropped_text(),
            )?;
            return Ok((w, h, pm.into_straight_rgba()));
        }
        let opts = build_options(options.limits_value(), true, fonts);
        if options.rejects_dropped_text() {
            let compiled = rune_svg::compile_svg(bytes, &opts).map_err(map_err)?;
            if compiled.has_dropped_text() {
                return Err(dropped_text_error());
            }
            let (w, h, _, pm) =
                rune_svg::render_compiled_svg_pixmap(&compiled, options.max_side(), &opts)
                    .map_err(map_err)?;
            return Ok((w, h, pm.into_straight_rgba()));
        }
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
