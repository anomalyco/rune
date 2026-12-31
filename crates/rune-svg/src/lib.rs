#![forbid(unsafe_code)]
//! Pure-Rust SVG parser, iterative compiler, software rasterizer, Skia-matched Bezier path
//! stroker, and analytic anti-aliasing scan converter for Rune.
//!
//! Default features expose only [`geom`], [`path_stroke`], [`aaa`], and [`Pixmap`] (depending
//! solely on `rune-core`). Enabling the `svg` feature adds the full sandboxed SVG/SVGZ compiler,
//! CSS cascade, gradients, patterns, clips, masks, markers, filters, and iterative rasterizer.
//! Enabling `text` adds isolated SFNT/TTC `<text>` shaping via `rune-font`.
//! Enabling `animated` adds opt-in declarative SMIL and CSS `@keyframes` animation sampling on
//! [`CompiledSvg`] with zero overhead for static SVGs.

pub mod aaa;
#[cfg(feature = "animated")]
pub mod anim;
pub mod blit;
#[cfg(feature = "svg")]
pub mod compile;
#[cfg(feature = "svg")]
pub mod css;
#[cfg(feature = "svg")]
pub mod filter;
pub mod geom;
pub mod limits;
pub mod path_stroke;
#[cfg(feature = "text")]
pub mod text;
#[cfg(feature = "svg")]
pub mod xml;
#[cfg(all(test, feature = "svg"))]
mod tests;

pub use aaa::{Mask, Scratch, Style};
pub use blit::pixmap::{BlendMode, Pixmap};
pub use geom::{Cap, Command, Fill, Format, Join, Origin, Placement, Point, Transform, Vector};
pub use limits::{
    CompileBudget, DEFAULT_MAX_ALLOC_BYTES, DEFAULT_MAX_LAYER_SIDE, DEFAULT_MAX_PIXELS,
    DecodedRaster, MAX_SUB_SVG_BYTES, MAX_SUB_SVG_COUNT, MAX_SUB_SVG_DEPTH, MAX_SUB_SVG_XML_DEPTH,
    MAX_SVG_BYTES, MAX_SVG_DEPTH, MAX_SVG_HREF_CHAIN, MAX_SVG_NODES, MAX_SVG_RESOURCE_DEPTH,
    MAX_SVG_RESOURCE_REFS, MAX_SVG_SIDE, MAX_SVG_TEXT_BYTES, MAX_SVG_TREF_BYTES,
    MAX_SVG_TREF_COUNT, RasterDecodeFn, RasterHeaderCheck, SvgError, SvgOptions,
};

#[cfg(feature = "svg")]
pub use compile::canvas::{
    CanvasClipOp, CanvasDrawOp, CanvasFill, CanvasGradientStop, CanvasIconPlan,
    CanvasLinearGradient, CanvasPaint, CanvasRadialGradient, CanvasStroke,
};
#[cfg(feature = "svg")]
pub use compile::{
    CompileOptions, CompiledSvg, IconPlan, RenderOptions, SvgDocument, compile_icon_plan,
    compile_svg, render_icon_rgba,
};
#[cfg(feature = "svg")]
pub use css::color::{display_p3_to_srgb, parse_color};
#[cfg(feature = "animated")]
pub use anim::{SampleOptions, SvgTimeline};
#[cfg(feature = "text")]
pub use text::{FontFallbackFn, FontSet, MAX_SVG_FONT_BLOBS, MAX_SVG_FONT_BYTES, SharedFontBytes};

/// Computes fitted raster dimensions `(w, h)` and uniform `f32` scale `k` for intrinsic size
/// `(iw, ih)` inside `px` (or 2× intrinsic when `px == 0`), using `f64` scale ratios.
#[cfg(feature = "svg")]
pub(crate) fn fitted_svg_dimensions(iw: f32, ih: f32, px: u32) -> Result<(u32, u32, f32), SvgError> {
    if !iw.is_finite() || !ih.is_finite() || iw <= 0.0 || ih <= 0.0 {
        return Err(SvgError::new("SVG has invalid or zero dimensions"));
    }
    let iw64 = f64::from(iw);
    let ih64 = f64::from(ih);
    let longest = iw64.max(ih64);
    let target = if px == 0 {
        (longest * 2.0).ceil().clamp(1.0, f64::from(MAX_SVG_SIDE)) as u32
    } else {
        px.min(MAX_SVG_SIDE)
    };
    let target64 = f64::from(target);
    let k = (target64 / longest) as f32;
    if !k.is_finite() || k <= 0.0 {
        return Err(SvgError::new("SVG has invalid or zero dimensions"));
    }
    let w = (((iw64 / longest) * target64).round() as u32).clamp(1, target);
    let h = (((ih64 / longest) * target64).round() as u32).clamp(1, target);
    Ok((w, h, k))
}

/// Pre-flights an already-compiled SVG document's default rasterized pixel dimensions `(w, h)`
/// against `options.budget` without allocating a pixmap.
#[cfg(feature = "svg")]
pub fn preflight_compiled_svg_dimensions(
    compiled: &CompiledSvg,
    options: &SvgOptions,
) -> Result<(u32, u32), SvgError> {
    let budget = compiled.budget_snapshot.tighten_for_render(&options.budget)?;
    let [iw, ih] = compiled.intrinsic_size();
    let (w, h, _) = fitted_svg_dimensions(iw, ih, 0)?;
    if !budget.fits_surface(w, h) {
        return Err(SvgError::new("SVG exceeds decoded pixel budget"));
    }
    Ok((w, h))
}

