// Copyright 2006-2014 Google Inc. / The Android Open Source Project
// Copyright 2020 Yevhenii Reizner
//
// Derived from Skia and `tiny-skia-path` under the BSD-3-Clause license;
// see `crates/rune-svg/LICENSE-BSD-3-CLAUSE`.

//! Skia-matched path stroker (`SkStroke.cpp`) operating directly on `crate::geom::{Point, Cap, Join}`
//! and writing into caller-supplied [`PathBuf`] scratch buffers.

mod curves;
mod hairline;
mod reduce;

use crate::geom::{Cap, Join, Point, Transform};

use super::conic::Conic;
use super::geom::{
    PathDirection, SCALAR_NEARLY_ZERO, SCALAR_ROOT_2_OVER_2, is_nearly_zero,
    pt_equals_within_tolerance, pt_is_finite, pt_neg, pt_rotate_ccw, pt_rotate_cw, pt_scale,
    pt_set_length, pt_set_normalize,
};
use super::{MAX_RES_SCALE, MIN_RES_SCALE, PathBuf, PathBuilder, Segment, SegmentsIter};

/// Upper bound on finite stroke width to avoid `f32` overflow in offset and join geometry.
pub(super) const MAX_STROKE_WIDTH: f32 = 1e12;
/// Hard cap on curve-subdivision steps per `stroke_into` call (bounds CPU and scratch growth).
pub(super) const MAX_STROKE_STEPS: usize = 131_072;

/// Stroke style parameters using `crate::geom::{Cap, Join}` directly.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Stroke {
    pub width: f32,
    pub miter_limit: f32,
    pub cap: Cap,
    pub join: Join,
}

impl Default for Stroke {
    fn default() -> Self {
        Self {
            width: 1.0,
            miter_limit: 4.0,
            cap: Cap::Butt,
            join: Join::Miter,
        }
    }
}

impl Stroke {
    #[inline]
    pub fn new(width: f32) -> Self { Self { width, ..Self::default() } }
    #[inline]
    pub fn cap(&mut self, cap: Cap) -> &mut Self { self.cap = cap; self }
    #[inline]
    pub fn join(&mut self, join: Join) -> &mut Self { self.join = join; self }
    #[inline]
    pub fn miter_limit(&mut self, miter_limit: f32) -> &mut Self { self.miter_limit = miter_limit; self }
}

struct SwappableBuilders<'a> {
    inner: &'a mut PathBuilder,
    outer: &'a mut PathBuilder,
}

impl SwappableBuilders<'_> {
    #[inline]
    fn swap(&mut self) {
        std::mem::swap(&mut self.inner, &mut self.outer);
    }
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum StrokeType {
    Outer = 1,
    Inner = -1,
}

/// Reusable Skia-matched path stroker retaining internal `inner`/`outer`/`cusper` builders.
#[derive(Clone, Debug)]
pub struct PathStroker {
    pub(super) radius: f32,
    inv_miter_limit: f32,
    pub(super) res_scale: f32,
    pub(super) inv_res_scale: f32,
    pub(super) inv_res_scale_squared: f32,

    first_normal: Point,
    prev_normal: Point,
    first_unit_normal: Point,
    prev_unit_normal: Point,

    first_pt: Point,
    pub(super) prev_pt: Point,

    first_outer_pt: Point,
    first_outer_pt_index_in_contour: usize,
    segment_count: i32,
    first_is_line: bool,
    prev_is_line: bool,

    cap: Cap,
    pub(super) join: Join,

    pub(super) inner: PathBuilder,
    pub(super) outer: PathBuilder,
    pub(super) cusper: PathBuilder,

    pub(super) stroke_type: StrokeType,
    pub(super) recursion_depth: i32,
    pub(super) remaining_steps: usize,
    pub(super) budget_exceeded: bool,
    pub(super) found_tangents: bool,
    join_completed: bool,
}

impl Default for PathStroker {
    fn default() -> Self {
        Self::new()
    }
}

