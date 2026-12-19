//! Renderer-agnostic output seam ([`VectorSink`]) and built-in GPU [`Shape`] backend
//! ([`ShapeSink`]).

use rune_core::color::Color;
use rune_shape::{
    Area, FillRule, Gradient as ShapeGradient, LineCap, Op, Path, Shape, StrokeStyle,
};

use super::clip::{clip_poly_against_convex, clip_segment_against_convex, dist_sq};
use super::transform::Affine2;

mod shape_sink;

const ALPHA_EPS: f32 = 1e-4;

#[inline]
fn clamp_alpha(a: f32) -> f32 {
    if a.is_finite() { a.clamp(0.0, 1.0) } else { 0.0 }
}

/// Compositing mode for a [`VectorMatte`](super::VectorMatte) track matte.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum VectorMatteMode {
    /// Reveal content inside the matte's alpha coverage (Lottie `tt = 1`).
    #[default]
    Alpha,
    /// Reveal content outside the matte's alpha coverage (Lottie `tt = 2`).
    AlphaInverted,
    /// Reveal content modulated by the matte's luminance (Lottie `tt = 3`).
    Luma,
    /// Reveal content modulated by inverted luminance (Lottie `tt = 4`).
    LumaInverted,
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

    /// Pushes a vector clip path in local group coordinates before emitting descendant draws.
    /// Every call is paired with a matching [`Self::pop_clip`].
    fn push_clip(&mut self, _path: &Path, _rule: FillRule, _world_transform: Affine2) {}

    /// Pops the clip path pushed by the most recent [`Self::push_clip`].
    fn pop_clip(&mut self) {}

    /// Pushes a track matte shape in local group coordinates before emitting descendant draws.
    /// Every call is paired with a matching [`Self::pop_matte`].
    fn push_matte(
        &mut self,
        _mode: VectorMatteMode,
        _path: &Path,
        _rule: FillRule,
        _world_transform: Affine2,
    ) {
    }

    /// Pops the track matte pushed by the most recent [`Self::push_matte`].
    fn pop_matte(&mut self) {}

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

    /// Strokes a flattened [`Path`] with full [`StrokeStyle`] (cap, join, miter limit, dashes).
    /// Defaults to forwarding to [`Self::stroke_path`] for sinks that do not differentiate joins
    /// or dashes.
    #[allow(clippy::too_many_arguments)]
    fn stroke_path_styled(
        &mut self,
        path: &Path,
        width: f32,
        style: &StrokeStyle,
        color: Color,
        scale_width: bool,
        world_transform: Affine2,
        opacity: f32,
    ) {
        self.stroke_path(path, width, style.cap(), color, scale_width, world_transform, opacity);
    }

    /// Called once after all scene nodes have been emitted.
    fn end_scene(&mut self) {}
}
///
/// Clears no existing ops by itself unless the caller clears `out` beforehand (see
/// [`VectorScene::sample_into`](super::VectorScene::sample_into) for automatic buffer reuse).
/// Uses zero-triangulation `Op::Rect` / `Op::RectGradient` fast paths for axis-aligned positive
/// transforms and reuses pre-triangulated [`Area`] meshes via [`Area::transformed`].
pub struct ShapeSink<'a> {
    out: &'a mut Shape,
    apply_view_box: bool,
    clips: Vec<Option<Vec<[f32; 2]>>>,
}

impl<'a> ShapeSink<'a> {
    /// Creates a sink writing into `out` and populating `out.view_box` from the scene's view box.
    #[inline]
    pub fn new(out: &'a mut Shape) -> Self {
        Self { out, apply_view_box: true, clips: Vec::new() }
    }

    /// Creates a sink writing into `out` without overwriting `out.view_box` (used when an
    /// explicit viewport placement transform already maps coordinates into element points).
    #[inline]
    pub fn without_view_box(out: &'a mut Shape) -> Self {
        Self { out, apply_view_box: false, clips: Vec::new() }
    }

    /// Borrows the underlying [`Shape`].
    #[inline]
    pub fn shape(&self) -> &Shape {
        self.out
    }

    #[inline]
    fn has_active_clip(&self) -> bool {
        self.clips.iter().any(Option::is_some)
    }

    fn clip_polygon(&self, mut poly: Vec<[f32; 2]>) -> Vec<[f32; 2]> {
        for ring in self.clips.iter().flatten() {
            poly = clip_poly_against_convex(poly, ring);
            if poly.len() < 3 {
                return Vec::new();
            }
        }
        poly
    }

    fn clip_polyline(&self, points: &[[f32; 2]], closed: bool) -> Vec<Vec<[f32; 2]>> {
        if points.len() < 2 {
            return Vec::new();
        }
        let seg_count = if closed && points.len() >= 3 { points.len() } else { points.len() - 1 };
        let mut out: Vec<Vec<[f32; 2]>> = Vec::new();
        for i in 0..seg_count {
            let mut seg = (points[i], points[(i + 1) % points.len()]);
            let mut alive = true;
            for ring in self.clips.iter().flatten() {
                if let Some(clipped) = clip_segment_against_convex(seg.0, seg.1, ring) {
                    seg = clipped;
                } else {
                    alive = false;
                    break;
                }
            }
            if !alive {
                continue;
            }
            if let Some(last) = out.last_mut()
                && let Some(&end) = last.last()
                && dist_sq(end, seg.0) <= 1e-6
            {
                last.push(seg.1);
            } else {
                out.push(vec![seg.0, seg.1]);
            }
        }
        out
    }

    fn emit_contours(
        &mut self,
        contours: Vec<Vec<[f32; 2]>>,
        rule: FillRule,
        anti_alias: bool,
        paint: ResolvedPaint,
        world_transform: Affine2,
    ) {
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
                    let gradient = self.out.push_gradient(transformed);
                    self.out.ops.push(Op::FillCompoundGradient {
                        contours,
                        rule,
                        gradient,
                    });
                }
            }
        }
    }
}
