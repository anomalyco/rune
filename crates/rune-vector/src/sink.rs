//! Renderer-agnostic output seam ([`VectorSink`]) and built-in GPU [`Shape`] backend
//! ([`ShapeSink`]).

use rune_core::color::Color;
use rune_shape::{
    Area, FillRule, Gradient as ShapeGradient, LineCap, Op, Path, Shape, StrokeStyle,
};

use super::clip::{
    ClipRegion, clip_poly_against_convex_in_place, clip_poly_against_convex_with,
    clip_poly_against_region, clip_segment_against_convex, clip_segment_against_region, dist_sq,
};
use super::transform::Affine2;

mod scratch;
mod shape_sink;

pub(crate) use scratch::recycle_ring;
use scratch::SinkScratchGuard;

const ALPHA_EPS: f32 = 1e-4;
const MAX_SIMPLE_FILL_COORD: f32 = 1e14;

#[inline]
fn clamp_alpha(a: f32) -> f32 {
    if a.is_finite() { a.clamp(0.0, 1.0) } else { 0.0 }
}

#[inline]
fn map_point(p: [f32; 2], transform: Option<Affine2>) -> [f32; 2] {
    match transform {
        Some(t) => t.transform_point(p),
        None => p,
    }
}

fn transform_points(points: &[[f32; 2]], transform: Option<Affine2>) -> Vec<[f32; 2]> {
    match transform {
        Some(t) => points.iter().map(|&p| t.transform_point(p)).collect(),
        None => points.to_vec(),
    }
}

/// Accumulates surviving fill contours without allocating an outer `Vec` for 0- or 1-contour fills.
enum CollectedContours {
    Empty,
    One(Vec<[f32; 2]>),
    Many(Vec<Vec<[f32; 2]>>),
}

impl CollectedContours {
    #[inline]
    fn push(&mut self, contour: Vec<[f32; 2]>) {
        match self {
            Self::Empty => *self = Self::One(contour),
            Self::One(first) => {
                let prev = std::mem::take(first);
                *self = Self::Many(vec![prev, contour]);
            }
            Self::Many(contours) => contours.push(contour),
        }
    }
}

/// Returns `true` when `points` is a finite, non-degenerate, winding-1 strictly convex polygon
/// whose edge lengths and turn clearances exceed `triangulate_compound`'s sanitization tolerance,
/// so `Op::FillGradient` matches `Op::FillCompoundGradient` without an outer contour `Vec`.
fn is_strictly_convex_simple(points: &[[f32; 2]]) -> bool {
    let n = points.len();
    if n < 3 {
        return false;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
    for &[x, y] in points {
        if !x.is_finite()
            || !y.is_finite()
            || x.abs() > MAX_SIMPLE_FILL_COORD
            || y.abs() > MAX_SIMPLE_FILL_COORD
        {
            return false;
        }
        let (x, y) = (f64::from(x), f64::from(y));
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x);
        y1 = y1.max(y);
    }
    let eps = (x1 - x0).max(y1 - y0).max(1.0) * 1e-6;
    let eps2 = eps * eps;
    let mut sign = 0i8;
    let mut lex_mins = 0u8;
    let mut area2 = 0.0f64;
    for i in 0..n {
        let pa = points[if i == 0 { n - 1 } else { i - 1 }];
        let pb = points[i];
        let pc = points[if i + 1 == n { 0 } else { i + 1 }];
        let (ax, ay) = (f64::from(pa[0]), f64::from(pa[1]));
        let (bx, by) = (f64::from(pb[0]), f64::from(pb[1]));
        let (cx, cy) = (f64::from(pc[0]), f64::from(pc[1]));
        let (abx, aby) = (bx - ax, by - ay);
        let (bcx, bcy) = (cx - bx, cy - by);
        let d_ab = abx * abx + aby * aby;
        let d_bc = bcx * bcx + bcy * bcy;
        if d_ab <= eps2 {
            return false;
        }
        let cr = abx * bcy - aby * bcx;
        if cr * cr <= 4.0 * eps2 * d_ab.max(d_bc) {
            return false;
        }
        let s = if cr > 0.0 { 1 } else { -1 };
        if sign == 0 {
            sign = s;
        } else if sign != s {
            return false;
        }
        if (bx < ax || (bx == ax && by < ay)) && (bx < cx || (bx == cx && by < cy)) {
            lex_mins += 1;
            if lex_mins > 1 {
                return false;
            }
        }
        area2 += ax * by - bx * ay;
    }
    lex_mins == 1 && area2.is_finite() && area2.abs() > eps2
}

