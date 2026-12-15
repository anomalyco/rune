// Copyright 2006-2014 Google Inc. / The Android Open Source Project
// Copyright 2020 Yevhenii Reizner
//
// Derived from Skia and `tiny-skia-path` under the BSD-3-Clause license;
// see `crates/rune-text/LICENSE-BSD-3-CLAUSE`.

#![forbid(unsafe_code)]
//! Curve linearity reduction, conic evaluation, and stroke-quad geometric tests for
//! [`super::PathStroker`].

use zeno::Point;

use crate::path_stroke::geom::{
    NormalizedF32, NormalizedF32Exclusive, eval_cubic_pos_at, eval_quad_at,
    find_cubic_max_curvature, find_quad_max_curvature, find_unit_quad_roots, pt_can_normalize,
    pt_distance_sqd, pt_length_sqd, pt_set_length,
};

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum ReductionType {
    Point,
    Line,
    Quad,
    Degenerate,
    Degenerate2,
    Degenerate3,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum ResultType {
    Split,
    Degenerate,
    Quad,
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(super) enum IntersectRayType {
    CtrlPt,
    ResultType,
}

#[derive(Debug)]
pub(super) struct QuadConstruct {
    pub(super) quad: [Point; 3],
    pub(super) tangent_start: Point,
    pub(super) tangent_end: Point,
    pub(super) start_t: NormalizedF32,
    pub(super) mid_t: NormalizedF32,
    pub(super) end_t: NormalizedF32,
    pub(super) start_set: bool,
    pub(super) end_set: bool,
    pub(super) opposite_tangents: bool,
}

impl Default for QuadConstruct {
    fn default() -> Self {
        Self {
            quad: [Point::ZERO; 3],
            tangent_start: Point::ZERO,
            tangent_end: Point::ZERO,
            start_t: NormalizedF32::ZERO,
            mid_t: NormalizedF32::ZERO,
            end_t: NormalizedF32::ZERO,
            start_set: false,
            end_set: false,
            opposite_tangents: false,
        }
    }
}

impl QuadConstruct {
    pub(super) fn init(&mut self, start: NormalizedF32, end: NormalizedF32) -> bool {
        self.start_t = start;
        self.mid_t = NormalizedF32::new_clamped((start.get() + end.get()) * 0.5);
        self.end_t = end;
        self.start_set = false;
        self.end_set = false;
        self.start_t < self.mid_t && self.mid_t < self.end_t
    }

    pub(super) fn init_with_start(&mut self, parent: &Self) -> bool {
        if !self.init(parent.start_t, parent.mid_t) {
            return false;
        }
        self.quad[0] = parent.quad[0];
        self.tangent_start = parent.tangent_start;
        self.start_set = true;
        true
    }

    pub(super) fn init_with_end(&mut self, parent: &Self) -> bool {
        if !self.init(parent.mid_t, parent.end_t) {
            return false;
        }
        self.quad[2] = parent.quad[2];
        self.tangent_end = parent.tangent_end;
        self.end_set = true;
        true
    }
}

#[inline]
pub(super) fn degenerate_vector(v: Point) -> bool {
    !pt_can_normalize(v)
}

pub(super) fn check_quad_linear(quad: &[Point; 3]) -> (Point, ReductionType) {
    let degenerate_ab = degenerate_vector(quad[1] - quad[0]);
    let degenerate_bc = degenerate_vector(quad[2] - quad[1]);
    if degenerate_ab & degenerate_bc {
        return (Point::ZERO, ReductionType::Point);
    }
    if degenerate_ab | degenerate_bc {
        return (Point::ZERO, ReductionType::Line);
    }
    if !quad_in_line(quad) {
        return (Point::ZERO, ReductionType::Quad);
    }
    let t = find_quad_max_curvature(quad);
    if t == NormalizedF32::ZERO || t == NormalizedF32::ONE {
        return (Point::ZERO, ReductionType::Line);
    }
    (eval_quad_at(quad, t), ReductionType::Degenerate)
}

pub(super) fn check_conic_linear(conic: &[Point; 3], weight: f32) -> (Point, ReductionType) {
    let degenerate_ab = degenerate_vector(conic[1] - conic[0]);
    let degenerate_bc = degenerate_vector(conic[2] - conic[1]);
    if degenerate_ab & degenerate_bc {
        return (Point::ZERO, ReductionType::Point);
    }
    if degenerate_ab | degenerate_bc {
        return (Point::ZERO, ReductionType::Line);
    }
    if !quad_in_line(conic) {
        return (Point::ZERO, ReductionType::Quad);
    }
    let t = find_quad_max_curvature(conic).get();
    if t == 0.0 || t.is_nan() {
        return (Point::ZERO, ReductionType::Line);
    }
    (conic_eval(conic, weight, t), ReductionType::Degenerate)
}

/// `SkConic::evalAt` (`SkConicCoeff`): the point at `t`.
pub(super) fn conic_eval(conic: &[Point; 3], weight: f32, t: f32) -> Point {
    let (p0, p1, p2) = (conic[0], conic[1], conic[2]);
    let p1w = Point::new(p1.x * weight, p1.y * weight);
    let a = Point::new(p2.x - (p1w.x + p1w.x) + p0.x, p2.y - (p1w.y + p1w.y) + p0.y);
    let b = Point::new(
        (p1w.x - p0.x) + (p1w.x - p0.x),
        (p1w.y - p0.y) + (p1w.y - p0.y),
    );
    let db = (weight - 1.0) + (weight - 1.0);
    let da = 0.0 - db;
    let numer = Point::new((a.x * t + b.x) * t + p0.x, (a.y * t + b.y) * t + p0.y);
    let denom = (da * t + db) * t + 1.0;
    Point::new(numer.x / denom, numer.y / denom)
}

/// `SkConic::evalTangentAt`.
pub(super) fn conic_eval_tangent(conic: &[Point; 3], weight: f32, t: f32) -> Point {
    let (p0, p1, p2) = (conic[0], conic[1], conic[2]);
    if (t == 0.0 && p0 == p1) || (t == 1.0 && p1 == p2) {
        return p2 - p0;
    }
    let p20 = p2 - p0;
    let p10 = p1 - p0;
    let c = Point::new(weight * p10.x, weight * p10.y);
    let a = Point::new(weight * p20.x - p20.x, weight * p20.y - p20.y);
    let b = Point::new(p20.x - c.x - c.x, p20.y - c.y - c.y);
    Point::new((a.x * t + b.x) * t + c.x, (a.y * t + b.y) * t + c.y)
}

fn quad_in_line(quad: &[Point; 3]) -> bool {
    let mut pt_max = -1.0;
    let mut outer1 = 0;
    let mut outer2 = 0;
    for index in 0..2 {
        for inner in index + 1..3 {
            let diff = quad[inner] - quad[index];
            let test_max = diff.x.abs().max(diff.y.abs());
            if pt_max < test_max {
                outer1 = index;
                outer2 = inner;
                pt_max = test_max;
            }
        }
    }
    let mid = outer1 ^ outer2 ^ 3;
    let line_slop = pt_max * pt_max * 0.000_005;
    pt_to_line(quad[mid], quad[outer1], quad[outer2]) <= line_slop
}

/// Squared distance from `pt` to the segment starting at `line_start` along vector `tangent`.
pub(super) fn pt_to_tangent_line(pt: Point, line_start: Point, tangent: Point) -> f32 {
    let ab0 = pt - line_start;
    let numer = tangent.dot(ab0);
    let denom = tangent.dot(tangent);
    let t = numer / denom;
    if (0.0..=1.0).contains(&t) {
        let hit = Point::new(line_start.x + tangent.x * t, line_start.y + tangent.y * t);
        pt_distance_sqd(hit, pt)
    } else {
        pt_distance_sqd(pt, line_start)
    }
}

pub(super) fn pt_to_line(pt: Point, line_start: Point, line_end: Point) -> f32 {
    let dxy = line_end - line_start;
    let ab0 = pt - line_start;
    let numer = dxy.dot(ab0);
    let denom = dxy.dot(dxy);
    let t = numer / denom;
    if (0.0..=1.0).contains(&t) {
        let hit = Point::new(
            line_start.x * (1.0 - t) + line_end.x * t,
            line_start.y * (1.0 - t) + line_end.y * t,
        );
        pt_distance_sqd(hit, pt)
    } else {
        pt_distance_sqd(pt, line_start)
    }
}

pub(super) fn intersect_quad_ray<'a>(
    line: &[Point; 2],
    quad: &[Point; 3],
    roots: &'a mut [NormalizedF32Exclusive; 3],
) -> &'a [NormalizedF32Exclusive] {
    let vec = line[1] - line[0];
    let mut r = [0.0; 3];
    for n in 0..3 {
        r[n] = (quad[n].y - line[0].y) * vec.x - (quad[n].x - line[0].x) * vec.y;
    }
    let a = r[2] + (r[0] - 2.0 * r[1]);
    let b = r[1] - r[0];
    let len = find_unit_quad_roots(a, 2.0 * b, r[0], roots);
    &roots[0..len]
}

