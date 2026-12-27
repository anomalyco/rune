// Copyright 2006-2014 Google Inc. / The Android Open Source Project
// Copyright 2020 Yevhenii Reizner
//
// Derived from Skia and `tiny-skia-path` under the BSD-3-Clause license;
// see `crates/rune-svg/LICENSE-BSD-3-CLAUSE`.

//! Quad, weighted conic, and cubic curve stroking for [`PathStroker`], matching Skia's
//! `SkPathStroker` (weighted conics, degenerate-line fallback at `RECURSIVE_LIMITS`, and
//! vector-form `pt_to_tangent_line`).

use crate::geom::{Join, Point};

use super::reduce::{
    IntersectRayType, QuadConstruct, ReductionType, ResultType, check_conic_linear,
    check_cubic_linear, check_quad_linear, conic_eval, conic_eval_tangent, degenerate_vector,
    intersect_quad_ray, points_within_dist, pt_in_quad_bounds, pt_to_line, pt_to_tangent_line,
    sharp_angle,
};
use super::{PathStroker, StrokeType, set_normal_unit_normal, set_normal_unit_normal2};
use crate::path_stroke::SegmentsIter;
use crate::path_stroke::geom::{
    NormalizedF32, NormalizedF32Exclusive, chop_cubic_at2, eval_cubic_pos_at,
    eval_cubic_tangent_at, eval_quad_at, eval_quad_tangent_at, find_cubic_cusp,
    find_cubic_inflections, is_nearly_zero, new_t_values, pt_is_zero, pt_set_length,
};

const QUAD_RECURSIVE_LIMIT: usize = 3;
const CONIC_RECURSIVE_LIMIT: usize = 2;

// 3x limits seen in practice for normal cubics (5, 26) and quads/conics (11).
const RECURSIVE_LIMITS: [i32; 4] = [5 * 3, 26 * 3, 11 * 3, 11 * 3];
// Relative tolerance floor (64 f32 ULPs) so huge coordinates converge despite f32 quantization.
const ULP_TOL_FACTOR: f32 = 64.0 * f32::EPSILON;

#[inline]
fn pt_mag(p: Point) -> f32 { p.x.abs().max(p.y.abs()) }

impl PathStroker {
    #[inline]
    fn consume_step(&mut self) -> bool {
        if self.remaining_steps == 0 {
            self.budget_exceeded = true;
            return false;
        }
        self.remaining_steps -= 1;
        true
    }
    pub(super) fn quad_to(&mut self, p1: Point, p2: Point, iter: Option<&SegmentsIter<'_>>) {
        let quad = [self.prev_pt, p1, p2];
        let (reduction, reduction_type) = check_quad_linear(&quad);
        if reduction_type == ReductionType::Point || reduction_type == ReductionType::Line {
            self.line_to(p2, iter);
            return;
        }
        if reduction_type == ReductionType::Degenerate {
            self.line_to(reduction, None);
            let save_join = self.join;
            self.join = Join::Round;
            self.line_to(p2, None);
            self.join = save_join;
            return;
        }

        let mut normal_ab = Point::ZERO;
        let mut unit_ab = Point::ZERO;
        let mut normal_bc = Point::ZERO;
        let mut unit_bc = Point::ZERO;
        if !self.pre_join_to(p1, false, &mut normal_ab, &mut unit_ab) {
            self.line_to(p2, iter);
            return;
        }

        let mut quad_points = QuadConstruct::default();
        self.init_quad(
            StrokeType::Outer,
            NormalizedF32::ZERO,
            NormalizedF32::ONE,
            &mut quad_points,
        );
        self.quad_stroke(&quad, &mut quad_points);
        self.init_quad(
            StrokeType::Inner,
            NormalizedF32::ZERO,
            NormalizedF32::ONE,
            &mut quad_points,
        );
        self.quad_stroke(&quad, &mut quad_points);

        if !set_normal_unit_normal(
            quad[1],
            quad[2],
            self.res_scale,
            self.radius,
            &mut normal_bc,
            &mut unit_bc,
        ) {
            normal_bc = normal_ab;
            unit_bc = unit_ab;
        }
        self.post_join_to(p2, normal_bc, unit_bc);
    }

