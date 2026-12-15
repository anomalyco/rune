// Copyright 2006-2014 Google Inc. / The Android Open Source Project
// Copyright 2020 Yevhenii Reizner
//
// Derived from Skia and `tiny-skia-path` under the BSD-3-Clause license;
// see `crates/rune-text/LICENSE-BSD-3-CLAUSE`.

#![forbid(unsafe_code)]
//! Quadratic and cubic Bezier subdivision, root-finding, curvature, inflection, and cusp math
//! matching Skia's `SkGeometry.cpp`.

use zeno::Point;

use super::geom::{
    FLOAT_PI, NormalizedF32, NormalizedF32Exclusive, bound, interp_pt, is_nearly_zero,
    pt_distance_sqd, pt_length_sqd, pt_scale, times_2,
};

#[derive(Clone, Copy, Default, Debug)]
struct QuadCoeff {
    a: Point,
    b: Point,
    c: Point,
}

impl QuadCoeff {
    fn from_points(points: &[Point; 3]) -> Self {
        let c = points[0];
        let p1 = points[1];
        let p2 = points[2];
        Self {
            a: p2 - times_2(p1) + c,
            b: times_2(p1 - c),
            c,
        }
    }

    #[inline]
    fn eval(&self, t: f32) -> Point {
        Point::new(
            (self.a.x * t + self.b.x) * t + self.c.x,
            (self.a.y * t + self.b.y) * t + self.c.y,
        )
    }
}

#[derive(Clone, Copy, Default, Debug)]
struct CubicCoeff {
    a: Point,
    b: Point,
    c: Point,
    d: Point,
}

impl CubicCoeff {
    fn from_points(points: &[Point; 4]) -> Self {
        let (p0, p1, p2, p3) = (points[0], points[1], points[2], points[3]);
        Self {
            a: p3 + pt_scale(p1 - p2, 3.0) - p0,
            b: pt_scale(p2 - times_2(p1) + p0, 3.0),
            c: pt_scale(p1 - p0, 3.0),
            d: p0,
        }
    }

    #[inline]
    fn eval(&self, t: f32) -> Point {
        Point::new(
            ((self.a.x * t + self.b.x) * t + self.c.x) * t + self.d.x,
            ((self.a.y * t + self.b.y) * t + self.c.y) * t + self.d.y,
        )
    }
}

#[inline]
pub(crate) fn new_t_values() -> [NormalizedF32Exclusive; 3] {
    [NormalizedF32Exclusive::ANY; 3]
}

pub(crate) fn valid_unit_divide(mut numer: f32, mut denom: f32) -> Option<NormalizedF32Exclusive> {
    if numer < 0.0 {
        numer = -numer;
        denom = -denom;
    }
    if denom == 0.0 || numer == 0.0 || numer >= denom {
        return None;
    }
    NormalizedF32Exclusive::new(numer / denom)
}

pub(crate) fn chop_quad_at(src: &[Point], t: NormalizedF32Exclusive, dst: &mut [Point; 5]) {
    let (p0, p1, p2) = (src[0], src[1], src[2]);
    let tt = t.get();
    let p01 = interp_pt(p0, p1, tt);
    let p12 = interp_pt(p1, p2, tt);
    dst[0] = p0;
    dst[1] = p01;
    dst[2] = interp_pt(p01, p12, tt);
    dst[3] = p12;
    dst[4] = p2;
}

pub(crate) fn chop_cubic_at2(src: &[Point; 4], t: NormalizedF32Exclusive, dst: &mut [Point]) {
    let (p0, p1, p2, p3) = (src[0], src[1], src[2], src[3]);
    let tt = t.get();
    let ab = interp_pt(p0, p1, tt);
    let bc = interp_pt(p1, p2, tt);
    let cd = interp_pt(p2, p3, tt);
    let abc = interp_pt(ab, bc, tt);
    let bcd = interp_pt(bc, cd, tt);
    dst[0] = p0;
    dst[1] = ab;
    dst[2] = abc;
    dst[3] = interp_pt(abc, bcd, tt);
    dst[4] = bcd;
    dst[5] = cd;
    dst[6] = p3;
}