#[inline]
pub(super) fn points_within_dist(near_pt: Point, far_pt: Point, limit: f32) -> bool {
    pt_distance_sqd(near_pt, far_pt) <= limit * limit
}

pub(super) fn sharp_angle(quad: &[Point; 3]) -> bool {
    let mut smaller = quad[1] - quad[0];
    let mut larger = quad[1] - quad[2];
    let smaller_len = pt_length_sqd(smaller);
    let mut larger_len = pt_length_sqd(larger);
    if smaller_len > larger_len {
        std::mem::swap(&mut smaller, &mut larger);
        larger_len = smaller_len;
    }
    if !pt_set_length(&mut smaller, larger_len) {
        return false;
    }
    smaller.dot(larger) > 0.0
}

pub(super) fn pt_in_quad_bounds(quad: &[Point; 3], pt: Point, inv_res_scale: f32) -> bool {
    let x_min = quad[0].x.min(quad[1].x).min(quad[2].x);
    if pt.x + inv_res_scale < x_min {
        return false;
    }
    let x_max = quad[0].x.max(quad[1].x).max(quad[2].x);
    if pt.x - inv_res_scale > x_max {
        return false;
    }
    let y_min = quad[0].y.min(quad[1].y).min(quad[2].y);
    if pt.y + inv_res_scale < y_min {
        return false;
    }
    let y_max = quad[0].y.max(quad[1].y).max(quad[2].y);
    pt.y - inv_res_scale <= y_max
}