impl PathStroker {
    pub fn new() -> Self {
        Self {
            radius: 0.0,
            inv_miter_limit: 0.0,
            res_scale: 1.0,
            inv_res_scale: 1.0,
            inv_res_scale_squared: 1.0,
            first_normal: Point::ZERO,
            prev_normal: Point::ZERO,
            first_unit_normal: Point::ZERO,
            prev_unit_normal: Point::ZERO,
            first_pt: Point::ZERO,
            prev_pt: Point::ZERO,
            first_outer_pt: Point::ZERO,
            first_outer_pt_index_in_contour: 0,
            segment_count: -1,
            first_is_line: false,
            prev_is_line: false,
            cap: Cap::Butt,
            join: Join::Miter,
            inner: PathBuilder::new(),
            outer: PathBuilder::new(),
            cusper: PathBuilder::new(),
            stroke_type: StrokeType::Outer,
            recursion_depth: 0,
            remaining_steps: MAX_STROKE_STEPS,
            budget_exceeded: false,
            found_tangents: false,
            join_completed: false,
        }
    }

    /// Clears internal scratch builders while retaining backing capacities.
    pub fn clear_scratch(&mut self) {
        self.inner.clear();
        self.outer.clear();
        self.cusper.clear();
    }

    /// Total heap bytes currently retained across internal scratch builders.
    pub fn heap_bytes(&self) -> usize {
        self.inner
            .heap_bytes()
            .saturating_add(self.outer.heap_bytes())
            .saturating_add(self.cusper.heap_bytes())
    }

    /// Shrinks oversized internal scratch builders back to a steady-state cap.
    pub fn shrink_scratch(&mut self, max_cap: usize) {
        self.inner.shrink_scratch(max_cap);
        self.outer.shrink_scratch(max_cap);
        self.cusper.shrink_scratch(max_cap);
    }

    /// Strokes `path` into a newly allocated [`PathBuf`].
    #[cfg(test)]
    pub fn stroke(
        &mut self,
        path: &PathBuf,
        stroke: &Stroke,
        resolution_scale: f32,
    ) -> Option<PathBuf> {
        let mut out = PathBuf::new();
        self.stroke_into(path, stroke, resolution_scale, &mut out)
            .then_some(out)
    }

