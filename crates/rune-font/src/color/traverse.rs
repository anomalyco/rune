use alloc::vec;
use alloc::vec::Vec;

use super::brush::{MaybeBrush, resolve_brush, sin_cos_pi, tan_pi};
use super::{
    Affine2D, Brush, ClipBox, ColorStop, Colr, CompositeMode, MAX_COLR_DEPTH, Paint, PaintRef,
};
use crate::be::{F2Dot14, GlyphId, tags};
use crate::error::FontError;
use crate::glyf::GlyphScratch;
use crate::outline::{OutlineSink, Rect, outline_glyph};
use crate::sfnt::FontRef;

/// Maximum number of `COLR` v1 `Paint` nodes decoded in a single traversal.
///
/// Guards against exponential fan-out in shared acyclic diamond paint graphs while staying
/// comfortably above real-world color emoji glyphs (matching `skrifa`).
pub const MAX_COLR_NODES: u32 = 16_384;

/// Callback sink driven by [`Colr::paint_glyph`] for `COLR` v0 and v1 glyphs in y-up font units.
///
/// Matches `skrifa::color::ColorPainter` semantics: every `push_*` is paired with a matching
/// `pop_*`, including when traversal returns an error.
pub trait ColorPainter {
    /// Concatenates `transform` onto the current transformation matrix stack.
    fn push_transform(&mut self, transform: Affine2D);
    /// Restores the transformation matrix from before the matching [`Self::push_transform`].
    fn pop_transform(&mut self);
    /// Intersects the active clip region with the unscaled outline of `glyph_id`.
    fn push_clip_glyph(&mut self, glyph_id: GlyphId);
    /// Intersects the active clip region with `clip_box` in y-up font units.
    fn push_clip_box(&mut self, clip_box: ClipBox);
    /// Restores the clip region from before the matching clip push.
    fn pop_clip(&mut self);
    /// Fills the current clip region with `brush`.
    fn fill(&mut self, brush: Brush<'_>);
    /// Combined clip-glyph and fill fast path for `COLR` v0 layers and `PaintGlyph` nodes whose
    /// child is a `(transform)* brush` chain.
    fn fill_glyph(
        &mut self,
        glyph_id: GlyphId,
        brush_transform: Option<Affine2D>,
        brush: Brush<'_>,
    ) {
        self.push_clip_glyph(glyph_id);
        if let Some(transform) = brush_transform {
            self.push_transform(transform);
            self.fill(brush);
            self.pop_transform();
        } else {
            self.fill(brush);
        }
        self.pop_clip();
    }
    /// Opens an isolated compositing layer merged with `composite_mode` on [`Self::pop_layer`].
    fn push_layer(&mut self, composite_mode: CompositeMode);
    /// Pops and merges the most recently pushed compositing layer.
    fn pop_layer(&mut self);
}

struct VisitStack {
    refs: [PaintRef; MAX_COLR_DEPTH],
    len: usize,
}

impl VisitStack {
    const fn new() -> Self {
        Self {
            refs: [PaintRef::new(0); MAX_COLR_DEPTH],
            len: 0,
        }
    }

    fn push(&mut self, paint: PaintRef) -> Result<(), FontError> {
        for &active in &self.refs[..self.len] {
            if active == paint {
                return Err(FontError::CompositeDepthExceeded);
            }
        }
        if self.len >= MAX_COLR_DEPTH {
            return Err(FontError::CompositeDepthExceeded);
        }
        self.refs[self.len] = paint;
        self.len += 1;
        Ok(())
    }

    fn pop(&mut self) {
        self.len = self.len.saturating_sub(1);
    }

    fn truncate(&mut self, len: usize) {
        if len < self.len {
            self.len = len;
        }
    }
}

struct Traverser<'a, 'b, 'p> {
    colr: &'b Colr<'a>,
    coords: &'b [F2Dot14],
    painter: &'b mut (dyn ColorPainter + 'p),
    stops: Vec<ColorStop>,
    stack: VisitStack,
    nodes_left: u32,
}