/// Pre-flights an SVG or SVGZ document's default rasterized pixel dimensions `(w, h)` against
/// `options.budget` without allocating a pixmap.
#[cfg(feature = "svg")]
pub fn preflight_svg_dimensions(
    bytes: &[u8],
    options: &SvgOptions,
) -> Result<(u32, u32), SvgError> {
    let compiled = compile_svg(bytes, options)?;
    preflight_compiled_svg_dimensions(&compiled, options)
}

/// Renders an already-compiled SVG fitted inside `px` (or 2× intrinsic when `px == 0`), returning
/// `(width, height, intrinsic_size, premul_pixmap)` so callers can convert straight or linear-premul
/// in place without a redundant allocation.
#[cfg(feature = "svg")]
pub fn render_compiled_svg_pixmap(
    compiled: &CompiledSvg,
    px: u32,
    options: &SvgOptions,
) -> Result<(u32, u32, [f32; 2], Pixmap), SvgError> {
    let [iw, ih] = compiled.intrinsic_size();
    let (w, h, k) = fitted_svg_dimensions(iw, ih, px)?;
    let scale_tf = Transform::new(k, 0.0, 0.0, k, 0.0, 0.0);
    let root_tf = compile::shapes::concat_tf(scale_tf, compiled.root_vb_tf);
    let mut budget = compiled.budget_snapshot.tighten_for_render(&options.budget)?;
    let pm = blit::render_compiled(
        compiled,
        w,
        h,
        root_tf,
        compiled.viewport_size,
        options.current_color,
        options.stroke_scale,
        &mut budget,
    )?;
    Ok((w, h, [iw, ih], pm))
}

/// Renders an already-compiled SVG sampled deterministically at timestamp `t`, fitted inside `px`
/// (or 2× intrinsic when `px == 0`), returning `(width, height, intrinsic_size, premul_pixmap)`.
#[cfg(feature = "animated")]
pub fn render_compiled_svg_pixmap_at(
    compiled: &CompiledSvg,
    t: std::time::Duration,
    px: u32,
    options: &SvgOptions,
) -> Result<(u32, u32, [f32; 2], Pixmap), SvgError> {
    if !compiled.is_animated() {
        return render_compiled_svg_pixmap(compiled, px, options);
    }
    let sampled = compiled.sample_at(t)?;
    render_compiled_svg_pixmap(&sampled, px, options)
}

/// Renders an already-compiled SVG center-cropped (`object-fit: cover`) into a `px × px`
/// premultiplied [`Pixmap`].
#[cfg(feature = "svg")]
pub fn render_compiled_svg_cover_pixmap(
    compiled: &CompiledSvg,
    px: u32,
    options: &SvgOptions,
) -> Result<Pixmap, SvgError> {
    if px == 0 || px > MAX_SVG_SIDE {
        return Err(SvgError::new("invalid SVG raster size"));
    }
    let [iw, ih] = compiled.intrinsic_size();
    if !iw.is_finite() || !ih.is_finite() || iw <= 0.0 || ih <= 0.0 {
        return Err(SvgError::new("SVG has invalid or zero dimensions"));
    }
    let iw64 = f64::from(iw);
    let ih64 = f64::from(ih);
    let px64 = f64::from(px);
    let k64 = px64 / iw64.min(ih64);
    let k = k64 as f32;
    let tx = ((px64 - iw64 * k64) * 0.5) as f32;
    let ty = ((px64 - ih64 * k64) * 0.5) as f32;
    if !k.is_finite() || k <= 0.0 || !tx.is_finite() || !ty.is_finite() {
        return Err(SvgError::new("SVG has invalid or zero dimensions"));
    }
    let cover_tf = Transform::new(k, 0.0, 0.0, k, tx, ty);
    let root_tf = compile::shapes::concat_tf(cover_tf, compiled.root_vb_tf);
    let mut budget = compiled.budget_snapshot.tighten_for_render(&options.budget)?;
    blit::render_compiled(
        compiled,
        px,
        px,
        root_tf,
        compiled.viewport_size,
        options.current_color,
        options.stroke_scale,
        &mut budget,
    )
}

/// Compiles and renders an SVG or SVGZ document fitted inside `px` (or 2× intrinsic when `px == 0`),
/// returning `(width, height, intrinsic_size, straight_rgba8)`.
#[cfg(feature = "svg")]
pub fn render_svg_rgba(
    bytes: &[u8],
    px: u32,
    options: &SvgOptions,
) -> Result<(u32, u32, [f32; 2], Vec<u8>), SvgError> {
    let compiled = compile_svg(bytes, options)?;
    let (w, h, intrinsic, pm) = render_compiled_svg_pixmap(&compiled, px, options)?;
    Ok((w, h, intrinsic, pm.into_straight_rgba()))
}

/// Compiles and renders an SVG or SVGZ document center-cropped (`object-fit: cover`) into a
/// `px x px` straight-alpha sRGB RGBA8 buffer.
#[cfg(feature = "svg")]
pub fn render_svg_cover(
    bytes: &[u8],
    px: u32,
    options: &SvgOptions,
) -> Result<Vec<u8>, SvgError> {
    let compiled = compile_svg(bytes, options)?;
    let pm = render_compiled_svg_cover_pixmap(&compiled, px, options)?;
    Ok(pm.into_straight_rgba())
}