    /// Strokes `path` directly into `out`, reusing `self` and `out` buffer capacities.
    /// Returns `false` if width is out of range/non-finite or the stroked outline is empty/invalid.
    pub fn stroke_into(
        &mut self,
        path: &PathBuf,
        stroke: &Stroke,
        res_scale: f32,
        out: &mut PathBuf,
    ) -> bool {
        let width = stroke.width;
        let radius = width * 0.5;
        if !width.is_finite()
            || width <= 0.0
            || width > MAX_STROKE_WIDTH
            || !radius.is_finite()
            || radius <= 0.0
            || !res_scale.is_finite()
            || res_scale <= 0.0
            || !path.points.iter().copied().all(pt_is_finite)
            || !path.weights.iter().all(|w| w.is_finite())
        {
            out.clear();
            return false;
        }
        let res_scale = res_scale.clamp(MIN_RES_SCALE, MAX_RES_SCALE);

        let mut line_join = stroke.join;
        let mut inv_miter_limit = 0.0;
        if line_join == Join::Miter {
            if !stroke.miter_limit.is_finite() || stroke.miter_limit <= 1.0 {
                line_join = Join::Bevel;
            } else {
                inv_miter_limit = 1.0 / stroke.miter_limit;
            }
        }

        self.res_scale = res_scale;
        self.inv_res_scale = 1.0 / (res_scale * 4.0);
        self.inv_res_scale_squared = self.inv_res_scale * self.inv_res_scale;

        // Skia turns a conic into quads in device space, a quarter pixel from it at most; the
        // outline here is in the path's own units, `res_scale` device pixels each.
        let conic_tol = 0.25 / res_scale;
        self.inner.conic_tolerance = conic_tol;
        self.outer.conic_tolerance = conic_tol;
        self.cusper.conic_tolerance = conic_tol;

        self.radius = radius;
        self.inv_miter_limit = inv_miter_limit;

        self.first_normal = Point::ZERO;
        self.prev_normal = Point::ZERO;
        self.first_unit_normal = Point::ZERO;
        self.prev_unit_normal = Point::ZERO;
        self.first_pt = Point::ZERO;
        self.prev_pt = Point::ZERO;
        self.first_outer_pt = Point::ZERO;
        self.first_outer_pt_index_in_contour = 0;
        self.segment_count = -1;
        self.first_is_line = false;
        self.prev_is_line = false;

        self.cap = stroke.cap;
        self.join = line_join;

        self.inner.clear();
        self.inner.reserve(path.verbs.len(), path.points.len());
        self.outer.clear();
        self.outer
            .reserve(path.verbs.len().saturating_mul(3), path.points.len().saturating_mul(3));
        self.cusper.clear();

        self.stroke_type = StrokeType::Outer;
        self.recursion_depth = 0;
        self.remaining_steps = MAX_STROKE_STEPS;
        self.budget_exceeded = false;
        self.found_tangents = false;
        self.join_completed = false;

        let mut iter = path.segments();
        iter.set_auto_close(true);
        while let Some(segment) = iter.next() {
            match segment {
                Segment::MoveTo(p) => self.move_to(p),
                Segment::LineTo(p) => self.line_to(p, Some(&iter)),
                Segment::QuadTo(p1, p2) => self.quad_to(p1, p2, Some(&iter)),
                Segment::CubicTo(p1, p2, p3) => self.cubic_to(p1, p2, p3, Some(&iter)),
                Segment::ConicTo(p1, p2, w) => self.conic_to(p1, p2, w, Some(&iter)),
                Segment::Close => {
                    if stroke.cap != Cap::Butt {
                        if self.has_only_move_to() {
                            self.line_to(self.first_pt, None);
                            continue;
                        }
                        if self.is_current_contour_empty() {
                            continue;
                        }
                    }
                    self.finish_contour(true);
                }
            }
            if self.budget_exceeded {
                self.clear_scratch();
                self.shrink_scratch(4096);
                out.clear();
                return false;
            }
        }

        self.finish_contour(false);
        self.outer.finish_into(out)
    }