impl<'a> Traverser<'a, '_, '_> {
    fn decode(&mut self, paint_ref: PaintRef) -> Result<Paint<'a>, FontError> {
        self.nodes_left = self
            .nodes_left
            .checked_sub(1)
            .ok_or(FontError::CompositeDepthExceeded)?;
        self.colr.v1_paint(paint_ref, self.coords)
    }

    fn enter_and_decode(&mut self, paint_ref: PaintRef) -> Result<Paint<'a>, FontError> {
        self.stack.push(paint_ref)?;
        self.decode(paint_ref)
    }

    fn visit(&mut self, paint_ref: PaintRef) -> Result<(), FontError> {
        self.stack.push(paint_ref)?;
        let result = self.decode(paint_ref).and_then(|p| self.visit_decoded(p));
        self.stack.pop();
        result
    }

    fn visit_decoded(&mut self, paint: Paint<'a>) -> Result<(), FontError> {
        match paint {
            Paint::ColrLayers {
                first_layer_index,
                num_layers,
            } => {
                for i in 0..num_layers as u32 {
                    let idx = first_layer_index
                        .checked_add(i)
                        .ok_or(FontError::Overflow)?;
                    let layer_ref = self
                        .colr
                        .v1_layer(idx)
                        .ok_or(FontError::InvalidTable(tags::COLR))?;
                    self.visit(layer_ref)?;
                }
                Ok(())
            }
            Paint::Solid { .. }
            | Paint::LinearGradient { .. }
            | Paint::RadialGradient { .. }
            | Paint::SweepGradient { .. } => {
                if let MaybeBrush::Some(brush) = resolve_brush(paint, self.coords, &mut self.stops)?
                {
                    self.painter.fill(brush);
                }
                Ok(())
            }
            Paint::Glyph {
                paint: child_ref,
                glyph,
            } => {
                let saved_len = self.stack.len;
                let mut brush_transform: Option<Affine2D> = None;
                let mut next_paint = match self.enter_and_decode(child_ref) {
                    Ok(p) => p,
                    Err(err) => {
                        self.stack.truncate(saved_len);
                        return Err(err);
                    }
                };
                while let Some((transform, inner_ref)) = paint_as_transform(next_paint) {
                    brush_transform = Some(match brush_transform {
                        Some(existing) => existing.concat(transform),
                        None => transform,
                    });
                    next_paint = match self.enter_and_decode(inner_ref) {
                        Ok(p) => p,
                        Err(err) => {
                            self.stack.truncate(saved_len);
                            return Err(err);
                        }
                    };
                }
                match resolve_brush(next_paint, self.coords, &mut self.stops) {
                    Ok(MaybeBrush::Some(brush)) => {
                        self.painter.fill_glyph(glyph, brush_transform, brush);
                        self.stack.truncate(saved_len);
                        return Ok(());
                    }
                    Ok(MaybeBrush::NonRendering) => {
                        self.stack.truncate(saved_len);
                        return Ok(());
                    }
                    Ok(MaybeBrush::None) => {}
                    Err(err) => {
                        self.stack.truncate(saved_len);
                        return Err(err);
                    }
                }
                self.painter.push_clip_glyph(glyph);
                if let Some(transform) = brush_transform {
                    self.painter.push_transform(transform);
                }
                let result = self.visit_decoded(next_paint);
                if brush_transform.is_some() {
                    self.painter.pop_transform();
                }
                self.painter.pop_clip();
                self.stack.truncate(saved_len);
                result
            }
            Paint::ColrGlyph { glyph } => {
                let target_ref = self
                    .colr
                    .v1_paint_ref(glyph)
                    .ok_or(FontError::InvalidGlyphId)?;
                let clip_box = self.colr.v1_clip_box(glyph, self.coords);
                if let Some(rect) = clip_box {
                    self.painter.push_clip_box(rect);
                }
                let result = self.visit(target_ref);
                if clip_box.is_some() {
                    self.painter.pop_clip();
                }
                result
            }
            Paint::Transform { .. }
            | Paint::Translate { .. }
            | Paint::Scale { .. }
            | Paint::Rotate { .. }
            | Paint::Skew { .. } => {
                let (transform, child_ref) =
                    paint_as_transform(paint).ok_or(FontError::InvalidTable(tags::COLR))?;
                self.painter.push_transform(transform);
                let result = self.visit(child_ref);
                self.painter.pop_transform();
                result
            }
            Paint::Composite {
                source,
                mode,
                backdrop,
            } => {
                self.painter.push_layer(CompositeMode::SrcOver);
                let backdrop_res = self.visit(backdrop);
                if backdrop_res.is_err() {
                    self.painter.pop_layer();
                    return backdrop_res;
                }
                self.painter.push_layer(mode);
                let source_res = self.visit(source);
                self.painter.pop_layer();
                self.painter.pop_layer();
                source_res
            }
        }
    }
}