    pub(super) fn conic_to(
        &mut self,
        p1: Point,
        p2: Point,
        weight: f32,
        iter: Option<&SegmentsIter<'_>>,
    ) {
        let conic = [self.prev_pt, p1, p2];
        let (reduction, reduction_type) = check_conic_linear(&conic, weight);
        if reduction_type == ReductionType::Point || reduction_type == ReductionType::Line {
            self.line_to(p2, iter);
            return;
        }
        if reduction_type == ReductionType::Degenerate {
            self.line_to(reduction, None);
            let save_join = self.join;
            self.join = Join::Round;
            self.line_to(p2, None);
            self.join = save_join;
            return;
        }

        let mut normal_ab = Point::ZERO;
        let mut unit_ab = Point::ZERO;
        let mut normal_bc = Point::ZERO;
        let mut unit_bc = Point::ZERO;
        if !self.pre_join_to(p1, false, &mut normal_ab, &mut unit_ab) {
            self.line_to(p2, iter);
            return;
        }

        let mut quad_points = QuadConstruct::default();
        self.init_quad(
            StrokeType::Outer,
            NormalizedF32::ZERO,
            NormalizedF32::ONE,
            &mut quad_points,
        );
        self.conic_stroke(&conic, weight, &mut quad_points);
        self.init_quad(
            StrokeType::Inner,
            NormalizedF32::ZERO,
            NormalizedF32::ONE,
            &mut quad_points,
        );
        self.conic_stroke(&conic, weight, &mut quad_points);

        if !set_normal_unit_normal(
            conic[1],
            conic[2],
            self.res_scale,
            self.radius,
            &mut normal_bc,
            &mut unit_bc,
        ) {
            normal_bc = normal_ab;
            unit_bc = unit_ab;
        }
        self.post_join_to(p2, normal_bc, unit_bc);
    }

    pub(super) fn cubic_to(
        &mut self,
        pt1: Point,
        pt2: Point,
        pt3: Point,
        iter: Option<&SegmentsIter<'_>>,
    ) {
        let cubic = [self.prev_pt, pt1, pt2, pt3];
        let mut reduction = [Point::ZERO; 3];
        let mut tangent_pt = Point::ZERO;
        let reduction_type = check_cubic_linear(&cubic, &mut reduction, Some(&mut tangent_pt));
        if reduction_type == ReductionType::Point || reduction_type == ReductionType::Line {
            self.line_to(pt3, iter);
            return;
        }
        if ReductionType::Degenerate <= reduction_type
            && reduction_type <= ReductionType::Degenerate3
        {
            self.line_to(reduction[0], None);
            let save_join = self.join;
            self.join = Join::Round;
            if ReductionType::Degenerate2 <= reduction_type {
                self.line_to(reduction[1], None);
            }
            if reduction_type == ReductionType::Degenerate3 {
                self.line_to(reduction[2], None);
            }
            self.line_to(pt3, None);
            self.join = save_join;
            return;
        }

        let mut normal_ab = Point::ZERO;
        let mut unit_ab = Point::ZERO;
        let mut normal_cd = Point::ZERO;
        let mut unit_cd = Point::ZERO;
        if !self.pre_join_to(tangent_pt, false, &mut normal_ab, &mut unit_ab) {
            self.line_to(pt3, iter);
            return;
        }

        let mut t_values = new_t_values();
        let t_values = find_cubic_inflections(&cubic, &mut t_values);
        let mut last_t = NormalizedF32::ZERO;
        for index in 0..=t_values.len() {
            let next_t = t_values
                .get(index)
                .map_or(NormalizedF32::ONE, |n| n.to_normalized());
            let mut quad_points = QuadConstruct::default();
            self.init_quad(StrokeType::Outer, last_t, next_t, &mut quad_points);
            self.cubic_stroke(&cubic, &mut quad_points);
            self.init_quad(StrokeType::Inner, last_t, next_t, &mut quad_points);
            self.cubic_stroke(&cubic, &mut quad_points);
            last_t = next_t;
        }

        if let Some(cusp) = find_cubic_cusp(&cubic) {
            let cusp_loc = eval_cubic_pos_at(&cubic, cusp.to_normalized());
            self.cusper.push_circle(cusp_loc.x, cusp_loc.y, self.radius);
        }

        self.set_cubic_end_normal(&cubic, normal_ab, unit_ab, &mut normal_cd, &mut unit_cd);
        self.post_join_to(pt3, normal_cd, unit_cd);
    }

    fn init_quad(
        &mut self,
        stroke_type: StrokeType,
        start: NormalizedF32,
        end: NormalizedF32,
        quad_points: &mut QuadConstruct,
    ) {
        self.stroke_type = stroke_type;
        self.found_tangents = false;
        quad_points.init(start, end);
    }

