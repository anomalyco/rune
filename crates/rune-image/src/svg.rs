//! Sandboxed SVG and SVGZ decoding and rasterization.
//!
//! Enforces bounded SVGZ decompression, CSS Color 4 sRGB and Display-P3 conversion,
//! entity-aware XML nesting depth limits, pre-parse `<use>` / resource DAG (`<mask>`, `<marker>`,
//! `<clipPath>`, `<pattern>`, `<filter>`, `<feImage>`), CSS, and `<tref>` budgets, bounded `data:`
//! URL validation (validated raster formats plus bounded-depth/size `image/svg+xml`, refusing
//! all external filesystem/FIFO/UNC/HTTP references), output raster side clamping, and post-parse
//! node and pixel budgets before `resvg::render` allocates pixmaps.

use crate::ImageError;

#[cfg(feature = "svg")]
mod budget;
#[cfg(feature = "svg")]
mod color;
#[cfg(feature = "svg")]
mod css;
#[cfg(feature = "svg")]
mod depth;
#[cfg(feature = "native-svg")]
#[doc(hidden)]
pub mod native;
#[cfg(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser", not(feature = "svg"))))]
pub(crate) mod header;
mod options;
pub(crate) mod sanitize;

pub use options::SvgRasterOptions;

#[cfg(feature = "svg")]
mod imp {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, OnceLock};

    use resvg::{tiny_skia, usvg};

    #[cfg(feature = "svg-text")]
    use super::options::PreparedSvgFonts;
    use super::options::SvgRasterOptions;
    use super::{budget, color};
    use crate::{ImageError, ImageLimits, MAX_SIDE, gzip, header};

    pub(super) use super::depth::svg_exceeds_depth;

    /// The decoded-pixel budget refusal, outlined off the render paths.
    #[cold]
    #[inline(never)]
    fn over_budget() -> ImageError {
        ImageError("SVG exceeds decoded pixel budget".into())
    }

    /// Maximum raw or decompressed SVG byte length: 32 MiB.
    pub(super) const MAX_SVG_BYTES: usize = 32 << 20;
    /// Maximum raw or decompressed byte length for an embedded `data:image/svg+xml` `<image>`: 256 KiB.
    pub(super) const MAX_SUB_SVG_BYTES: usize = 256 << 10;
    /// Maximum recursion depth for embedded `data:image/svg+xml` `<image>` elements (root is 0).
    pub(super) const MAX_SUB_SVG_DEPTH: usize = 2;
    /// Maximum embedded `data:image/svg+xml` `<image>` trees resolved within one root SVG.
    pub(super) const MAX_SUB_SVG_COUNT: usize = 32;
    /// Maximum nested XML container elements inside an SVG's root element (513 open elements in
    /// all, matching Blink's 512-element HTML/SVG tree bound).
    pub(super) const MAX_SVG_DEPTH: usize = 512;
    /// Tighter XML container depth bound for embedded `data:image/svg+xml` trees so combined
    /// render recursion across nested SVGs stays well within thread stack budgets.
    pub(super) const MAX_SUB_SVG_XML_DEPTH: usize = 128;
    /// Maximum renderable or expanded SVG nodes accepted before `resvg::render`.
    pub(super) const MAX_SVG_NODES: usize = 100_000;
    /// Maximum output raster side for `svg_rgba` and `svg_rgba_cover` (stays well within
    /// [`MAX_SIDE`] and [`MAX_ALLOC`] even with mip chains and intermediate render layers).
    pub(super) const MAX_SVG_SIDE: u32 = 4096;

    /// Options for `usvg` that resolve nothing outside the SVG's own bytes: non-`data:` `<image>`
    /// and `<feImage>` `href`s never touch the filesystem, network, FIFOs, devices or UNC paths.
    /// `data:` URLs accept validated raster formats (satisfying [`MAX_SIDE`] and [`MAX_ALLOC`])
    /// and bounded `image/svg+xml` nested SVGs up to [`MAX_SUB_SVG_DEPTH`] and
    /// [`MAX_SUB_SVG_BYTES`] (`text/plain` SVG fall-through remains refused).
    #[cfg(all(test, feature = "png"))]
    pub(super) fn svg_options(
        rejected: Arc<OnceLock<ImageError>>,
        sub_depth: usize,
        sub_count: Arc<AtomicUsize>,
        max_xml_depth: usize,
    ) -> usvg::Options<'static> {
        svg_options_with_fonts(
            rejected,
            sub_depth,
            sub_count,
            max_xml_depth,
            #[cfg(feature = "svg-text")]
            None,
        )
    }

    fn svg_options_with_fonts(
        rejected: Arc<OnceLock<ImageError>>,
        sub_depth: usize,
        sub_count: Arc<AtomicUsize>,
        max_xml_depth: usize,
        #[cfg(feature = "svg-text")] fonts: Option<Arc<PreparedSvgFonts>>,
    ) -> usvg::Options<'static> {
        use usvg::{ImageHrefResolver, ImageKind, Options};
        #[cfg(feature = "svg-text")]
        let sub_fonts = fonts.clone();
        let opts = Options {
            max_depth: max_xml_depth as u32,
            image_href_resolver: ImageHrefResolver {
                resolve_string: Box::new(|_, _| None),
                resolve_data: Box::new(move |mime, data, _| {
                    let check_and_wrap = |kind: ImageKind, data: &[u8]| -> Option<ImageKind> {
                        match header::check(data) {
                            Ok(()) => Some(kind),
                            Err(err) => {
                                rejected.set(err).ok();
                                None
                            }
                        }
                    };
                    match mime {
                        "image/png" => check_and_wrap(ImageKind::PNG(Arc::clone(&data)), &data),
                        "image/jpg" | "image/jpeg" => check_and_wrap(ImageKind::JPEG(Arc::clone(&data)), &data),
                        "image/gif" => check_and_wrap(ImageKind::GIF(Arc::clone(&data)), &data),
                        "image/webp" => check_and_wrap(ImageKind::WEBP(Arc::clone(&data)), &data),
                        "image/svg+xml" => {
                            if sub_depth >= MAX_SUB_SVG_DEPTH {
                                return None;
                            }
                            if sub_count.fetch_add(1, Ordering::Relaxed) >= MAX_SUB_SVG_COUNT {
                                rejected
                                    .set(ImageError(format!(
                                        "SVG exceeds maximum embedded SVG count of {MAX_SUB_SVG_COUNT}"
                                    )))
                                    .ok();
                                return None;
                            }
                            match svg_tree_at_depth(
                                &data,
                                MAX_SUB_SVG_BYTES,
                                sub_depth + 1,
                                Arc::clone(&rejected),
                                Arc::clone(&sub_count),
                                #[cfg(feature = "svg-text")]
                                sub_fonts.clone(),
                            ) {
                                Ok(tree) => Some(ImageKind::SVG(tree)),
                                Err(err) => {
                                    rejected.set(err).ok();
                                    None
                                }
                            }
                        }
                        "text/plain" => {
                            if data.starts_with(b"\x89PNG\r\n\x1a\n") {
                                check_and_wrap(ImageKind::PNG(Arc::clone(&data)), &data)
                            } else if data.starts_with(&[0xff, 0xd8, 0xff]) {
                                check_and_wrap(ImageKind::JPEG(Arc::clone(&data)), &data)
                            } else if data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a") {
                                check_and_wrap(ImageKind::GIF(Arc::clone(&data)), &data)
                            } else if data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP" {
                                check_and_wrap(ImageKind::WEBP(Arc::clone(&data)), &data)
                            } else {
                                None
                            }
                        }
                        _ => None,
                    }
                }),
            },
            ..Options::default()
        };
        #[cfg(feature = "svg-text")]
        let opts = match fonts {
            Some(prepared) => prepared.apply(opts),
            None => opts,
        };
        opts
    }

    fn svg_tree(bytes: &[u8]) -> Result<usvg::Tree, ImageError> {
        let rejected = Arc::new(OnceLock::new());
        let sub_count = Arc::new(AtomicUsize::new(0));
        svg_tree_at_depth(
            bytes,
            MAX_SVG_BYTES,
            0,
            rejected,
            sub_count,
            #[cfg(feature = "svg-text")]
            None,
        )
    }

    fn svg_tree_at_depth(
        bytes: &[u8],
        max_bytes: usize,
        sub_depth: usize,
        rejected: Arc<OnceLock<ImageError>>,
        sub_count: Arc<AtomicUsize>,
        #[cfg(feature = "svg-text")] fonts: Option<Arc<PreparedSvgFonts>>,
    ) -> Result<usvg::Tree, ImageError> {
        if bytes.len() > max_bytes {
            return Err(ImageError("SVG is too large".into()));
        }
        let unzipped;
        let raw = if bytes.starts_with(&[0x1f, 0x8b]) {
            unzipped = gzip::decompress(bytes, max_bytes)?;
            unzipped.as_slice()
        } else {
            bytes
        };
        let text = std::str::from_utf8(raw).map_err(|_| ImageError("SVG is not UTF-8".into()))?;
        let max_xml_depth = if sub_depth == 0 { MAX_SVG_DEPTH } else { MAX_SUB_SVG_XML_DEPTH };
        if svg_exceeds_depth(text, max_xml_depth, max_bytes) {
            return Err(ImageError(format!("SVG exceeds maximum nesting depth of {max_xml_depth}")));
        }
        let text = color::rewrite_colors(text);
        let xml_opt = usvg::roxmltree::ParsingOptions { allow_dtd: true, nodes_limit: MAX_SVG_NODES as u32, ..Default::default() };
        let doc = usvg::roxmltree::Document::parse_with_options(&text, xml_opt)
            .map_err(|e| ImageError(format!("SVG: {e}")))?;
        budget::check_xml_budget(&doc, max_xml_depth, max_bytes)?;
        let opts = svg_options_with_fonts(
            Arc::clone(&rejected),
            sub_depth,
            sub_count,
            max_xml_depth,
            #[cfg(feature = "svg-text")]
            fonts,
        );
        let tree = usvg::Tree::from_xmltree(&doc, &opts).map_err(|e| ImageError(format!("SVG: {e}")))?;
        if let Some(err) = rejected.get() { return Err(err.clone()); }
        Ok(tree)
    }

    /// The layer's integer bounds grown by `pad` a side, or `None` when a saturating `i32` edge (an extreme bbox resvg's own layer math overflows on) cannot represent them.
    fn layer_int_rect(bbox: tiny_skia::NonZeroRect, pad: i32) -> Option<tiny_skia::IntRect> {
        let grow = u32::try_from(pad.checked_mul(2)?).ok()?;
        tiny_skia::IntRect::from_xywh(
            (bbox.x().floor() as i32).checked_sub(pad)?,
            (bbox.y().floor() as i32).checked_sub(pad)?,
            (bbox.width().ceil() as u32).max(1).checked_add(grow)?,
            (bbox.height().ceil() as u32).max(1).checked_add(grow)?,
        )
    }

    fn fit_to_rect(r: tiny_skia::IntRect, bounds: tiny_skia::IntRect) -> Option<tiny_skia::IntRect> {
        tiny_skia::IntRect::from_ltrb(
            r.left().max(bounds.left()),
            r.top().max(bounds.top()),
            r.right().min(bounds.right()),
            r.bottom().min(bounds.bottom()),
        )
    }

    /// Walks the resolved `usvg::Tree` iteratively before `resvg::render` to enforce
    /// [`MAX_SVG_NODES`], [`MAX_SIDE`] on every pattern tile and intermediate layer, and
    /// [`MAX_ALLOC`] across the output canvas, pattern tiles, isolated layers, masks, clips,
    /// embedded images, and nested SVGs.
    fn check_tree_budget(
        tree: &usvg::Tree,
        root_transform: tiny_skia::Transform,
        canvas_w: u32,
        canvas_h: u32,
        limits: ImageLimits,
    ) -> Result<(), ImageError> {
        let max_alloc = limits.max_alloc() as f64;
        let max_side = f64::from(limits.max_side());
        let mut nodes = 0usize;
        let mut bytes = f64::from(canvas_w) * f64::from(canvas_h) * 4.0;
        if !bytes.is_finite() || bytes > max_alloc {
            return Err(over_budget());
        }

        let max_bbox_for = |w: u32, h: u32| -> Option<tiny_skia::IntRect> {
            let wi = i32::try_from(w).ok()?;
            let hi = i32::try_from(h).ok()?;
            tiny_skia::IntRect::from_xywh(
                wi.checked_mul(-2)?,
                hi.checked_mul(-2)?,
                w.checked_mul(5)?,
                h.checked_mul(5)?,
            )
        };

        let mut add_bytes = |add: f64| -> Result<(), ImageError> {
            bytes += add;
            if !bytes.is_finite() || bytes > max_alloc {
                return Err(over_budget());
            }
            Ok(())
        };

        let mut stack: Vec<(&usvg::Group, tiny_skia::Transform, u32, u32)> =
            vec![(tree.root(), root_transform, canvas_w, canvas_h)];

        while let Some((group, transform, cur_w, cur_h)) = stack.pop() {
            let max_bbox = max_bbox_for(cur_w, cur_h);
            for node in group.children() {
                nodes += 1;
                if nodes > MAX_SVG_NODES {
                    return Err(ImageError(format!("SVG exceeds maximum node count of {MAX_SVG_NODES}")));
                }
                match node {
                    usvg::Node::Group(g) => {
                        let g_ts = transform.pre_concat(g.transform());
                        let (mut next_w, mut next_h) = (cur_w, cur_h);
                        if g.should_isolate()
                            && let Some(bbox) = g.layer_bounding_box().and_then(|r| r.transform(g_ts))
                            && let Some(bounds) = max_bbox
                        {
                            if !bbox.x().is_finite() || !bbox.y().is_finite() || !bbox.width().is_finite() || !bbox.height().is_finite() {
                                return Err(ImageError("SVG layer size is invalid".into()));
                            }
                            let Some(raw_ibbox) = layer_int_rect(bbox, if g.filters().is_empty() { 2 } else { 0 }) else {
                                return Err(ImageError("SVG layer bounds are out of range".into()));
                            };
                            if let Some(ibbox) = fit_to_rect(raw_ibbox, bounds) {
                                if ibbox.width() > MAX_SIDE || ibbox.height() > MAX_SIDE {
                                    return Err(ImageError("SVG layer exceeds maximum side".into()));
                                }
                                let layer_bytes = f64::from(ibbox.width()) * f64::from(ibbox.height()) * 4.0;
                                add_bytes(layer_bytes)?;
                                next_w = ibbox.width();
                                next_h = ibbox.height();
                                let mut clip_opt = g.clip_path();
                                let mut clip_steps = 0usize;
                                while let Some(clip) = clip_opt {
                                    clip_steps += 1;
                                    if clip_steps > MAX_SVG_DEPTH {
                                        return Err(ImageError("SVG clip path nesting is too deep".into()));
                                    }
                                    add_bytes(layer_bytes)?;
                                    stack.push((clip.root(), g_ts.pre_concat(clip.transform()), next_w, next_h));
                                    clip_opt = clip.clip_path();
                                }
                                let mut mask_opt = g.mask();
                                let mut mask_steps = 0usize;
                                while let Some(mask) = mask_opt {
                                    mask_steps += 1;
                                    if mask_steps > MAX_SVG_DEPTH {
                                        return Err(ImageError("SVG mask nesting is too deep".into()));
                                    }
                                    add_bytes(layer_bytes)?;
                                    stack.push((mask.root(), g_ts, next_w, next_h));
                                    mask_opt = mask.mask();
                                }
                                for filter in g.filters() {
                                    for prim in filter.primitives() {
                                        if let usvg::filter::Kind::Image(img) = prim.kind() {
                                            stack.push((img.root(), g_ts, next_w, next_h));
                                        }
                                    }
                                }
                            }
                        }
                        stack.push((g, g_ts, next_w, next_h));
                    }
                    usvg::Node::Path(p) => {
                        if !p.is_visible() {
                            continue;
                        }
                        let patterns = [
                            p.fill().and_then(|f| match f.paint() {
                                usvg::Paint::Pattern(pat) => Some(pat),
                                _ => None,
                            }),
                            p.stroke().and_then(|s| match s.paint() {
                                usvg::Paint::Pattern(pat) => Some(pat),
                                _ => None,
                            }),
                        ];
                        for pat in patterns.into_iter().flatten() {
                            let ts2 = transform.pre_concat(pat.transform());
                            let (sx, sy) = ts2.get_scale();
                            let rect = pat.rect();
                            let pw = (f64::from(rect.width()) * f64::from(sx)).round();
                            let ph = (f64::from(rect.height()) * f64::from(sy)).round();
                            if !pw.is_finite() || !ph.is_finite() || pw > max_side || ph > max_side {
                                return Err(ImageError("SVG pattern tile is too large".into()));
                            }
                            if pw >= 1.0 && ph >= 1.0 {
                                add_bytes(pw * ph * 4.0)?;
                                stack.push((pat.root(), tiny_skia::Transform::from_scale(sx, sy), pw as u32, ph as u32));
                            }
                        }
                    }
                    usvg::Node::Image(img) => {
                        if !img.is_visible() {
                            continue;
                        }
                        match img.kind() {
                            usvg::ImageKind::SVG(sub) => {
                                add_bytes(f64::from(cur_w) * f64::from(cur_h) * 4.0)?;
                                stack.push((sub.root(), transform, cur_w, cur_h));
                            }
                            usvg::ImageKind::PNG(_)
                            | usvg::ImageKind::JPEG(_)
                            | usvg::ImageKind::GIF(_)
                            | usvg::ImageKind::WEBP(_) => {
                                let sz = img.size();
                                let (iw, ih) = (f64::from(sz.width()), f64::from(sz.height()));
                                if !iw.is_finite() || !ih.is_finite() || iw > max_side || ih > max_side {
                                    return Err(ImageError("SVG embedded image is too large".into()));
                                }
                                add_bytes(iw * ih * 4.0)?;
                            }
                        }
                    }
                    usvg::Node::Text(t) => {
                        stack.push((t.flattened(), transform, cur_w, cur_h));
                    }
                }
            }
        }
        Ok(())
    }

    fn demultiply_rgba(pixmap: &tiny_skia::Pixmap) -> Vec<u8> {
        pixmap
            .pixels()
            .iter()
            .flat_map(|p| {
                let c = p.demultiply();
                [c.red(), c.green(), c.blue(), c.alpha()]
            })
            .collect()
    }

    pub(super) fn svg_preflight_dimensions(
        bytes: &[u8],
        limits: ImageLimits,
    ) -> Result<(u32, u32), ImageError> {
        let tree = svg_tree(bytes)?;
        let size = tree.size();
        let px = (size.width().max(size.height()) * 2.0)
            .ceil()
            .clamp(1.0, MAX_SVG_SIDE as f32) as u32;
        let k = px as f32 / size.width().max(size.height());
        let (w, h) = (
            ((size.width() * k).round() as u32).clamp(1, px),
            ((size.height() * k).round() as u32).clamp(1, px),
        );
        if !limits.fits(w, h, 4) {
            return Err(over_budget());
        }
        Ok((w, h))
    }

    pub(super) fn svg_rgba_with_size(bytes: &[u8], px: u32) -> Result<(u32, u32, [f32; 2], Vec<u8>), ImageError> {
        svg_rgba_with_size_and_limits(bytes, px, ImageLimits::new())
    }

    fn render_tree_rgba_with_size_and_limits(
        tree: &usvg::Tree,
        px: u32,
        limits: ImageLimits,
    ) -> Result<(u32, u32, [f32; 2], Vec<u8>), ImageError> {
        let size = tree.size();
        let intrinsic = [size.width(), size.height()];
        let px = if px == 0 {
            (size.width().max(size.height()) * 2.0).ceil().clamp(1.0, MAX_SVG_SIDE as f32) as u32
        } else {
            px.min(MAX_SVG_SIDE)
        };
        let k = px as f32 / size.width().max(size.height());
        let (w, h) = (
            ((size.width() * k).round() as u32).clamp(1, px),
            ((size.height() * k).round() as u32).clamp(1, px),
        );
        if !limits.fits(w, h, 4) {
            return Err(over_budget());
        }
        let t = tiny_skia::Transform::from_scale(k, k);
        check_tree_budget(tree, t, w, h, limits)?;
        let mut pixmap = tiny_skia::Pixmap::new(w, h).ok_or_else(|| ImageError("empty SVG".into()))?;
        resvg::render(tree, t, &mut pixmap.as_mut());
        Ok((w, h, intrinsic, demultiply_rgba(&pixmap)))
    }

    pub(super) fn svg_rgba_with_size_and_limits(
        bytes: &[u8],
        px: u32,
        limits: ImageLimits,
    ) -> Result<(u32, u32, [f32; 2], Vec<u8>), ImageError> {
        let tree = svg_tree(bytes)?;
        render_tree_rgba_with_size_and_limits(&tree, px, limits)
    }

    #[cfg(feature = "svg-text")]
    pub(super) fn svg_rgba_with_options(
        bytes: &[u8],
        options: &SvgRasterOptions,
    ) -> Result<(u32, u32, Vec<u8>), ImageError> {
        let fonts = PreparedSvgFonts::from_options(options)?.map(Arc::new);
        let rejected = Arc::new(OnceLock::new());
        let sub_count = Arc::new(AtomicUsize::new(0));
        let tree = svg_tree_at_depth(bytes, MAX_SVG_BYTES, 0, rejected, sub_count, fonts)?;
        let (w, h, _, rgba) =
            render_tree_rgba_with_size_and_limits(&tree, options.max_side(), options.limits_value())?;
        Ok((w, h, rgba))
    }

    #[cfg(not(feature = "svg-text"))]
    pub(super) fn svg_rgba_with_options(
        bytes: &[u8],
        options: &SvgRasterOptions,
    ) -> Result<(u32, u32, Vec<u8>), ImageError> {
        let (w, h, _, rgba) =
            svg_rgba_with_size_and_limits(bytes, options.max_side(), options.limits_value())?;
        Ok((w, h, rgba))
    }

    pub(super) fn svg_rgba(bytes: &[u8], px: u32) -> Result<(u32, u32, Vec<u8>), ImageError> {
        let (w, h, _, rgba) = svg_rgba_with_size(bytes, px)?;
        Ok((w, h, rgba))
    }

    pub(super) fn svg_rgba_cover(bytes: &[u8], px: u32) -> Result<Vec<u8>, ImageError> {
        if px == 0 || px > MAX_SVG_SIDE {
            return Err(ImageError("invalid SVG raster size".into()));
        }
        let tree = svg_tree(bytes)?;
        let size = tree.size();
        let k = px as f32 / size.width().min(size.height());
        let t = tiny_skia::Transform::from_row(
            k,
            0.0,
            0.0,
            k,
            (px as f32 - size.width() * k) / 2.0,
            (px as f32 - size.height() * k) / 2.0,
        );
        check_tree_budget(&tree, t, px, px, ImageLimits::new())?;
        let mut pixmap = tiny_skia::Pixmap::new(px, px).ok_or_else(|| ImageError("empty SVG".into()))?;
        resvg::render(&tree, t, &mut pixmap.as_mut());
        Ok(demultiply_rgba(&pixmap))
    }
}

