//! Renderer-agnostic output seam ([`VectorSink`]) and built-in GPU [`Shape`] backend
//! ([`ShapeSink`]).

use crate::color::Color;
use crate::shape::{
    Area, FillRule, Gradient as ShapeGradient, LineCap, Op, Path, Shape, rounded_rect_points,
};

use super::transform::Affine2;

const ALPHA_EPS: f32 = 1e-4;

#[inline]
fn clamp_alpha(a: f32) -> f32 {
    if a.is_finite() { a.clamp(0.0, 1.0) } else { 0.0 }
}

/// Evaluated fill paint delivered to a [`VectorSink`].
#[derive(Clone, Debug, PartialEq)]
pub enum ResolvedPaint {
    /// Solid linear-sRGB colour with straight alpha.
    Solid(Color),
    /// Linear or radial gradient in local shape coordinates (before `world_transform`).
    Gradient(ShapeGradient),
}

impl ResolvedPaint {
    /// Returns a copy whose alpha is multiplied by `opacity` (clamped to `0.0..=1.0`).
    pub fn with_opacity(self, opacity: f32) -> Self {
        let o = clamp_alpha(opacity);
        match self {
            Self::Solid(c) => Self::Solid(Color { a: clamp_alpha(c.a) * o, ..c }),
            Self::Gradient(g) => Self::Gradient(g.with_alpha(o)),
        }
    }

    /// True when the paint contributes zero visible coverage.
    pub fn is_invisible(&self) -> bool {
        match self {
            Self::Solid(c) => !c.a.is_finite() || c.a <= ALPHA_EPS,
            Self::Gradient(g) => {
                g.is_empty() || g.stops().iter().all(|&(_, c)| !c.a.is_finite() || c.a <= ALPHA_EPS)
            }
        }
    }
}

/// Renderer-agnostic visitor receiving evaluated vector primitives in painter order.
///
/// [`ShapeSink`] lowers these calls onto Rune's resolution-independent GPU uber-quad [`Shape`]
/// pipeline. Future vector backends (such as a dedicated sparse-strip GPU pass) can implement
/// `VectorSink` without modifying [`VectorScene`](super::VectorScene) or animation tracks.
pub trait VectorSink {
    /// Called once before any scene node is emitted.
    fn begin_scene(&mut self, _view_box: [f32; 2]) {}

    /// Called when entering a visible group with its composed world transform and accumulated
    /// opacity (`0.0..=1.0`).
    fn begin_group(&mut self, _world_transform: Affine2, _opacity: f32) {}

    /// Called when exiting a group started by [`Self::begin_group`].
    fn end_group(&mut self) {}

    /// Fills a flattened [`Path`] expressed in local shape coordinates.
    fn fill_path(
        &mut self,
        path: &Path,
        rule: FillRule,
        anti_alias: bool,
        paint: ResolvedPaint,
        world_transform: Affine2,
        opacity: f32,
    );

    /// Fills a pre-triangulated [`Area`] expressed in local shape coordinates.
    fn fill_area(
        &mut self,
        area: &Area,
        anti_alias: bool,
        paint: ResolvedPaint,
        world_transform: Affine2,
        opacity: f32,
    );

    /// Fills `rect = [x, y, width, height]` with per-corner `radii = [tl, tr, br, bl]` in local
    /// coordinates. Backends may fast-path axis-aligned positive transforms without triangulation.
    fn fill_rect(
        &mut self,
        rect: [f32; 4],
        radii: [f32; 4],
        anti_alias: bool,
        paint: ResolvedPaint,
        world_transform: Affine2,
        opacity: f32,
    );

    /// Strokes a flattened [`Path`] (already trimmed when a stroke trim track is configured) in
    /// local shape coordinates. When `scale_width` is `true`, backends scale `width` by
    /// `world_transform.stroke_scale()`.
    #[allow(clippy::too_many_arguments)]
    fn stroke_path(
        &mut self,
        path: &Path,
        width: f32,
        cap: LineCap,
        color: Color,
        scale_width: bool,
        world_transform: Affine2,
        opacity: f32,
    );