pub(super) fn check_cubic_linear(
    cubic: &[Point; 4],
    reduction: &mut [Point; 3],
    tangent_pt: Option<&mut Point>,
) -> ReductionType {
    let degenerate_ab = degenerate_vector(cubic[1] - cubic[0]);
    let degenerate_bc = degenerate_vector(cubic[2] - cubic[1]);
    let degenerate_cd = degenerate_vector(cubic[3] - cubic[2]);
    if degenerate_ab & degenerate_bc & degenerate_cd {
        return ReductionType::Point;
    }
    if degenerate_ab as i32 + degenerate_bc as i32 + degenerate_cd as i32 == 2 {
        return ReductionType::Line;
    }
    if !cubic_in_line(cubic) {
        if let Some(tangent_pt) = tangent_pt {
            *tangent_pt = if degenerate_ab { cubic[2] } else { cubic[1] };
        }
        return ReductionType::Quad;
    }

    let mut t_values = [NormalizedF32::ZERO; 3];
    let t_values = find_cubic_max_curvature(cubic, &mut t_values);
    let mut r_count = 0;
    for &t in t_values {
        if 0.0 >= t.get() || t.get() >= 1.0 {
            continue;
        }
        reduction[r_count] = eval_cubic_pos_at(cubic, t);
        if reduction[r_count] != cubic[0] && reduction[r_count] != cubic[3] {
            r_count += 1;
        }
    }
    match r_count {
        0 => ReductionType::Line,
        1 => ReductionType::Degenerate,
        2 => ReductionType::Degenerate2,
        3 => ReductionType::Degenerate3,
        _ => unreachable!(),
    }
}

fn cubic_in_line(cubic: &[Point; 4]) -> bool {
    let mut pt_max = -1.0;
    let mut outer1 = 0;
    let mut outer2 = 0;
    for index in 0..3 {
        for inner in index + 1..4 {
            let diff = cubic[inner] - cubic[index];
            let test_max = diff.x.abs().max(diff.y.abs());
            if pt_max < test_max {
                outer1 = index;
                outer2 = inner;
                pt_max = test_max;
            }
        }
    }
    let mid1 = (1 + (2 >> outer2)) >> outer1;
    let mid2 = outer1 ^ outer2 ^ mid1;
    let line_slop = pt_max * pt_max * 0.000_01;
    pt_to_line(cubic[mid1], cubic[outer1], cubic[outer2]) <= line_slop
        && pt_to_line(cubic[mid2], cubic[outer1], cubic[outer2]) <= line_slop
}
