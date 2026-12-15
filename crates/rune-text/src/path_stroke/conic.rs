// Copyright 2006-2014 Google Inc. / The Android Open Source Project
// Copyright 2020 Yevhenii Reizner
//
// Derived from Skia and `tiny-skia-path` under the BSD-3-Clause license;
// see `crates/rune-text/LICENSE-BSD-3-CLAUSE`.

#![forbid(unsafe_code)]
//! Rational quadratic (conic) curve primitives matching Skia's `SkConic` and `SkAutoConicToQuads`.

use zeno::{Point, Transform};

use super::geom::{
    PathDirection, SCALAR_NEARLY_ZERO, SCALAR_ROOT_2_OVER_2, concat_transform, pt_almost_equal,
    pt_is_finite, pt_scale, pt_set_length, times_2, transform_map_points,
};

/// Rational quadratic (conic) curve segment.
#[derive(Copy, Clone, Default, Debug)]
pub(crate) struct Conic {
    pub(crate) points: [Point; 3],
    pub(crate) weight: f32,
}

impl Conic {
    #[inline]
    pub(crate) fn new(pt0: Point, pt1: Point, pt2: Point, weight: f32) -> Self {
        Self {
            points: [pt0, pt1, pt2],
            weight,
        }
    }

    #[inline]
    fn from_slice(points: &[Point], weight: f32) -> Self {
        Self {
            points: [points[0], points[1], points[2]],
            weight,
        }
    }

    fn compute_quad_pow2(&self, tolerance: f32) -> Option<u8> {
        if tolerance < 0.0 || !tolerance.is_finite() {
            return None;
        }
        if !pt_is_finite(self.points[0])
            || !pt_is_finite(self.points[1])
            || !pt_is_finite(self.points[2])
        {
            return None;
        }

        const MAX_CONIC_TO_QUAD_POW2: usize = 4;

        let a = self.weight - 1.0;
        let k = a / (4.0 * (2.0 + a));
        let x = k * (self.points[0].x - 2.0 * self.points[1].x + self.points[2].x);
        let y = k * (self.points[0].y - 2.0 * self.points[1].y + self.points[2].y);

        let mut error = (x * x + y * y).sqrt();
        let mut pow2 = 0u8;
        for _ in 0..MAX_CONIC_TO_QUAD_POW2 {
            if error <= tolerance {
                break;
            }
            error *= 0.25;
            pow2 += 1;
        }

        // As Skia: a conic within the tolerance of its hull's quad is that one quad (`pow2 >= 0`).
        Some(pow2)
    }

    fn chop_into_quads_pow2(&self, pow2: u8, points: &mut [Point]) -> u8 {
        debug_assert!(pow2 < 5);

        points[0] = self.points[0];
        subdivide_conic(self, &mut points[1..], pow2);

        let quad_count = 1usize << pow2;
        let pt_count = 2 * quad_count + 1;
        if points.iter().take(pt_count).any(|&n| !pt_is_finite(n)) {
            for p in points.iter_mut().take(pt_count - 1).skip(1) {
                *p = self.points[1];
            }
        }
        quad_count as u8
    }

    fn chop(&self) -> (Conic, Conic) {
        let scale = 1.0 / (1.0 + self.weight);
        let new_w = (0.5 + self.weight * 0.5).sqrt();

        let p0 = self.points[0];
        let p1 = self.points[1];
        let p2 = self.points[2];
        let wp1 = pt_scale(p1, self.weight);

        let mut m_pt = pt_scale(pt_scale(p0 + times_2(wp1) + p2, scale), 0.5);
        if !pt_is_finite(m_pt) {
            let w_d = f64::from(self.weight);
            let w_2 = w_d * 2.0;
            let scale_half = 1.0 / (1.0 + w_d) * 0.5;
            m_pt.x =
                ((f64::from(p0.x) + w_2 * f64::from(p1.x) + f64::from(p2.x)) * scale_half) as f32;
            m_pt.y =
                ((f64::from(p0.y) + w_2 * f64::from(p1.y) + f64::from(p2.y)) * scale_half) as f32;
        }

        (
            Conic {
                points: [p0, pt_scale(p0 + wp1, scale), m_pt],
                weight: new_w,
            },
            Conic {
                points: [m_pt, pt_scale(wp1 + p2, scale), p2],
                weight: new_w,
            },
        )
    }