    fn quad_stroke(&mut self, quad: &[Point; 3], quad_points: &mut QuadConstruct) -> bool {
        if !self.consume_step() { return false; }
        let result_type = self.compare_quad_quad(quad, quad_points);
        if result_type == ResultType::Quad {
            let path = if self.stroke_type == StrokeType::Outer {
                &mut self.outer
            } else {
                &mut self.inner
            };
            path.quad_to(
                quad_points.quad[1].x,
                quad_points.quad[1].y,
                quad_points.quad[2].x,
                quad_points.quad[2].y,
            );
            return true;
        }
        if result_type == ResultType::Degenerate {
            self.add_degenerate_line(quad_points);
            return true;
        }
        if !quad_points.quad[2].x.is_finite() || !quad_points.quad[2].y.is_finite() {
            return false;
        }

        self.recursion_depth += 1;
        if self.recursion_depth > RECURSIVE_LIMITS[QUAD_RECURSIVE_LIMIT] {
            self.add_degenerate_line(quad_points);
            self.recursion_depth -= 1;
            return true;
        }

        let mut half = QuadConstruct::default();
        if !half.init_with_start(quad_points) {
            self.add_degenerate_line(quad_points);
            self.recursion_depth -= 1;
            return true;
        }
        if !self.quad_stroke(quad, &mut half) {
            return false;
        }

        if !half.init_with_end(quad_points) {
            self.add_degenerate_line(quad_points);
            self.recursion_depth -= 1;
            return true;
        }
        if !self.quad_stroke(quad, &mut half) {
            return false;
        }

        self.recursion_depth -= 1;
        true
    }

    fn conic_stroke(
        &mut self,
        conic: &[Point; 3],
        weight: f32,
        quad_points: &mut QuadConstruct,
    ) -> bool {
        if !self.consume_step() { return false; }
        let result_type = self.compare_quad_conic(conic, weight, quad_points);
        if result_type == ResultType::Quad {
            let path = if self.stroke_type == StrokeType::Outer {
                &mut self.outer
            } else {
                &mut self.inner
            };
            path.quad_to(
                quad_points.quad[1].x,
                quad_points.quad[1].y,
                quad_points.quad[2].x,
                quad_points.quad[2].y,
            );
            return true;
        }
        if result_type == ResultType::Degenerate {
            self.add_degenerate_line(quad_points);
            return true;
        }
        if !quad_points.quad[2].x.is_finite() || !quad_points.quad[2].y.is_finite() {
            return false;
        }

        self.recursion_depth += 1;
        if self.recursion_depth > RECURSIVE_LIMITS[CONIC_RECURSIVE_LIMIT] {
            self.add_degenerate_line(quad_points);
            self.recursion_depth -= 1;
            return true;
        }

        let mut half = QuadConstruct::default();
        if !half.init_with_start(quad_points) {
            self.add_degenerate_line(quad_points);
            self.recursion_depth -= 1;
            return true;
        }
        if !self.conic_stroke(conic, weight, &mut half) {
            return false;
        }

        if !half.init_with_end(quad_points) {
            self.add_degenerate_line(quad_points);
            self.recursion_depth -= 1;
            return true;
        }
        if !self.conic_stroke(conic, weight, &mut half) {
            return false;
        }

        self.recursion_depth -= 1;
        true
    }