/// An SVG scaled to fit `px` square, keeping its aspect ratio, as straight-alpha sRGB RGBA8.
/// `px == 0` rasterizes at twice the drawing's own size; every raster side is capped at 4096 px.
#[cfg(feature = "svg")]
#[doc(hidden)]
pub fn svg_rgba(bytes: &[u8], px: u32) -> Result<(u32, u32, Vec<u8>), ImageError> {
    imp::svg_rgba(bytes, px)
}

/// The refusal every SVG entry point returns when built without the `svg` feature.
#[cfg(not(feature = "svg"))]
#[cold]
#[inline(never)]
fn needs_svg_feature() -> ImageError {
    ImageError("SVG images need rune's `svg` feature".into())
}

#[cfg(not(feature = "svg"))]
#[doc(hidden)]
pub fn svg_rgba(_: &[u8], _: u32) -> Result<(u32, u32, Vec<u8>), ImageError> {
    Err(needs_svg_feature())
}

/// Like [`svg_rgba`], also returning the SVG document's resolved intrinsic CSS-pixel dimensions
/// `[width, height]` from `usvg::Tree::size`.
#[cfg(feature = "svg")]
pub(crate) fn svg_rgba_with_size(bytes: &[u8], px: u32) -> Result<(u32, u32, [f32; 2], Vec<u8>), ImageError> {
    imp::svg_rgba_with_size(bytes, px)
}