impl<'a> Colr<'a> {
    /// Traverses `gid` in this `COLR` table (preferring v1 over v0) at normalized `coords`,
    /// driving `painter` in y-up font units.
    ///
    /// Returns `Ok(true)` when a `COLR` entry was found and painted, `Ok(false)` when `gid` has
    /// no `COLR` entry, and `Err(FontError::CompositeDepthExceeded)` on cycles, depth exceeding
    /// [`MAX_COLR_DEPTH`], or node visits exceeding [`MAX_COLR_NODES`].
    pub fn paint(
        &self,
        gid: GlyphId,
        coords: &[F2Dot14],
        painter: &mut dyn ColorPainter,
    ) -> Result<bool, FontError> {
        if let Some(root) = self.v1_paint_ref(gid) {
            let clip_box = self.v1_clip_box(gid, coords);
            if let Some(rect) = clip_box {
                painter.push_clip_box(rect);
            }
            let mut traverser = Traverser {
                colr: self,
                coords,
                painter,
                stops: Vec::new(),
                stack: VisitStack::new(),
                nodes_left: MAX_COLR_NODES,
            };
            let result = traverser.visit(root);
            if clip_box.is_some() {
                painter.pop_clip();
            }
            return result.map(|()| true);
        }
        if let Some(layers) = self.v0_layers(gid) {
            for layer in layers {
                painter.fill_glyph(
                    layer.glyph,
                    None,
                    Brush::Solid {
                        palette_index: layer.palette_index,
                        alpha: 1.0,
                    },
                );
            }
            return Ok(true);
        }
        Ok(false)
    }

    /// Parses the font's `COLR` table and paints `gid` at normalized `coords` into `painter`.
    ///
    /// Returns `Ok(false)` when `font` has no `COLR` table or `gid` has no `COLR` entry.
    pub fn paint_glyph(
        font: &FontRef<'a>,
        gid: GlyphId,
        coords: &[F2Dot14],
        painter: &mut dyn ColorPainter,
    ) -> Result<bool, FontError> {
        let Some(colr) = font.colr()? else {
            return Ok(false);
        };
        colr.paint(gid, coords, painter)
    }

    /// Returns the y-up bounding box of `gid` scaled to `ppem` (or in unscaled font units when
    /// `ppem` is `None`), preferring the `COLR` v1 `ClipBox` and otherwise accumulating the
    /// transformed outline bounds of painted `COLR` v1/v0 layers.
    pub fn glyph_bounds(
        font: &FontRef<'a>,
        gid: GlyphId,
        ppem: Option<f32>,
        coords: &[F2Dot14],
    ) -> Option<Rect> {
        let colr = font.colr().ok()??;
        let scale = match ppem {
            Some(size) => {
                if !size.is_finite() || size <= 0.0 {
                    return None;
                }
                let upem = font.head().ok()?.units_per_em as f32;
                if upem <= 0.0 {
                    return None;
                }
                size / upem
            }
            None => 1.0,
        };
        if colr.v1_paint_ref(gid).is_some() {
            if let Some(cb) = colr.v1_clip_box(gid, coords) {
                let (x_min, y_min) = (cb.x_min * scale, cb.y_min * scale);
                let (x_max, y_max) = (cb.x_max * scale, cb.y_max * scale);
                return (x_min.is_finite()
                    && y_min.is_finite()
                    && x_max.is_finite()
                    && y_max.is_finite())
                .then_some(Rect {
                    x_min,
                    y_min,
                    x_max,
                    y_max,
                });
            }
        }
        let mut bp = BoundsPainter {
            font,
            coords,
            scratch: GlyphScratch::new(),
            transforms: vec![Affine2D {
                xx: scale,
                yy: scale,
                ..Affine2D::IDENTITY
            }],
            bounds: None,
        };
        colr.paint(gid, coords, &mut bp)
            .ok()?
            .then_some(bp.bounds)
            .flatten()
    }
}