    fn cubic_stroke(&mut self, cubic: &[Point; 4], quad_points: &mut QuadConstruct) -> bool {
        if !self.consume_step() { return false; }
        if !self.found_tangents {
            let result_type = self.tangents_meet(cubic, quad_points);
            if result_type != ResultType::Quad {
                let mag = pt_mag(quad_points.quad[0]).max(pt_mag(quad_points.quad[2]));
                let tol = self.inv_res_scale.max(mag * ULP_TOL_FACTOR);
                let ok = points_within_dist(quad_points.quad[0], quad_points.quad[2], tol);
                if (result_type == ResultType::Degenerate || ok)
                    && self.cubic_mid_on_line(cubic, quad_points)
                {
                    self.add_degenerate_line(quad_points);
                    return true;
                }
            } else {
                self.found_tangents = true;
            }
        }

        if self.found_tangents {
            let result_type = self.compare_quad_cubic(cubic, quad_points);
            if result_type == ResultType::Quad {
                let stroke = &quad_points.quad;
                let path = if self.stroke_type == StrokeType::Outer {
                    &mut self.outer
                } else {
                    &mut self.inner
                };
                path.quad_to(stroke[1].x, stroke[1].y, stroke[2].x, stroke[2].y);
                return true;
            }
            if result_type == ResultType::Degenerate && !quad_points.opposite_tangents {
                self.add_degenerate_line(quad_points);
                return true;
            }
        }

        if !quad_points.quad[2].x.is_finite() || !quad_points.quad[2].y.is_finite() {
            return false;
        }

        self.recursion_depth += 1;
        if self.recursion_depth > RECURSIVE_LIMITS[self.found_tangents as usize] {
            self.add_degenerate_line(quad_points);
            self.recursion_depth -= 1;
            return true;
        }

        let mut half = QuadConstruct::default();
        if !half.init_with_start(quad_points) {
            self.add_degenerate_line(quad_points);
            self.recursion_depth -= 1;
            return true;
        }
        if !self.cubic_stroke(cubic, &mut half) {
            return false;
        }

        if !half.init_with_end(quad_points) {
            self.add_degenerate_line(quad_points);
            self.recursion_depth -= 1;
            return true;
        }
        if !self.cubic_stroke(cubic, &mut half) {
            return false;
        }

        self.recursion_depth -= 1;
        true
    }

    fn compare_quad_quad(&self, quad: &[Point; 3], quad_points: &mut QuadConstruct) -> ResultType {
        if !quad_points.start_set {
            let mut start = Point::ZERO;
            self.quad_perp_ray(
                quad,
                quad_points.start_t,
                &mut start,
                &mut quad_points.quad[0],
                Some(&mut quad_points.tangent_start),
            );
            quad_points.start_set = true;
        }
        if !quad_points.end_set {
            let mut end = Point::ZERO;
            self.quad_perp_ray(
                quad,
                quad_points.end_t,
                &mut end,
                &mut quad_points.quad[2],
                Some(&mut quad_points.tangent_end),
            );
            quad_points.end_set = true;
        }

        let result_type = self.intersect_ray(IntersectRayType::CtrlPt, quad_points);
        if result_type != ResultType::Quad {
            return result_type;
        }

        let mut ray0 = Point::ZERO;
        let mut ray1 = Point::ZERO;
        self.quad_perp_ray(quad, quad_points.mid_t, &mut ray1, &mut ray0, None);
        let q = quad_points.quad;
        self.stroke_close_enough(&q, &[ray0, ray1], quad_points)
    }

    fn compare_quad_conic(
        &self,
        conic: &[Point; 3],
        weight: f32,
        quad_points: &mut QuadConstruct,
    ) -> ResultType {
        if !quad_points.start_set {
            let mut start = Point::ZERO;
            self.conic_perp_ray(
                conic,
                weight,
                quad_points.start_t,
                &mut start,
                &mut quad_points.quad[0],
                Some(&mut quad_points.tangent_start),
            );
            quad_points.start_set = true;
        }
        if !quad_points.end_set {
            let mut end = Point::ZERO;
            self.conic_perp_ray(
                conic,
                weight,
                quad_points.end_t,
                &mut end,
                &mut quad_points.quad[2],
                Some(&mut quad_points.tangent_end),
            );
            quad_points.end_set = true;
        }

        let result_type = self.intersect_ray(IntersectRayType::CtrlPt, quad_points);
        if result_type != ResultType::Quad {
            return result_type;
        }

        let mut ray0 = Point::ZERO;
        let mut ray1 = Point::ZERO;
        self.conic_perp_ray(conic, weight, quad_points.mid_t, &mut ray1, &mut ray0, None);
        let q = quad_points.quad;
        self.stroke_close_enough(&q, &[ray0, ray1], quad_points)
    }

    fn compare_quad_cubic(
        &self,
        cubic: &[Point; 4],
        quad_points: &mut QuadConstruct,
    ) -> ResultType {
        self.cubic_quad_ends(cubic, quad_points);
        let result_type = self.intersect_ray(IntersectRayType::CtrlPt, quad_points);
        if result_type != ResultType::Quad {
            return result_type;
        }

        let mut ray0 = Point::ZERO;
        let mut ray1 = Point::ZERO;
        self.cubic_perp_ray(cubic, quad_points.mid_t, &mut ray1, &mut ray0, None);
        let q = quad_points.quad;
        self.stroke_close_enough(&q, &[ray0, ray1], quad_points)
    }