    fn builders(&mut self) -> SwappableBuilders<'_> {
        SwappableBuilders {
            inner: &mut self.inner,
            outer: &mut self.outer,
        }
    }

    fn move_to(&mut self, p: Point) {
        if self.segment_count > 0 {
            self.finish_contour(false);
        }
        self.segment_count = 0;
        self.first_pt = p;
        self.prev_pt = p;
        self.first_is_line = false;
        self.prev_is_line = false;
        self.join_completed = false;
    }

    pub(super) fn line_to(&mut self, p: Point, iter: Option<&SegmentsIter<'_>>) {
        let teeny_line =
            pt_equals_within_tolerance(self.prev_pt, p, SCALAR_NEARLY_ZERO * self.inv_res_scale);
        if self.cap == Cap::Butt && teeny_line {
            return;
        }
        if teeny_line && (self.join_completed || iter.is_some_and(SegmentsIter::has_valid_tangent))
        {
            return;
        }

        let mut normal = Point::ZERO;
        let mut unit_normal = Point::ZERO;
        if !self.pre_join_to(p, true, &mut normal, &mut unit_normal) {
            return;
        }

        self.outer.line_to(p.x + normal.x, p.y + normal.y);
        self.inner.line_to(p.x - normal.x, p.y - normal.y);
        self.post_join_to(p, normal, unit_normal);
    }

    fn finish_contour(&mut self, close: bool) {
        if self.segment_count > 0 {
            if close {
                let (prev_u, prev_pt, first_u, rad, inv_ml, prev_l, first_l, join) = (
                    self.prev_unit_normal,
                    self.prev_pt,
                    self.first_unit_normal,
                    self.radius,
                    self.inv_miter_limit,
                    self.prev_is_line,
                    self.first_is_line,
                    self.join,
                );
                apply_join(
                    join,
                    prev_u,
                    prev_pt,
                    first_u,
                    rad,
                    inv_ml,
                    prev_l,
                    first_l,
                    self.builders(),
                );
                self.outer.close();

                let pt = self.inner.last_point().unwrap_or(Point::ZERO);
                self.outer.move_to(pt.x, pt.y);
                self.outer.reverse_path_to(&self.inner);
                self.outer.close();
            } else {
                let pt = self.inner.last_point().unwrap_or(Point::ZERO);
                let other_end = self.prev_is_line.then_some(&self.inner);
                apply_cap(
                    self.cap,
                    self.prev_pt,
                    self.prev_normal,
                    pt,
                    other_end,
                    &mut self.outer,
                );
                self.outer.reverse_path_to(&self.inner);

                let other_start = self.first_is_line.then_some(&self.inner);
                apply_cap(
                    self.cap,
                    self.first_pt,
                    pt_neg(self.first_normal),
                    self.first_outer_pt,
                    other_start,
                    &mut self.outer,
                );
                self.outer.close();
            }

            if !self.cusper.is_empty() {
                self.outer.push_path_builder(&self.cusper);
                self.cusper.clear();
            }
        }

        self.inner.clear();
        self.segment_count = -1;
        self.first_outer_pt_index_in_contour = self.outer.points.len();
    }

    pub(super) fn pre_join_to(
        &mut self,
        p: Point,
        curr_is_line: bool,
        normal: &mut Point,
        unit_normal: &mut Point,
    ) -> bool {
        debug_assert!(self.segment_count >= 0);

        let prev_x = self.prev_pt.x;
        let prev_y = self.prev_pt.y;

        if !set_normal_unit_normal(
            self.prev_pt,
            p,
            self.res_scale,
            self.radius,
            normal,
            unit_normal,
        ) {
            if self.cap == Cap::Butt {
                return false;
            }
            *normal = Point::new(self.radius, 0.0);
            *unit_normal = Point::new(1.0, 0.0);
        }

        if self.segment_count == 0 {
            self.first_normal = *normal;
            self.first_unit_normal = *unit_normal;
            self.first_outer_pt = Point::new(prev_x + normal.x, prev_y + normal.y);
            self.first_is_line = curr_is_line;

            self.outer
                .move_to(self.first_outer_pt.x, self.first_outer_pt.y);
            self.inner.move_to(prev_x - normal.x, prev_y - normal.y);
        } else {
            let (prev_u, prev_pt, rad, inv_ml, prev_l, join) = (
                self.prev_unit_normal,
                self.prev_pt,
                self.radius,
                self.inv_miter_limit,
                self.prev_is_line,
                self.join,
            );
            apply_join(
                join,
                prev_u,
                prev_pt,
                *unit_normal,
                rad,
                inv_ml,
                prev_l,
                curr_is_line,
                self.builders(),
            );
        }
        self.prev_is_line = curr_is_line;
        true
    }

    pub(super) fn post_join_to(&mut self, p: Point, normal: Point, unit_normal: Point) {
        self.join_completed = true;
        self.prev_pt = p;
        self.prev_unit_normal = unit_normal;
        self.prev_normal = normal;
        self.segment_count += 1;
    }

    #[inline]
    fn has_only_move_to(&self) -> bool {
        self.segment_count == 0
    }

    fn is_current_contour_empty(&self) -> bool {
        self.inner.is_zero_length_since_point(0)
            && self
                .outer
                .is_zero_length_since_point(self.first_outer_pt_index_in_contour)
    }
}

pub(super) fn set_normal_unit_normal(
    before: Point,
    after: Point,
    scale: f32,
    radius: f32,
    normal: &mut Point,
    unit_normal: &mut Point,
) -> bool {
    if !pt_set_normalize(
        unit_normal,
        (after.x - before.x) * scale,
        (after.y - before.y) * scale,
    ) {
        return false;
    }
    *unit_normal = pt_rotate_ccw(*unit_normal);
    *normal = pt_scale(*unit_normal, radius);
    true
}