fn paint_as_transform(paint: Paint<'_>) -> Option<(Affine2D, PaintRef)> {
    match paint {
        Paint::Transform { paint, affine } => Some((affine, paint)),
        Paint::Translate { paint, dx, dy } => Some((
            Affine2D {
                dx,
                dy,
                ..Affine2D::IDENTITY
            },
            paint,
        )),
        Paint::Scale {
            paint,
            sx,
            sy,
            cx,
            cy,
        } => Some((
            Affine2D {
                xx: sx,
                yx: 0.0,
                xy: 0.0,
                yy: sy,
                dx: cx - sx * cx,
                dy: cy - sy * cy,
            },
            paint,
        )),
        Paint::Rotate {
            paint,
            angle,
            cx,
            cy,
        } => {
            let (sin_v, cos_v) = sin_cos_pi(angle);
            Some((
                Affine2D {
                    xx: cos_v,
                    yx: sin_v,
                    xy: -sin_v,
                    yy: cos_v,
                    dx: sin_v * cy + (1.0 - cos_v) * cx,
                    dy: -sin_v * cx + (1.0 - cos_v) * cy,
                },
                paint,
            ))
        }
        Paint::Skew {
            paint,
            x_skew,
            y_skew,
            cx,
            cy,
        } => {
            let (tan_x, tan_y) = (tan_pi(x_skew), tan_pi(y_skew));
            Some((
                Affine2D {
                    xx: 1.0,
                    yx: tan_y,
                    xy: -tan_x,
                    yy: 1.0,
                    dx: tan_x * cy,
                    dy: -tan_y * cx,
                },
                paint,
            ))
        }
        _ => None,
    }
}

fn include_point(bbox: &mut Option<Rect>, x: f32, y: f32) {
    if !x.is_finite() || !y.is_finite() {
        return;
    }
    *bbox = Some(match *bbox {
        Some(r) => Rect {
            x_min: r.x_min.min(x),
            y_min: r.y_min.min(y),
            x_max: r.x_max.max(x),
            y_max: r.y_max.max(y),
        },
        None => Rect {
            x_min: x,
            y_min: y,
            x_max: x,
            y_max: y,
        },
    });
}

struct BoundsPen {
    transform: Affine2D,
    bounds: Option<Rect>,
}

impl BoundsPen {
    #[inline]
    fn add(&mut self, x: f32, y: f32) {
        let (px, py) = self.transform.apply(x, y);
        include_point(&mut self.bounds, px, py);
    }
}

impl OutlineSink for BoundsPen {
    #[inline]
    fn move_to(&mut self, x: f32, y: f32) {
        self.add(x, y);
    }
    #[inline]
    fn line_to(&mut self, x: f32, y: f32) {
        self.add(x, y);
    }
    #[inline]
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.add(cx, cy);
        self.add(x, y);
    }
    #[inline]
    fn curve_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        self.add(c1x, c1y);
        self.add(c2x, c2y);
        self.add(x, y);
    }
    #[inline]
    fn close(&mut self) {}
}

struct BoundsPainter<'a> {
    font: &'a FontRef<'a>,
    coords: &'a [F2Dot14],
    scratch: GlyphScratch,
    transforms: Vec<Affine2D>,
    bounds: Option<Rect>,
}

impl BoundsPainter<'_> {
    #[inline]
    fn current(&self) -> Affine2D {
        self.transforms
            .last()
            .copied()
            .unwrap_or(Affine2D::IDENTITY)
    }

    fn include_glyph(&mut self, glyph_id: GlyphId) {
        let mut pen = BoundsPen {
            transform: self.current(),
            bounds: self.bounds,
        };
        outline_glyph(
            self.font,
            glyph_id,
            self.coords,
            &mut self.scratch,
            &mut pen,
        )
        .ok();
        self.bounds = pen.bounds;
    }
}

impl ColorPainter for BoundsPainter<'_> {
    fn push_transform(&mut self, transform: Affine2D) {
        let next = self.current().concat(transform);
        self.transforms.push(next);
    }
    fn pop_transform(&mut self) {
        if self.transforms.len() > 1 {
            self.transforms.pop();
        }
    }
    fn push_clip_glyph(&mut self, glyph_id: GlyphId) {
        self.include_glyph(glyph_id);
    }
    fn push_clip_box(&mut self, clip_box: ClipBox) {
        let t = self.current();
        for (x, y) in [
            (clip_box.x_min, clip_box.y_min),
            (clip_box.x_max, clip_box.y_min),
            (clip_box.x_max, clip_box.y_max),
            (clip_box.x_min, clip_box.y_max),
        ] {
            let (px, py) = t.apply(x, y);
            include_point(&mut self.bounds, px, py);
        }
    }
    fn pop_clip(&mut self) {}
    fn fill(&mut self, _brush: Brush<'_>) {}
    fn fill_glyph(&mut self, glyph_id: GlyphId, _: Option<Affine2D>, _: Brush<'_>) {
        self.include_glyph(glyph_id);
    }
    fn push_layer(&mut self, _: CompositeMode) {}
    fn pop_layer(&mut self) {}
}