    fn cubic_quad_ends(&self, cubic: &[Point; 4], quad_points: &mut QuadConstruct) {
        if !quad_points.start_set {
            let mut start = Point::ZERO;
            self.cubic_perp_ray(
                cubic,
                quad_points.start_t,
                &mut start,
                &mut quad_points.quad[0],
                Some(&mut quad_points.tangent_start),
            );
            quad_points.start_set = true;
        }
        if !quad_points.end_set {
            let mut end = Point::ZERO;
            self.cubic_perp_ray(
                cubic,
                quad_points.end_t,
                &mut end,
                &mut quad_points.quad[2],
                Some(&mut quad_points.tangent_end),
            );
            quad_points.end_set = true;
        }
    }

    fn cubic_mid_on_line(&self, cubic: &[Point; 4], quad_points: &QuadConstruct) -> bool {
        let mut cubic_mid = Point::ZERO;
        let mut stroke_mid = Point::ZERO;
        self.cubic_perp_ray(
            cubic,
            quad_points.mid_t,
            &mut cubic_mid,
            &mut stroke_mid,
            None,
        );
        pt_to_line(stroke_mid, quad_points.quad[0], quad_points.quad[2])
            < self.inv_res_scale_squared
    }

    fn quad_perp_ray(
        &self,
        quad: &[Point; 3],
        t: NormalizedF32,
        tp: &mut Point,
        on_p: &mut Point,
        tangent: Option<&mut Point>,
    ) {
        *tp = eval_quad_at(quad, t);
        let mut dxy = eval_quad_tangent_at(quad, t);
        if pt_is_zero(dxy) {
            dxy = quad[2] - quad[0];
        }
        self.set_ray_points(*tp, &mut dxy, on_p, tangent);
    }

    fn conic_perp_ray(
        &self,
        conic: &[Point; 3],
        weight: f32,
        t: NormalizedF32,
        tp: &mut Point,
        on_p: &mut Point,
        tangent: Option<&mut Point>,
    ) {
        *tp = conic_eval(conic, weight, t.get());
        let mut dxy = conic_eval_tangent(conic, weight, t.get());
        if pt_is_zero(dxy) {
            dxy = conic[2] - conic[0];
        }
        self.set_ray_points(*tp, &mut dxy, on_p, tangent);
    }

    fn cubic_perp_ray(
        &self,
        cubic: &[Point; 4],
        t: NormalizedF32,
        t_pt: &mut Point,
        on_pt: &mut Point,
        tangent: Option<&mut Point>,
    ) {
        *t_pt = eval_cubic_pos_at(cubic, t);
        let mut dxy = eval_cubic_tangent_at(cubic, t);
        let mut chopped = [Point::ZERO; 7];
        if dxy.x == 0.0 && dxy.y == 0.0 {
            let mut c_points: &[Point] = cubic;
            if is_nearly_zero(t.get()) {
                dxy = cubic[2] - cubic[0];
            } else if is_nearly_zero(1.0 - t.get()) {
                dxy = cubic[3] - cubic[1];
            } else if let Some(te) = NormalizedF32Exclusive::new(t.get()) {
                chop_cubic_at2(cubic, te, &mut chopped);
                dxy = chopped[3] - chopped[2];
                if dxy.x == 0.0 && dxy.y == 0.0 {
                    dxy = chopped[3] - chopped[1];
                    c_points = &chopped;
                }
            }
            if dxy.x == 0.0 && dxy.y == 0.0 {
                dxy = c_points[3] - c_points[0];
            }
        }
        self.set_ray_points(*t_pt, &mut dxy, on_pt, tangent);
    }

    fn set_ray_points(
        &self,
        tp: Point,
        dxy: &mut Point,
        on_p: &mut Point,
        tangent: Option<&mut Point>,
    ) {
        if !pt_set_length(dxy, self.radius) {
            *dxy = Point::new(self.radius, 0.0);
        }
        let axis_flip = self.stroke_type as i32 as f32;
        on_p.x = tp.x + axis_flip * dxy.y;
        on_p.y = tp.y - axis_flip * dxy.x;
        if let Some(tangent) = tangent {
            *tangent = *dxy;
        }
    }