pub(super) fn set_normal_unit_normal2(
    vec: Point,
    radius: f32,
    normal: &mut Point,
    unit_normal: &mut Point,
) -> bool {
    if !pt_set_normalize(unit_normal, vec.x, vec.y) {
        return false;
    }
    *unit_normal = pt_rotate_ccw(*unit_normal);
    *normal = pt_scale(*unit_normal, radius);
    true
}

fn apply_cap(
    cap: Cap,
    pivot: Point,
    normal: Point,
    stop: Point,
    other_path: Option<&PathBuilder>,
    path: &mut PathBuilder,
) {
    match cap {
        Cap::Butt => path.line_to(stop.x, stop.y),
        Cap::Round => {
            let parallel = pt_rotate_cw(normal);
            let projected_center = pivot + parallel;
            path.conic_points_to(
                projected_center + normal,
                projected_center,
                SCALAR_ROOT_2_OVER_2,
            );
            path.conic_points_to(projected_center - normal, stop, SCALAR_ROOT_2_OVER_2);
        }
        Cap::Square => {
            let parallel = pt_rotate_cw(normal);
            if other_path.is_some() {
                path.set_last_point(Point::new(
                    pivot.x + normal.x + parallel.x,
                    pivot.y + normal.y + parallel.y,
                ));
                path.line_to(
                    pivot.x - normal.x + parallel.x,
                    pivot.y - normal.y + parallel.y,
                );
            } else {
                path.line_to(
                    pivot.x + normal.x + parallel.x,
                    pivot.y + normal.y + parallel.y,
                );
                path.line_to(
                    pivot.x - normal.x + parallel.x,
                    pivot.y - normal.y + parallel.y,
                );
                path.line_to(stop.x, stop.y);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_join(
    join: Join,
    before_unit_normal: Point,
    pivot: Point,
    after_unit_normal: Point,
    radius: f32,
    inv_miter_limit: f32,
    prev_is_line: bool,
    curr_is_line: bool,
    builders: SwappableBuilders<'_>,
) {
    match join {
        Join::Bevel => bevel_joiner(
            before_unit_normal,
            pivot,
            after_unit_normal,
            radius,
            builders,
        ),
        Join::Round => round_joiner(
            before_unit_normal,
            pivot,
            after_unit_normal,
            radius,
            builders,
        ),
        Join::Miter => miter_joiner(
            before_unit_normal,
            pivot,
            after_unit_normal,
            radius,
            inv_miter_limit,
            prev_is_line,
            curr_is_line,
            builders,
        ),
    }
}

#[inline]
fn is_clockwise(before: Point, after: Point) -> bool {
    before.x * after.y > before.y * after.x
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
enum AngleType {
    Nearly180,
    Sharp,
    Shallow,
    NearlyLine,
}

fn dot_to_angle_type(dot: f32) -> AngleType {
    if dot >= 0.0 {
        if is_nearly_zero(1.0 - dot) {
            AngleType::NearlyLine
        } else {
            AngleType::Shallow
        }
    } else if is_nearly_zero(1.0 + dot) {
        AngleType::Nearly180
    } else {
        AngleType::Sharp
    }
}

fn handle_inner_join(pivot: Point, after: Point, inner: &mut PathBuilder) {
    inner.line_to(pivot.x, pivot.y);
    inner.line_to(pivot.x - after.x, pivot.y - after.y);
}

fn bevel_joiner(
    before_unit_normal: Point,
    pivot: Point,
    after_unit_normal: Point,
    radius: f32,
    mut builders: SwappableBuilders<'_>,
) {
    let mut after = pt_scale(after_unit_normal, radius);
    if !is_clockwise(before_unit_normal, after_unit_normal) {
        builders.swap();
        after = pt_neg(after);
    }
    builders.outer.line_to(pivot.x + after.x, pivot.y + after.y);
    handle_inner_join(pivot, after, builders.inner);
}

fn round_joiner(
    before_unit_normal: Point,
    pivot: Point,
    after_unit_normal: Point,
    radius: f32,
    mut builders: SwappableBuilders<'_>,
) {
    let dot_prod = before_unit_normal.dot(after_unit_normal);
    if dot_to_angle_type(dot_prod) == AngleType::NearlyLine {
        return;
    }

    let mut before = before_unit_normal;
    let mut after = after_unit_normal;
    let mut dir = PathDirection::Cw;
    if !is_clockwise(before, after) {
        builders.swap();
        before = pt_neg(before);
        after = pt_neg(after);
        dir = PathDirection::Ccw;
    }

    let ts = Transform::new(radius, 0.0, 0.0, radius, pivot.x, pivot.y);
    let mut conics = [Conic::default(); 5];
    if let Some(conics) = Conic::build_unit_arc(before, after, dir, ts, &mut conics) {
        for conic in conics {
            builders
                .outer
                .conic_points_to(conic.points[1], conic.points[2], conic.weight);
        }
        after = pt_scale(after, radius);
        handle_inner_join(pivot, after, builders.inner);
    }
}

#[allow(clippy::too_many_arguments)]
fn miter_joiner(
    before_unit_normal: Point,
    pivot: Point,
    after_unit_normal: Point,
    radius: f32,
    inv_miter_limit: f32,
    prev_is_line: bool,
    curr_is_line: bool,
    mut builders: SwappableBuilders<'_>,
) {
    fn do_blunt(builders: SwappableBuilders<'_>, pivot: Point, radius: f32, after: Point) {
        let after = pt_scale(after, radius);
        builders.outer.line_to(pivot.x + after.x, pivot.y + after.y);
        handle_inner_join(pivot, after, builders.inner);
    }

    fn do_miter(
        builders: SwappableBuilders<'_>,
        pivot: Point,
        radius: f32,
        prev_is_line: bool,
        curr_is_line: bool,
        mid: Point,
        after: Point,
    ) {
        let after = pt_scale(after, radius);
        if prev_is_line {
            builders
                .outer
                .set_last_point(Point::new(pivot.x + mid.x, pivot.y + mid.y));
        } else {
            builders.outer.line_to(pivot.x + mid.x, pivot.y + mid.y);
        }
        if !curr_is_line {
            builders.outer.line_to(pivot.x + after.x, pivot.y + after.y);
        }
        handle_inner_join(pivot, after, builders.inner);
    }

    let dot_prod = before_unit_normal.dot(after_unit_normal);
    let angle_type = dot_to_angle_type(dot_prod);
    if angle_type == AngleType::NearlyLine {
        return;
    }

    let mut before = before_unit_normal;
    let mut after = after_unit_normal;
    if angle_type == AngleType::Nearly180 {
        do_blunt(builders, pivot, radius, after);
        return;
    }

    let ccw = !is_clockwise(before, after);
    if ccw {
        builders.swap();
        before = pt_neg(before);
        after = pt_neg(after);
    }

    if dot_prod == 0.0 && inv_miter_limit <= SCALAR_ROOT_2_OVER_2 {
        let mid = pt_scale(before + after, radius);
        do_miter(
            builders,
            pivot,
            radius,
            prev_is_line,
            curr_is_line,
            mid,
            after,
        );
        return;
    }

    let mut mid = if angle_type == AngleType::Sharp {
        let m = Point::new(after.y - before.y, before.x - after.x);
        if ccw { pt_neg(m) } else { m }
    } else {
        Point::new(before.x + after.x, before.y + after.y)
    };

    let sin_half_angle = ((1.0 + dot_prod) * 0.5).sqrt();
    if sin_half_angle < inv_miter_limit {
        do_blunt(builders, pivot, radius, after);
        return;
    }

    pt_set_length(&mut mid, radius / sin_half_angle);
    do_miter(
        builders,
        pivot,
        radius,
        prev_is_line,
        curr_is_line,
        mid,
        after,
    );
}
