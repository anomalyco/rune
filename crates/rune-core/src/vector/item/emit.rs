//! Paints a [`VectorShape`] into a [`VectorSink`]: samples its geometry once, then emits its fill
//! and stroke in paint order.

use std::borrow::Cow;

use crate::shape::{Area, Path, Subpath};
use crate::vector::morph::{ellipse_path, rounded_rect_path, trim_path};
use crate::vector::sink::VectorSink;
use crate::vector::style::VectorStroke;
use crate::vector::transform::Affine2;

use super::{VectorGeometry, VectorShape, clamp_alpha};

const ALPHA_EPS: f32 = 1e-4;

/// A shape's geometry sampled at one time.
enum Sampled<'a> {
    Path(Cow<'a, Path>),
    Area(&'a Area),
    /// `[x, y, width, height]` and corner radii `[tl, tr, br, bl]`.
    Rect([f32; 4], [f32; 4]),
}

impl VectorShape {
    pub(in crate::vector) fn evaluate(
        &self,
        t: f64,
        parent_xform: Affine2,
        parent_opacity: f32,
        sink: &mut impl VectorSink,
    ) {
        if !self.visible || (self.fill.is_none() && self.stroke.is_none()) {
            return;
        }
        let node_opacity = parent_opacity * clamp_alpha(self.opacity.sample(t));
        if node_opacity <= ALPHA_EPS {
            return;
        }
        let world = parent_xform.concat(self.transform.sample(t).to_affine());
        if !world.is_finite() {
            return;
        }

        let geometry = match &self.geometry {
            VectorGeometry::Path(path) => Sampled::Path(Cow::Borrowed(path)),
            VectorGeometry::Area(area) => Sampled::Area(area),
            VectorGeometry::Morph(m) => Sampled::Path(Cow::Owned(m.sample(t))),
            VectorGeometry::Rect {
                origin,
                size,
                radii,
            } => {
                let ([x, y], [w, h]) = (origin.sample(t), size.sample(t));
                Sampled::Rect([x, y, w, h], radii.sample(t))
            }
            VectorGeometry::Ellipse { center, radius } => {
                Sampled::Path(Cow::Owned(ellipse_path(center.sample(t), radius.sample(t))))
            }
        };
        if self.stroke_first {
            self.emit_stroke(t, world, node_opacity, &geometry, sink);
        }
        self.emit_fill(t, world, node_opacity, &geometry, sink);
        if !self.stroke_first {
            self.emit_stroke(t, world, node_opacity, &geometry, sink);
        }
    }

    fn emit_fill(
        &self,
        t: f64,
        world: Affine2,
        node_opacity: f32,
        geometry: &Sampled<'_>,
        sink: &mut impl VectorSink,
    ) {
        let Some(fill) = &self.fill else { return };
        let opacity = node_opacity * clamp_alpha(fill.opacity.sample(t));
        if opacity <= ALPHA_EPS {
            return;
        }
        let (aa, paint) = (fill.anti_alias, fill.paint.sample(t));
        match geometry {
            Sampled::Path(path) => sink.fill_path(path, fill.rule, aa, paint, world, opacity),
            Sampled::Area(area) => sink.fill_area(area, aa, paint, world, opacity),
            Sampled::Rect(rect, radii) => sink.fill_rect(*rect, *radii, aa, paint, world, opacity),
        }
    }

    fn emit_stroke(
        &self,
        t: f64,
        world: Affine2,
        node_opacity: f32,
        geometry: &Sampled<'_>,
        sink: &mut impl VectorSink,
    ) {
        let Some(stroke) = &self.stroke else { return };
        let opacity = node_opacity * clamp_alpha(stroke.opacity.sample(t));
        if opacity <= ALPHA_EPS {
            return;
        }
        let width = stroke.width.sample(t);
        if !width.is_finite() || width <= 0.0 {
            return;
        }
        let color = stroke.color.sample(t);
        let ts = stroke.trim_start.sample(t);
        let te = stroke.trim_end.sample(t);
        let to = stroke.trim_offset.sample(t);
        let full = VectorStroke::is_full_trim(ts, te);

        let owned;
        let base_path: &Path = match geometry {
            Sampled::Path(path) => path,
            Sampled::Area(area) => {
                let closed = |c: &Vec<_>| Subpath {
                    points: c.clone(),
                    closed: true,
                };
                owned = Path {
                    subpaths: area.contours().iter().map(closed).collect(),
                };
                &owned
            }
            Sampled::Rect(rect, radii) => {
                owned = rounded_rect_path(*rect, *radii);
                &owned
            }
        };

        let trimmed = (!full).then(|| trim_path(base_path, ts, te, to));
        if trimmed.as_ref().is_some_and(|p| p.subpaths.is_empty()) {
            return;
        }
        let path = trimmed.as_ref().unwrap_or(base_path);
        let scale = stroke.scale_width;
        if stroke.is_styled() {
            let style = stroke.resolved_style(t);
            sink.stroke_path_styled(path, width, &style, color, scale, world, opacity);
        } else {
            sink.stroke_path(path, width, stroke.cap, color, scale, world, opacity);
        }
    }
}