/// Solves `a*t^2 + b*t + c = 0` for roots strictly in `(0, 1)`, sorted ascending and deduplicated.
pub(crate) fn find_unit_quad_roots(
    a: f32,
    b: f32,
    c: f32,
    roots: &mut [NormalizedF32Exclusive; 3],
) -> usize {
    if a == 0.0 {
        return if let Some(r) = valid_unit_divide(-c, b) {
            roots[0] = r;
            1
        } else {
            0
        };
    }

    let mut dr = f64::from(b) * f64::from(b) - 4.0 * f64::from(a) * f64::from(c);
    if dr < 0.0 {
        return 0;
    }
    dr = dr.sqrt();
    let r = dr as f32;
    if !r.is_finite() {
        return 0;
    }

    let q = if b < 0.0 {
        -(b - r) / 2.0
    } else {
        -(b + r) / 2.0
    };
    let mut count = 0;
    if let Some(root) = valid_unit_divide(q, a) {
        roots[count] = root;
        count += 1;
    }
    if let Some(root) = valid_unit_divide(c, q) {
        roots[count] = root;
        count += 1;
    }

    if count == 2 {
        if roots[0].get() > roots[1].get() {
            roots.swap(0, 1);
        } else if roots[0] == roots[1] {
            count -= 1;
        }
    }
    count
}

pub(crate) fn find_quad_max_curvature(src: &[Point; 3]) -> NormalizedF32 {
    let ax = src[1].x - src[0].x;
    let ay = src[1].y - src[0].y;
    let bx = src[0].x - src[1].x - src[1].x + src[2].x;
    let by = src[0].y - src[1].y - src[1].y + src[2].y;

    let mut numer = -(ax * bx + ay * by);
    let mut denom = bx * bx + by * by;
    if denom < 0.0 {
        numer = -numer;
        denom = -denom;
    }
    if numer <= 0.0 {
        return NormalizedF32::ZERO;
    }
    if numer >= denom {
        return NormalizedF32::ONE;
    }
    NormalizedF32::new(numer / denom).unwrap_or(NormalizedF32::ZERO)
}

pub(crate) fn eval_quad_at(src: &[Point; 3], t: NormalizedF32) -> Point {
    QuadCoeff::from_points(src).eval(t.get())
}

pub(crate) fn eval_quad_tangent_at(src: &[Point; 3], tol: NormalizedF32) -> Point {
    if (tol == NormalizedF32::ZERO && src[0] == src[1])
        || (tol == NormalizedF32::ONE && src[1] == src[2])
    {
        return src[2] - src[0];
    }
    let b = src[1] - src[0];
    let a = src[2] - src[1] - b;
    times_2(pt_scale(a, tol.get()) + b)
}

pub(crate) fn find_cubic_max_curvature<'a>(
    src: &[Point; 4],
    t_values: &'a mut [NormalizedF32; 3],
) -> &'a [NormalizedF32] {
    let mut coeff_x = formulate_f1_dot_f2([src[0].x, src[1].x, src[2].x, src[3].x]);
    let coeff_y = formulate_f1_dot_f2([src[0].y, src[1].y, src[2].y, src[3].y]);
    for i in 0..4 {
        coeff_x[i] += coeff_y[i];
    }
    let len = solve_cubic_poly(&coeff_x, t_values);
    &t_values[0..len]
}

fn formulate_f1_dot_f2(src: [f32; 4]) -> [f32; 4] {
    let a = src[1] - src[0];
    let b = src[2] - 2.0 * src[1] + src[0];
    let c = src[3] + 3.0 * (src[1] - src[2]) - src[0];
    [c * c, 3.0 * b * c, 2.0 * b * b + c * a, a * b]
}

fn solve_cubic_poly(coeff: &[f32; 4], t_values: &mut [NormalizedF32; 3]) -> usize {
    if is_nearly_zero(coeff[0]) {
        let mut tmp_t = new_t_values();
        let count = find_unit_quad_roots(coeff[1], coeff[2], coeff[3], &mut tmp_t);
        for i in 0..count {
            t_values[i] = tmp_t[i].to_normalized();
        }
        return count;
    }

    let inva = 1.0 / coeff[0];
    let a = coeff[1] * inva;
    let b = coeff[2] * inva;
    let c = coeff[3] * inva;

    let q = (a * a - b * 3.0) / 9.0;
    let r = (2.0 * a * a * a - 9.0 * a * b + 27.0 * c) / 54.0;
    let q3 = q * q * q;
    let r2_minus_q3 = r * r - q3;
    let adiv3 = a / 3.0;

    if r2_minus_q3 < 0.0 {
        let theta = bound(r / q3.sqrt(), -1.0, 1.0).acos();
        let neg2_root_q = -2.0 * q.sqrt();
        t_values[0] = NormalizedF32::new_clamped(neg2_root_q * (theta / 3.0).cos() - adiv3);
        t_values[1] = NormalizedF32::new_clamped(
            neg2_root_q * ((theta + 2.0 * FLOAT_PI) / 3.0).cos() - adiv3,
        );
        t_values[2] = NormalizedF32::new_clamped(
            neg2_root_q * ((theta - 2.0 * FLOAT_PI) / 3.0).cos() - adiv3,
        );
        sort_array3(t_values);
        collapse_duplicates3(t_values)
    } else {
        let mut root = (r.abs() + r2_minus_q3.sqrt()).powf(0.333_333_3);
        if r > 0.0 {
            root = -root;
        }
        if root != 0.0 {
            root += q / root;
        }
        t_values[0] = NormalizedF32::new_clamped(root - adiv3);
        1
    }
}