#[inline]
fn all_clips_convex(clips: &[Option<ClipRegion>]) -> bool {
    clips.iter().flatten().all(|c| matches!(c, ClipRegion::Convex(_)))
}

/// Clips `points` (optionally transformed by `transform`) against all active `clips`, appending
/// surviving polygons to `out` and reusing `clip_a` and `clip_b` as ping-pong scratch.
fn clip_polygon_into(
    clips: &[Option<ClipRegion>],
    points: &[[f32; 2]],
    transform: Option<Affine2>,
    clip_a: &mut Vec<[f32; 2]>,
    clip_b: &mut Vec<[f32; 2]>,
    out: &mut CollectedContours,
) {
    if points.len() < 3 {
        return;
    }
    if all_clips_convex(clips) {
        let mut rings = clips.iter().flatten().filter_map(|c| match c {
            ClipRegion::Convex(r) => Some(r.as_slice()),
            _ => None,
        });
        match transform {
            Some(t) => {
                clip_a.clear();
                clip_a.extend(points.iter().map(|&p| t.transform_point(p)));
            }
            None => {
                let Some(first) = rings.next() else {
                    out.push(points.to_vec());
                    return;
                };
                clip_poly_against_convex_with(points, first, clip_a, clip_b);
            }
        }
        for ring in rings {
            if clip_a.len() < 3 {
                return;
            }
            clip_poly_against_convex_in_place(clip_a, ring, clip_b);
        }
        if clip_a.len() >= 3 {
            out.push(clip_a.clone());
        }
        return;
    }
    let mut cur = vec![transform_points(points, transform)];
    let mut next = Vec::new();
    for region in clips.iter().flatten() {
        next.clear();
        for poly in &cur {
            clip_poly_against_region(poly, region, &mut next, clip_a, clip_b);
        }
        if next.is_empty() {
            return;
        }
        std::mem::swap(&mut cur, &mut next);
    }
    for poly in cur {
        if poly.len() >= 3 {
            out.push(poly);
        }
    }
}

#[inline]
fn push_run_segment(
    seg: ([f32; 2], [f32; 2]),
    run: &mut Vec<[f32; 2]>,
    emit: &mut impl FnMut(&[[f32; 2]]),
) {
    if let Some(&end) = run.last()
        && dist_sq(end, seg.0) <= 1e-6
    {
        run.push(seg.1);
    } else {
        if !run.is_empty() {
            emit(run.as_slice());
            run.clear();
        }
        run.push(seg.0);
        run.push(seg.1);
    }
}