    fn set_cubic_end_normal(
        &self,
        cubic: &[Point; 4],
        normal_ab: Point,
        unit_normal_ab: Point,
        normal_cd: &mut Point,
        unit_normal_cd: &mut Point,
    ) {
        let mut ab = cubic[1] - cubic[0];
        let mut cd = cubic[3] - cubic[2];
        let mut degenerate_ab = degenerate_vector(ab);
        let mut degenerate_cb = degenerate_vector(cd);

        if degenerate_ab && degenerate_cb {
            *normal_cd = normal_ab;
            *unit_normal_cd = unit_normal_ab;
            return;
        }
        if degenerate_ab {
            ab = cubic[2] - cubic[0];
            degenerate_ab = degenerate_vector(ab);
        }
        if degenerate_cb {
            cd = cubic[3] - cubic[1];
            degenerate_cb = degenerate_vector(cd);
        }
        if degenerate_ab || degenerate_cb {
            *normal_cd = normal_ab;
            *unit_normal_cd = unit_normal_ab;
            return;
        }
        let res = set_normal_unit_normal2(cd, self.radius, normal_cd, unit_normal_cd);
        debug_assert!(res);
    }

    fn add_degenerate_line(&mut self, quad_points: &QuadConstruct) {
        let path = if self.stroke_type == StrokeType::Outer {
            &mut self.outer
        } else {
            &mut self.inner
        };
        path.line_to(quad_points.quad[2].x, quad_points.quad[2].y);
    }

    fn stroke_close_enough(
        &self,
        stroke: &[Point; 3],
        ray: &[Point; 2],
        quad_points: &QuadConstruct,
    ) -> ResultType {
        let stroke_mid = eval_quad_at(stroke, NormalizedF32::HALF);
        let mag = pt_mag(stroke[0]).max(pt_mag(stroke[1])).max(pt_mag(stroke[2])).max(pt_mag(ray[0]));
        let tol = self.inv_res_scale.max(mag * ULP_TOL_FACTOR);
        if points_within_dist(ray[0], stroke_mid, tol) {
            return if sharp_angle(&quad_points.quad) {
                ResultType::Split
            } else {
                ResultType::Quad
            };
        }
        if !pt_in_quad_bounds(stroke, ray[0], tol) {
            return ResultType::Split;
        }

        let mut roots = new_t_values();
        let roots = intersect_quad_ray(ray, stroke, &mut roots);
        if roots.len() != 1 {
            return ResultType::Split;
        }

        let quad_pt = eval_quad_at(stroke, roots[0].to_normalized());
        let error = tol * (1.0 - (roots[0].get() - 0.5).abs() * 2.0);
        if points_within_dist(ray[0], quad_pt, error) {
            return if sharp_angle(&quad_points.quad) {
                ResultType::Split
            } else {
                ResultType::Quad
            };
        }
        ResultType::Split
    }

    fn intersect_ray(
        &self,
        intersect_ray_type: IntersectRayType,
        quad_points: &mut QuadConstruct,
    ) -> ResultType {
        let start = quad_points.quad[0];
        let end = quad_points.quad[2];
        let a_len = quad_points.tangent_start;
        let b_len = quad_points.tangent_end;

        let denom = a_len.cross(b_len);
        if denom == 0.0 || !denom.is_finite() {
            quad_points.opposite_tangents = a_len.dot(b_len) < 0.0;
            return ResultType::Degenerate;
        }

        quad_points.opposite_tangents = false;
        let ab0 = start - end;
        let mut numer_a = b_len.cross(ab0);
        let numer_b = a_len.cross(ab0);
        if (numer_a >= 0.0) == (numer_b >= 0.0) {
            let dist1 = pt_to_tangent_line(start, end, quad_points.tangent_end);
            let dist2 = pt_to_tangent_line(end, start, quad_points.tangent_start);
            let tol = self.inv_res_scale.max(pt_mag(start).max(pt_mag(end)) * ULP_TOL_FACTOR);
            let tol_sq = self.inv_res_scale_squared.max(tol * tol);
            return if dist1.max(dist2) <= tol_sq {
                ResultType::Degenerate
            } else {
                ResultType::Split
            };
        }

        numer_a /= denom;
        if numer_a > numer_a - 1.0 {
            if intersect_ray_type == IntersectRayType::CtrlPt {
                quad_points.quad[1].x = start.x + quad_points.tangent_start.x * numer_a;
                quad_points.quad[1].y = start.y + quad_points.tangent_start.y * numer_a;
            }
            return ResultType::Quad;
        }

        quad_points.opposite_tangents = a_len.dot(b_len) < 0.0;
        ResultType::Degenerate
    }

    fn tangents_meet(&self, cubic: &[Point; 4], quad_points: &mut QuadConstruct) -> ResultType {
        self.cubic_quad_ends(cubic, quad_points);
        self.intersect_ray(IntersectRayType::ResultType, quad_points)
    }
}