    /// Called once after all scene nodes have been emitted.
    fn end_scene(&mut self) {}
}

/// [`VectorSink`] implementation emitting resolution-independent operations into a [`Shape`].
///
/// Clears no existing ops by itself unless the caller clears `out` beforehand (see
/// [`VectorScene::sample_into`](super::VectorScene::sample_into) for automatic buffer reuse).
/// Uses zero-triangulation `Op::Rect` / `Op::RectGradient` fast paths for axis-aligned positive
/// transforms and reuses pre-triangulated [`Area`] meshes via [`Area::transformed`].
pub struct ShapeSink<'a> {
    out: &'a mut Shape,
    apply_view_box: bool,
}

impl<'a> ShapeSink<'a> {
    /// Creates a sink writing into `out` and populating `out.view_box` from the scene's view box.
    #[inline]
    pub fn new(out: &'a mut Shape) -> Self {
        Self { out, apply_view_box: true }
    }

    /// Creates a sink writing into `out` without overwriting `out.view_box` (used when an
    /// explicit viewport placement transform already maps coordinates into element points).
    #[inline]
    pub fn without_view_box(out: &'a mut Shape) -> Self {
        Self { out, apply_view_box: false }
    }

    /// Borrows the underlying [`Shape`].
    #[inline]
    pub fn shape(&self) -> &Shape {
        self.out
    }
}