/// Streams contiguous clipped polyline runs through `emit` while reusing `run` across segments
/// and transforming each input vertex on the fly.
fn clip_polyline_into(
    clips: &[Option<ClipRegion>],
    points: &[[f32; 2]],
    closed: bool,
    transform: Option<Affine2>,
    run: &mut Vec<[f32; 2]>,
    mut emit: impl FnMut(&[[f32; 2]]),
) {
    run.clear();
    if points.len() < 2 {
        return;
    }
    let seg_count = if closed && points.len() >= 3 { points.len() } else { points.len() - 1 };
    let first = map_point(points[0], transform);
    let mut p0 = first;
    if all_clips_convex(clips) {
        for next in 1..=seg_count {
            let p1 = if next < points.len() { map_point(points[next], transform) } else { first };
            let mut seg = (p0, p1);
            p0 = p1;
            let mut alive = true;
            for region in clips.iter().flatten() {
                if let ClipRegion::Convex(ring) = region {
                    if let Some(clipped) = clip_segment_against_convex(seg.0, seg.1, ring) {
                        seg = clipped;
                    } else {
                        alive = false;
                        break;
                    }
                }
            }
            if alive {
                push_run_segment(seg, run, &mut emit);
            }
        }
    } else {
        let mut cur = Vec::new();
        let mut scratch = Vec::new();
        for next in 1..=seg_count {
            let p1 = if next < points.len() { map_point(points[next], transform) } else { first };
            cur.clear();
            cur.push((p0, p1));
            p0 = p1;
            for region in clips.iter().flatten() {
                scratch.clear();
                for &(a, b) in &cur {
                    clip_segment_against_region(a, b, region, &mut scratch);
                }
                if scratch.is_empty() {
                    cur.clear();
                    break;
                }
                std::mem::swap(&mut cur, &mut scratch);
            }
            for &seg in &cur {
                push_run_segment(seg, run, &mut emit);
            }
        }
    }
    if !run.is_empty() {
        emit(run.as_slice());
        run.clear();
    }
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

    /// Strokes a flattened [`Path`] with a gradient paint and full [`StrokeStyle`].
    #[doc(hidden)]
    #[allow(clippy::too_many_arguments)]
    fn stroke_path_gradient(
        &mut self,
        path: &Path,
        width: f32,
        style: &StrokeStyle,
        gradient: &ShapeGradient,
        scale_width: bool,
        world_transform: Affine2,
        opacity: f32,
    ) {
        self.stroke_path_styled(path, width, style, gradient.sample(0.5), scale_width, world_transform, opacity);
    }

    /// Opens an isolated compositing layer with explicit blend mode and Gaussian blur sigma.
    #[doc(hidden)]
    fn begin_layer(&mut self, _opacity: f32, _blend: rune_core::BlendMode, _blur: f32, _isolated: bool) {}

    /// Closes the innermost layer opened by [`Self::begin_layer`].
    #[doc(hidden)]
    fn end_layer(&mut self) {}

    /// Fills the innermost open layer's destination/scope bounds with `color` under `blend`.
    #[doc(hidden)]
    fn fill_layer(&mut self, _color: Color, _blend: rune_core::BlendMode) {}

    /// Pushes an axis-aligned scissor clip rectangle `[x0, y0, x1, y1]` in world/shape coordinates.
    #[doc(hidden)]
    fn push_clip_rect(&mut self, _edges: [f32; 4]) {}

    /// Pops the most recent [`Self::push_clip_rect`].
    #[doc(hidden)]
    fn pop_clip_rect(&mut self) {}

    /// Draws an embedded encoded raster image mapped from `[0..size[0], 0..size[1]]` by `world_transform`.
    #[doc(hidden)]
    fn draw_image(&mut self, _bytes: &std::sync::Arc<[u8]>, _size: [f32; 2], _world_transform: Affine2, _opacity: f32) {}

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
    scratch: SinkScratchGuard,
}

impl<'a> ShapeSink<'a> {
    /// Creates a sink writing into `out` and populating `out.view_box` from the scene's view box.
    #[inline]
    pub fn new(out: &'a mut Shape) -> Self {
        Self { out, apply_view_box: true, scratch: SinkScratchGuard::checkout() }
    }

    /// Creates a sink writing into `out` without overwriting `out.view_box` (used when an
    /// explicit viewport placement transform already maps coordinates into element points).
    #[inline]
    pub fn without_view_box(out: &'a mut Shape) -> Self {
        Self { out, apply_view_box: false, scratch: SinkScratchGuard::checkout() }
    }

    /// Borrows the underlying [`Shape`].
    #[inline]
    pub fn shape(&self) -> &Shape {
        self.out
    }

    #[inline]
    fn has_active_clip(&self) -> bool {
        self.scratch.scratch.clips.iter().any(Option::is_some)
    }

    #[inline]
    fn local_opacity(&self, accum_opacity: f32) -> f32 {
        let o = clamp_alpha(accum_opacity);
        let div = self.scratch.scratch.groups.last().map_or(1.0, |g| g.isolated_accum);
        if div >= 1.0 - ALPHA_EPS || div <= ALPHA_EPS {
            o
        } else {
            (o / div).clamp(0.0, 1.0)
        }
    }

    fn clip_polygon_into(
        &mut self,
        points: &[[f32; 2]],
        transform: Option<Affine2>,
        out: &mut CollectedContours,
    ) {
        let s = &mut self.scratch.scratch;
        clip_polygon_into(&s.clips, points, transform, &mut s.clip_a, &mut s.clip_b, out);
    }

    fn emit_simple_fill(
        &mut self,
        points: Vec<[f32; 2]>,
        anti_alias: bool,
        paint: ResolvedPaint,
        world_transform: Affine2,
    ) {
        match paint {
            ResolvedPaint::Solid(color) => {
                self.out.ops.push(Op::Fill { points, color, anti_alias });
            }
            ResolvedPaint::Gradient(gradient) => {
                let transformed = gradient.transformed(world_transform.0);
                if !transformed.is_empty() {
                    let gradient = self.out.push_gradient(transformed);
                    self.out.ops.push(Op::FillGradient { points, gradient });
                }
            }
        }
    }

