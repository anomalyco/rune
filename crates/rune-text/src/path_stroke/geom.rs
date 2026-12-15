// Copyright 2006-2014 Google Inc. / The Android Open Source Project
// Copyright 2020 Yevhenii Reizner
//
// Derived from Skia and `tiny-skia-path` under the BSD-3-Clause license;
// see `crates/rune-text/LICENSE-BSD-3-CLAUSE`.

#![forbid(unsafe_code)]
//! Scalar helpers, safe normalized float wrappers, and `zeno::{Point, Transform}` math matching
//! Skia's conventions.

use std::cmp::Ordering;

use zeno::{Point, Transform};

pub(crate) use super::bezier::{
    chop_cubic_at2, chop_quad_at, eval_cubic_pos_at, eval_cubic_tangent_at, eval_quad_at,
    eval_quad_tangent_at, find_cubic_cusp, find_cubic_inflections, find_cubic_max_curvature,
    find_quad_max_curvature, find_unit_quad_roots, new_t_values, valid_unit_divide,
};
pub(crate) use super::conic::AutoConicToQuads;

pub(crate) const SCALAR_NEARLY_ZERO: f32 = 1.0 / (1 << 12) as f32;
pub(crate) const SCALAR_ROOT_2_OVER_2: f32 = std::f32::consts::FRAC_1_SQRT_2;
pub(crate) const FLOAT_PI: f32 = std::f32::consts::PI;

/// Closed-contour winding direction for unit arc construction.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum PathDirection {
    Cw,
    Ccw,
}

/// An immutable, finite `f32` in `0.0..=1.0`.
#[derive(Copy, Clone, Default, Debug)]
#[repr(transparent)]
pub(crate) struct NormalizedF32(f32);

impl NormalizedF32 {
    pub(crate) const ZERO: Self = Self(0.0);
    pub(crate) const HALF: Self = Self(0.5);
    pub(crate) const ONE: Self = Self(1.0);

    #[inline]
    pub(crate) fn new(n: f32) -> Option<Self> {
        if n.is_finite() && (0.0..=1.0).contains(&n) {
            Some(Self(n))
        } else {
            None
        }
    }

    #[inline]
    pub(crate) fn new_clamped(n: f32) -> Self {
        if n.is_finite() {
            Self(n.clamp(0.0, 1.0))
        } else {
            Self::ZERO
        }
    }

    #[inline]
    pub(crate) const fn get(self) -> f32 {
        self.0
    }
}

impl PartialEq for NormalizedF32 {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for NormalizedF32 {}

impl Ord for NormalizedF32 {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        if self.0 < other.0 {
            Ordering::Less
        } else if self.0 > other.0 {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    }
}

impl PartialOrd for NormalizedF32 {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// An immutable, finite `f32` strictly in `(0.0, 1.0)`.
#[derive(Copy, Clone, Debug)]
#[repr(transparent)]
pub(crate) struct NormalizedF32Exclusive(f32);

impl NormalizedF32Exclusive {
    pub(crate) const HALF: Self = Self(0.5);
    pub(crate) const ANY: Self = Self::HALF;

    #[inline]
    pub(crate) fn new(n: f32) -> Option<Self> {
        if n > 0.0 && n < 1.0 && n.is_finite() {
            Some(Self(n))
        } else {
            None
        }
    }

    #[inline]
    pub(crate) fn new_bounded(n: f32) -> Self {
        let n = bound(n, f32::EPSILON, 1.0 - f32::EPSILON);
        debug_assert!(n.is_finite());
        Self(n)
    }

    #[inline]
    pub(crate) const fn get(self) -> f32 {
        self.0
    }