fn sort_array3(array: &mut [NormalizedF32; 3]) {
    if array[0] > array[1] {
        array.swap(0, 1);
    }
    if array[1] > array[2] {
        array.swap(1, 2);
    }
    if array[0] > array[1] {
        array.swap(0, 1);
    }
}

fn collapse_duplicates3(array: &[NormalizedF32; 3]) -> usize {
    let mut len = 3;
    if array[1] == array[2] {
        len = 2;
    }
    if array[0] == array[1] {
        len = 1;
    }
    len
}

pub(crate) fn eval_cubic_pos_at(src: &[Point; 4], t: NormalizedF32) -> Point {
    CubicCoeff::from_points(src).eval(t.get())
}

pub(crate) fn eval_cubic_tangent_at(src: &[Point; 4], t: NormalizedF32) -> Point {
    if (t.get() == 0.0 && src[0] == src[1]) || (t.get() == 1.0 && src[2] == src[3]) {
        let mut tangent = if t.get() == 0.0 {
            src[2] - src[0]
        } else {
            src[3] - src[1]
        };
        if tangent.x == 0.0 && tangent.y == 0.0 {
            tangent = src[3] - src[0];
        }
        tangent
    } else {
        eval_cubic_derivative(src, t)
    }
}

fn eval_cubic_derivative(src: &[Point; 4], t: NormalizedF32) -> Point {
    let coeff = QuadCoeff {
        a: src[3] + pt_scale(src[1] - src[2], 3.0) - src[0],
        b: times_2(src[2] - times_2(src[1]) + src[0]),
        c: src[1] - src[0],
    };
    coeff.eval(t.get())
}

pub(crate) fn find_cubic_inflections<'a>(
    src: &[Point; 4],
    t_values: &'a mut [NormalizedF32Exclusive; 3],
) -> &'a [NormalizedF32Exclusive] {
    let ax = src[1].x - src[0].x;
    let ay = src[1].y - src[0].y;
    let bx = src[2].x - 2.0 * src[1].x + src[0].x;
    let by = src[2].y - 2.0 * src[1].y + src[0].y;
    let cx = src[3].x + 3.0 * (src[1].x - src[2].x) - src[0].x;
    let cy = src[3].y + 3.0 * (src[1].y - src[2].y) - src[0].y;
    let len = find_unit_quad_roots(
        bx * cy - by * cx,
        ax * cy - ay * cx,
        ax * by - ay * bx,
        t_values,
    );
    &t_values[0..len]
}

pub(crate) fn find_cubic_cusp(src: &[Point; 4]) -> Option<NormalizedF32Exclusive> {
    if src[0] == src[1] || src[2] == src[3] {
        return None;
    }
    if on_same_side(src, 0, 2) || on_same_side(src, 2, 0) {
        return None;
    }
    let mut t_values = [NormalizedF32::ZERO; 3];
    let max_curvature = find_cubic_max_curvature(src, &mut t_values);
    for &test_t in max_curvature {
        if 0.0 >= test_t.get() || test_t.get() >= 1.0 {
            continue;
        }
        let d_pt = eval_cubic_derivative(src, test_t);
        if pt_length_sqd(d_pt) < calc_cubic_precision(src) {
            return Some(NormalizedF32Exclusive::new_bounded(test_t.get()));
        }
    }
    None
}

fn on_same_side(src: &[Point; 4], test_index: usize, line_index: usize) -> bool {
    let origin = src[line_index];
    let line = src[line_index + 1] - origin;
    let c0 = line.cross(src[test_index] - origin);
    let c1 = line.cross(src[test_index + 1] - origin);
    c0 * c1 >= 0.0
}

fn calc_cubic_precision(src: &[Point; 4]) -> f32 {
    (pt_distance_sqd(src[1], src[0])
        + pt_distance_sqd(src[2], src[1])
        + pt_distance_sqd(src[3], src[2]))
        * 1e-8
}