impl VectorSink for ShapeSink<'_> {
    fn begin_scene(&mut self, view_box: [f32; 2]) {
        if self.apply_view_box
            && view_box[0].is_finite()
            && view_box[1].is_finite()
            && view_box[0] > 0.0
            && view_box[1] > 0.0
        {
            self.out.view_box = Some(view_box);
        }
    }

    fn fill_path(
        &mut self,
        path: &Path,
        rule: FillRule,
        anti_alias: bool,
        paint: ResolvedPaint,
        world_transform: Affine2,
        opacity: f32,
    ) {
        let opacity = clamp_alpha(opacity);
        if opacity <= ALPHA_EPS || !world_transform.is_finite() {
            return;
        }
        let paint = paint.with_opacity(opacity);
        if paint.is_invisible() {
            return;
        }
        let identity = world_transform.is_identity();
        let contours: Vec<Vec<[f32; 2]>> = path
            .subpaths
            .iter()
            .filter(|sub| sub.points.len() >= 3)
            .map(|sub| {
                if identity {
                    sub.points.clone()
                } else {
                    sub.points.iter().map(|&p| world_transform.transform_point(p)).collect()
                }
            })
            .collect();
        if contours.is_empty() {
            return;
        }
        match paint {
            ResolvedPaint::Solid(color) => {
                self.out.ops.push(Op::FillCompound { contours, rule, color, anti_alias });
            }
            ResolvedPaint::Gradient(gradient) => {
                let transformed = gradient.transformed(world_transform.0);
                if !transformed.is_empty() {
                    self.out.ops.push(Op::FillCompoundGradient {
                        contours,
                        rule,
                        gradient: transformed,
                    });
                }
            }
        }
    }

    fn fill_area(
        &mut self,
        area: &Area,
        anti_alias: bool,
        paint: ResolvedPaint,
        world_transform: Affine2,
        opacity: f32,
    ) {
        let opacity = clamp_alpha(opacity);
        if area.is_empty() || opacity <= ALPHA_EPS || !world_transform.is_finite() {
            return;
        }
        let paint = paint.with_opacity(opacity);
        if paint.is_invisible() {
            return;
        }
        let transformed_area = area.transformed(world_transform.0);
        if transformed_area.is_empty() {
            return;
        }
        match paint {
            ResolvedPaint::Solid(color) => {
                self.out.ops.push(Op::FillArea {
                    area: transformed_area,
                    color,
                    anti_alias,
                });
            }
            ResolvedPaint::Gradient(gradient) => {
                let transformed_grad = gradient.transformed(world_transform.0);
                if !transformed_grad.is_empty() {
                    self.out.ops.push(Op::FillAreaGradient {
                        area: transformed_area,
                        gradient: transformed_grad,
                    });
                }
            }
        }
    }

    fn fill_rect(
        &mut self,
        rect: [f32; 4],
        radii: [f32; 4],
        anti_alias: bool,
        paint: ResolvedPaint,
        world_transform: Affine2,
        opacity: f32,
    ) {
        let opacity = clamp_alpha(opacity);
        if opacity <= ALPHA_EPS
            || !world_transform.is_finite()
            || !rect.iter().all(|v| v.is_finite())
            || rect[2] <= 0.0
            || rect[3] <= 0.0
        {
            return;
        }
        let paint = paint.with_opacity(opacity);
        if paint.is_invisible() {
            return;
        }
        let clean_radii = radii.map(|r| if r.is_finite() { r.max(0.0) } else { 0.0 });
        if anti_alias && world_transform.is_axis_aligned_positive() {
            let [sx, _, _, sy, tx, ty] = world_transform.0;
            let [x, y, w, h] = rect;
            let world_rect = [x * sx + tx, y * sy + ty, w * sx, h * sy];
            if !world_rect.iter().all(|v| v.is_finite())
                || world_rect[2] <= 0.0
                || world_rect[3] <= 0.0
            {
                return;
            }
            let r_scale = sx.min(sy);
            let world_radii = clean_radii.map(|r| r * r_scale);
            match paint {
                ResolvedPaint::Solid(color) => {
                    self.out.ops.push(Op::Rect { rect: world_rect, radii: world_radii, color });
                }
                ResolvedPaint::Gradient(gradient) => {
                    let transformed = gradient.transformed(world_transform.0);
                    if !transformed.is_empty() {
                        self.out.ops.push(Op::RectGradient {
                            rect: world_rect,
                            radii: world_radii,
                            gradient: transformed,
                        });
                    }
                }
            }
            return;
        }

        let pts = rounded_rect_points(rect, clean_radii);
        if pts.len() < 3 {
            return;
        }
        let points: Vec<[f32; 2]> =
            pts.into_iter().map(|p| world_transform.transform_point(p)).collect();
        match paint {
            ResolvedPaint::Solid(color) => {
                self.out.ops.push(Op::Fill { points, color, anti_alias });
            }
            ResolvedPaint::Gradient(gradient) => {
                let transformed = gradient.transformed(world_transform.0);
                if !transformed.is_empty() {
                    self.out.ops.push(Op::FillGradient { points, gradient: transformed });
                }
            }
        }
    }

    fn stroke_path(
        &mut self,
        path: &Path,
        width: f32,
        cap: LineCap,
        color: Color,
        scale_width: bool,
        world_transform: Affine2,
        opacity: f32,
    ) {
        let opacity = clamp_alpha(opacity);
        if opacity <= ALPHA_EPS
            || !world_transform.is_finite()
            || !width.is_finite()
            || width <= 0.0
        {
            return;
        }
        let eff_alpha = clamp_alpha(color.a) * opacity;
        if eff_alpha <= ALPHA_EPS {
            return;
        }
        let eff_width = if scale_width { width * world_transform.stroke_scale() } else { width };
        if !eff_width.is_finite() || eff_width <= 0.0 {
            return;
        }
        let eff_color = Color { a: eff_alpha, ..color };
        let identity = world_transform.is_identity();
        for sub in &path.subpaths {
            if sub.points.len() < 2 {
                continue;
            }
            let points = if identity {
                sub.points.clone()
            } else {
                sub.points.iter().map(|&p| world_transform.transform_point(p)).collect()
            };
            self.out.ops.push(Op::Stroke {
                points,
                closed: sub.closed,
                width: eff_width,
                cap,
                color: eff_color,
            });
        }
    }
}