    pub(crate) fn build_unit_arc(
        u_start: Point,
        u_stop: Point,
        dir: PathDirection,
        user_transform: Transform,
        dst: &mut [Conic; 5],
    ) -> Option<&[Conic]> {
        let x = u_start.dot(u_stop);
        let mut y = u_start.cross(u_stop);
        let abs_y = y.abs();

        if abs_y <= SCALAR_NEARLY_ZERO
            && x > 0.0
            && ((y >= 0.0 && dir == PathDirection::Cw) || (y <= 0.0 && dir == PathDirection::Ccw))
        {
            return None;
        }
        if dir == PathDirection::Ccw {
            y = -y;
        }

        let mut quadrant = 0usize;
        if y == 0.0 {
            quadrant = 2;
        } else if x == 0.0 {
            quadrant = if y > 0.0 { 1 } else { 3 };
        } else {
            if y < 0.0 {
                quadrant += 2;
            }
            if (x < 0.0) != (y < 0.0) {
                quadrant += 1;
            }
        }

        let quadrant_points = [
            Point::new(1.0, 0.0),
            Point::new(1.0, 1.0),
            Point::new(0.0, 1.0),
            Point::new(-1.0, 1.0),
            Point::new(-1.0, 0.0),
            Point::new(-1.0, -1.0),
            Point::new(0.0, -1.0),
            Point::new(1.0, -1.0),
        ];

        let mut conic_count = quadrant;
        for i in 0..conic_count {
            dst[i] = Conic::from_slice(&quadrant_points[i * 2..], SCALAR_ROOT_2_OVER_2);
        }

        let final_pt = Point::new(x, y);
        let last_q = quadrant_points[quadrant * 2];
        let dot = last_q.dot(final_pt);
        if dot < 1.0 {
            let mut off_curve = Point::new(last_q.x + x, last_q.y + y);
            let cos_theta_over_2 = ((1.0 + dot) / 2.0).sqrt();
            pt_set_length(&mut off_curve, 1.0 / cos_theta_over_2);
            if !pt_almost_equal(last_q, off_curve) {
                dst[conic_count] = Conic::new(last_q, off_curve, final_pt, cos_theta_over_2);
                conic_count += 1;
            }
        }

        let mut transform = Transform::new(u_start.x, u_start.y, -u_start.y, u_start.x, 0.0, 0.0);
        if dir == PathDirection::Ccw {
            transform = concat_transform(transform, Transform::scale(1.0, -1.0));
        }
        transform = concat_transform(user_transform, transform);

        for conic in dst.iter_mut().take(conic_count) {
            transform_map_points(transform, &mut conic.points);
        }

        (conic_count != 0).then_some(&dst[0..conic_count])
    }
}

fn subdivide_conic<'a>(src: &Conic, mut points: &'a mut [Point], mut level: u8) -> &'a mut [Point] {
    if level == 0 {
        points[0] = src.points[1];
        points[1] = src.points[2];
        &mut points[2..]
    } else {
        let mut dst = src.chop();
        let start_y = src.points[0].y;
        let end_y = src.points[2].y;
        if between(start_y, src.points[1].y, end_y) {
            let mid_y = dst.0.points[2].y;
            if !between(start_y, mid_y, end_y) {
                let closer_y = if (mid_y - start_y).abs() < (mid_y - end_y).abs() {
                    start_y
                } else {
                    end_y
                };
                dst.0.points[2].y = closer_y;
                dst.1.points[0].y = closer_y;
            }
            if !between(start_y, dst.0.points[1].y, dst.0.points[2].y) {
                dst.0.points[1].y = start_y;
            }
            if !between(dst.1.points[0].y, dst.1.points[1].y, end_y) {
                dst.1.points[1].y = end_y;
            }
        }
        level -= 1;
        points = subdivide_conic(&dst.0, points, level);
        subdivide_conic(&dst.1, points, level)
    }
}

#[inline]
fn between(a: f32, b: f32, c: f32) -> bool {
    (a - b) * (c - b) <= 0.0
}

/// Fixed-capacity quad approximation of a conic section (`1..=16` quads, `3..=33` points).
#[derive(Debug)]
pub(crate) struct AutoConicToQuads {
    pub(crate) points: [Point; 64],
    pub(crate) len: u8,
}

impl AutoConicToQuads {
    pub(crate) fn compute(
        pt0: Point,
        pt1: Point,
        pt2: Point,
        weight: f32,
        tolerance: f32,
    ) -> Option<Self> {
        let conic = Conic::new(pt0, pt1, pt2, weight);
        let pow2 = conic.compute_quad_pow2(tolerance)?;
        let mut points = [Point::ZERO; 64];
        let len = conic.chop_into_quads_pow2(pow2, &mut points);
        Some(Self { points, len })
    }
}