    fn emit_contours(
        &mut self,
        contours: CollectedContours,
        rule: FillRule,
        anti_alias: bool,
        paint: ResolvedPaint,
        world_transform: Affine2,
    ) {
        let contours = match contours {
            CollectedContours::Empty => return,
            CollectedContours::One(points) => {
                // Keep solid fills as `Op::FillCompound` so SVG export does not batch consecutive
                // matching `Op::Fill` ops into one `<path>` (which merges opposite windings and
                // collapses overlapping translucent alpha). `Op::FillGradient` flushes and emits
                // its own `<path>`, so single strictly convex `NonZero` gradients may promote.
                if matches!(paint, ResolvedPaint::Gradient(_))
                    && rule == FillRule::NonZero
                    && is_strictly_convex_simple(&points)
                {
                    self.emit_simple_fill(points, anti_alias, paint, world_transform);
                    return;
                }
                vec![points]
            }
            CollectedContours::Many(contours) => contours,
        };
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_contour_solid_fills_stay_compound_for_svg_boundaries() {
        let ccw = Path::new().polygon([[0.0, 0.0], [20.0, 0.0], [20.0, 20.0], [0.0, 20.0]]);
        let cw = Path::new().polygon([[0.0, 0.0], [0.0, 20.0], [20.0, 20.0], [20.0, 0.0]]);
        let clip = Path::new().polygon([[0.0, 0.0], [10.0, 0.0], [10.0, 20.0], [0.0, 20.0]]);
        let ring = Path::new()
            .polygon([[0.0, 0.0], [20.0, 0.0], [20.0, 20.0], [0.0, 20.0]])
            .polygon([[4.0, 4.0], [16.0, 4.0], [16.0, 16.0], [4.0, 16.0]]);
        let translucent = Color { r: 1.0, g: 0.0, b: 0.0, a: 0.5 };
        let grad = ShapeGradient::vertical(Color::WHITE, Color::BLACK);
        let solid_area = Area::new(&ccw, FillRule::NonZero);
        let flat_area = Area::new(&ring, FillRule::EvenOdd);
        let retained_before = flat_area.retained_bytes();

        let mut shape = Shape::new();
        let mut sink = ShapeSink::new(&mut shape);
        sink.fill_path(
            &ccw,
            FillRule::NonZero,
            true,
            ResolvedPaint::Solid(translucent),
            Affine2::IDENTITY,
            1.0,
        );
        sink.fill_path(
            &cw,
            FillRule::NonZero,
            true,
            ResolvedPaint::Solid(translucent),
            Affine2::IDENTITY,
            1.0,
        );
        sink.push_clip(&clip, FillRule::NonZero, Affine2::IDENTITY);
        sink.fill_area(&solid_area, true, ResolvedPaint::Solid(translucent), Affine2::IDENTITY, 1.0);
        sink.fill_area(&solid_area, true, ResolvedPaint::Gradient(grad.clone()), Affine2::IDENTITY, 1.0);
        sink.fill_path(&ccw, FillRule::EvenOdd, true, ResolvedPaint::Gradient(grad), Affine2::IDENTITY, 1.0);
        sink.fill_area(&flat_area, true, ResolvedPaint::Solid(translucent), Affine2::IDENTITY, 1.0);
        sink.pop_clip();

        assert_eq!(flat_area.retained_bytes(), retained_before);
        assert_eq!(shape.ops.len(), 6);
        for op in &shape.ops[..3] {
            assert!(matches!(
                op,
                Op::FillCompound { contours, rule: FillRule::NonZero, .. }
                    if contours.len() == 1 && contours.capacity() == 1
            ));
        }
        assert!(matches!(&shape.ops[3], Op::FillGradient { points, .. } if points.len() == 4));
        assert!(matches!(
            &shape.ops[4],
            Op::FillCompoundGradient { contours, rule: FillRule::EvenOdd, .. }
                if contours.len() == 1 && contours.capacity() == 1
        ));
        assert!(matches!(
            &shape.ops[5],
            Op::FillCompound { contours, rule: FillRule::EvenOdd, .. } if contours.len() == 2
        ));
    }
}

#[cfg(test)]
#[path = "sink_fast_tests.rs"]
mod sink_fast_tests;