    #[inline]
    pub(crate) const fn to_normalized(self) -> NormalizedF32 {
        NormalizedF32(self.0)
    }
}

impl Default for NormalizedF32Exclusive {
    #[inline]
    fn default() -> Self {
        Self::HALF
    }
}

impl PartialEq for NormalizedF32Exclusive {
    #[inline]
    fn eq(&self, other: &Self) -> bool {
        self.0 == other.0
    }
}

impl Eq for NormalizedF32Exclusive {}

impl Ord for NormalizedF32Exclusive {
    #[inline]
    fn cmp(&self, other: &Self) -> Ordering {
        if self.0 < other.0 {
            Ordering::Less
        } else if self.0 > other.0 {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    }
}

impl PartialOrd for NormalizedF32Exclusive {
    #[inline]
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

/// Non-panicking clamp matching `SkTPin` (returns `max` for NaN/inf).
#[inline]
pub(crate) fn bound(v: f32, min: f32, max: f32) -> f32 {
    if v < min {
        min
    } else if v < max {
        v
    } else {
        max
    }
}

#[inline]
pub(crate) fn is_nearly_zero(v: f32) -> bool {
    v.abs() <= SCALAR_NEARLY_ZERO
}

#[inline]
pub(crate) fn is_nearly_zero_within(v: f32, tolerance: f32) -> bool {
    debug_assert!(tolerance >= 0.0);
    v.abs() <= tolerance
}

#[inline]
pub(crate) fn pt_is_zero(p: Point) -> bool {
    p.x == 0.0 && p.y == 0.0
}

#[inline]
pub(crate) fn pt_is_finite(p: Point) -> bool {
    p.x.is_finite() && p.y.is_finite()
}

#[inline]
pub(crate) fn pt_can_normalize(p: Point) -> bool {
    p.x.is_finite() && p.y.is_finite() && (p.x != 0.0 || p.y != 0.0)
}

#[inline]
pub(crate) fn pt_almost_equal(a: Point, b: Point) -> bool {
    !pt_can_normalize(a - b)
}

#[inline]
pub(crate) fn pt_equals_within_tolerance(a: Point, b: Point, tolerance: f32) -> bool {
    is_nearly_zero_within(a.x - b.x, tolerance) && is_nearly_zero_within(a.y - b.y, tolerance)
}

#[inline]
pub(crate) fn pt_neg(p: Point) -> Point {
    Point::new(-p.x, -p.y)
}

#[inline]
pub(crate) fn pt_scale(p: Point, s: f32) -> Point {
    Point::new(p.x * s, p.y * s)
}

#[inline]
pub(crate) fn pt_rotate_cw(p: Point) -> Point {
    Point::new(-p.y, p.x)
}

#[inline]
pub(crate) fn pt_rotate_ccw(p: Point) -> Point {
    Point::new(p.y, -p.x)
}

#[inline]
pub(crate) fn pt_distance_sqd(a: Point, b: Point) -> f32 {
    let dx = a.x - b.x;
    let dy = a.y - b.y;
    dx * dx + dy * dy
}

#[inline]
pub(crate) fn pt_length_sqd(p: Point) -> f32 {
    p.x * p.x + p.y * p.y
}

/// Euclidean length with `f64` overflow fallback matching Skia's `SkPoint::Length`.
#[inline]
pub(crate) fn pt_length(p: Point) -> f32 {
    let mag2 = p.x * p.x + p.y * p.y;
    if mag2.is_finite() {
        mag2.sqrt()
    } else {
        let xx = f64::from(p.x);
        let yy = f64::from(p.y);
        (xx * xx + yy * yy).sqrt() as f32
    }
}

#[inline]
pub(crate) fn pt_distance(a: Point, b: Point) -> f32 {
    pt_length(a - b)
}

/// Scales `(x, y)` to `length` in double precision with a single round to `f32`, matching
/// Skia's `set_point_length`. Sets `*pt = Point::ZERO` and returns `false` on zero or non-finite.
pub(crate) fn set_point_length(pt: &mut Point, x: f32, y: f32, length: f32) -> bool {
    let xx = f64::from(x);
    let yy = f64::from(y);
    let dmag = (xx * xx + yy * yy).sqrt();
    let dscale = f64::from(length) / dmag;
    // As Skia's `set_point_length`: the float times the double, rounded once.
    let nx = (xx * dscale) as f32;
    let ny = (yy * dscale) as f32;
    if !nx.is_finite() || !ny.is_finite() || (nx == 0.0 && ny == 0.0) {
        *pt = Point::ZERO;
        return false;
    }
    *pt = Point::new(nx, ny);
    true
}

#[inline]
pub(crate) fn pt_set_length(pt: &mut Point, length: f32) -> bool {
    set_point_length(pt, pt.x, pt.y, length)
}

#[inline]
pub(crate) fn pt_set_normalize(pt: &mut Point, x: f32, y: f32) -> bool {
    set_point_length(pt, x, y, 1.0)
}

#[inline]
pub(crate) fn times_2(p: Point) -> Point {
    Point::new(p.x + p.x, p.y + p.y)
}

#[inline]
pub(crate) fn interp_pt(p0: Point, p1: Point, t: f32) -> Point {
    Point::new(p0.x + (p1.x - p0.x) * t, p0.y + (p1.y - p0.y) * t)
}

#[inline]
pub(crate) fn transform_is_identity(ts: &Transform) -> bool {
    ts.xx == 1.0 && ts.xy == 0.0 && ts.yx == 0.0 && ts.yy == 1.0 && ts.x == 0.0 && ts.y == 0.0
}

/// Transforms `points` in place using the same fast paths as Skia.
pub(crate) fn transform_map_points(ts: Transform, points: &mut [Point]) {
    if points.is_empty() || transform_is_identity(&ts) {
        return;
    }
    if ts.xy == 0.0 && ts.yx == 0.0 {
        if ts.xx == 1.0 && ts.yy == 1.0 {
            for p in points {
                p.x += ts.x;
                p.y += ts.y;
            }
        } else {
            for p in points {
                p.x = p.x * ts.xx + ts.x;
                p.y = p.y * ts.yy + ts.y;
            }
        }
    } else {
        for p in points {
            let x = p.x * ts.xx + p.y * ts.yx + ts.x;
            let y = p.x * ts.xy + p.y * ts.yy + ts.y;
            p.x = x;
            p.y = y;
        }
    }
}

/// Computes the stroke resolution scale for `ts`, matching `SkStroke::computeResolutionScale`.
pub(crate) fn compute_resolution_scale(ts: &Transform) -> f32 {
    let sx = pt_length(Point::new(ts.xx, ts.yx));
    let sy = pt_length(Point::new(ts.xy, ts.yy));
    if sx.is_finite() && sy.is_finite() {
        let scale = sx.max(sy);
        if scale > 0.0 {
            return scale;
        }
    }
    1.0
}

#[inline]
fn mul_add_mul(a: f32, b: f32, c: f32, d: f32) -> f32 {
    (f64::from(a) * f64::from(b) + f64::from(c) * f64::from(d)) as f32
}

pub(super) fn concat_transform(a: Transform, b: Transform) -> Transform {
    if transform_is_identity(&a) {
        b
    } else if transform_is_identity(&b) {
        a
    } else if a.xy == 0.0 && a.yx == 0.0 && b.xy == 0.0 && b.yx == 0.0 {
        Transform::new(
            a.xx * b.xx,
            0.0,
            0.0,
            a.yy * b.yy,
            a.xx * b.x + a.x,
            a.yy * b.y + a.y,
        )
    } else {
        Transform::new(
            mul_add_mul(a.xx, b.xx, a.yx, b.xy),
            mul_add_mul(a.xy, b.xx, a.yy, b.xy),
            mul_add_mul(a.xx, b.yx, a.yx, b.yy),
            mul_add_mul(a.xy, b.yx, a.yy, b.yy),
            mul_add_mul(a.xx, b.x, a.yx, b.y) + a.x,
            mul_add_mul(a.xy, b.x, a.yy, b.y) + a.y,
        )
    }
}