#[cfg(not(feature = "svg"))]
pub(crate) fn svg_rgba_with_size(_: &[u8], _: u32) -> Result<(u32, u32, [f32; 2], Vec<u8>), ImageError> {
    Err(needs_svg_feature())
}

/// Pre-flights an SVG or SVGZ document's default rasterized pixel dimensions `(w, h)` against
/// `limits` without allocating a pixmap or rasterizing.
#[cfg(feature = "svg")]
pub(crate) fn svg_preflight_dimensions(
    bytes: &[u8],
    limits: crate::ImageLimits,
) -> Result<(u32, u32), ImageError> {
    imp::svg_preflight_dimensions(bytes, limits)
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser", not(feature = "svg")))]
pub(crate) fn svg_preflight_dimensions(
    bytes: &[u8],
    limits: crate::ImageLimits,
) -> Result<(u32, u32), ImageError> {
    header::probe_dimensions(bytes, limits)
}

#[cfg(all(not(feature = "svg"), not(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))))]
pub(crate) fn svg_preflight_dimensions(
    _: &[u8],
    _: crate::ImageLimits,
) -> Result<(u32, u32), ImageError> {
    Err(needs_svg_feature())
}

#[cfg(feature = "svg")]
pub(crate) fn svg_rgba_with_size_and_limits(
    bytes: &[u8],
    px: u32,
    limits: crate::ImageLimits,
) -> Result<(u32, u32, [f32; 2], Vec<u8>), ImageError> {
    imp::svg_rgba_with_size_and_limits(bytes, px, limits)
}

#[cfg(not(feature = "svg"))]
pub(crate) fn svg_rgba_with_size_and_limits(
    _: &[u8],
    _: u32,
    _: crate::ImageLimits,
) -> Result<(u32, u32, [f32; 2], Vec<u8>), ImageError> {
    Err(needs_svg_feature())
}

/// An SVG centre-cropped to fill `px` square (`object-fit: cover`), as straight-alpha sRGB RGBA8,
/// decoded through the same sandboxed `usvg` options as [`crate::ImageCache`].
#[cfg(feature = "svg")]
pub fn svg_rgba_cover(bytes: &[u8], px: u32) -> Result<Vec<u8>, ImageError> {
    imp::svg_rgba_cover(bytes, px)
}

#[cfg(not(feature = "svg"))]
pub fn svg_rgba_cover(_: &[u8], _: u32) -> Result<Vec<u8>, ImageError> {
    Err(needs_svg_feature())
}

/// The refusal [`svg_rgba_with_options`] returns when font bytes or a fallback family are
/// supplied without the opt-in `svg-text` feature.
#[cfg(all(feature = "svg", not(feature = "svg-text")))]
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
/// and fallback family names are loaded into an isolated font database with zero host OS fonts;
/// when built with `svg` alone, vector-only options succeed and any text font options return an
/// [`ImageError`] naming `svg-text`.
pub fn svg_rgba_with_options(
    bytes: &[u8],
    options: &SvgRasterOptions,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    #[cfg(not(feature = "svg"))]
    {
        let _ = (bytes, options);
        Err(needs_svg_feature())
    }
    #[cfg(all(feature = "svg", not(feature = "svg-text")))]
    {
        if options.has_text_options() {
            return Err(needs_svg_text_feature());
        }
        imp::svg_rgba_with_options(bytes, options)
    }
    #[cfg(feature = "svg-text")]
    {
        imp::svg_rgba_with_options(bytes, options)
    }
}

#[cfg(all(test, feature = "svg", feature = "png"))]
#[path = "svg_tests.rs"]
mod tests;

#[cfg(all(test, feature = "svg-text"))]
#[path = "svg_text_tests.rs"]
mod text_tests;

#[cfg(all(test, feature = "svg", feature = "native-svg"))]
#[path = "svg/diff_tests.rs"]
mod diff_tests;
