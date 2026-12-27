//! Flattened 2D [`Path`] builder and arc-length sampler for [`Shape`](super::Shape) and
//! curved text.

use super::{dist, gradient, segments, svg_path};

/// Maximum angular step (radians) when flattening circular arcs in [`Path::arc`].
const MAX_ARC_STEP: f64 = std::f64::consts::PI / 36.0;
/// Maximum flattened segments produced by one [`Path::arc`] call.
const MAX_ARC_SEGMENTS: usize = 4096;
/// Chord-error tolerance (in path units) when flattening circular arcs in [`Path::arc`].
const ARC_CHORD_TOLERANCE: f64 = 0.25;
/// Maximum recursive midpoint-chop depth for [`Path::conic_to`] (at most 1,024 segments).
const MAX_CONIC_DEPTH: u32 = 10;
/// Minimum chord-error tolerance accepted by [`Path::conic_to_with_tolerance`].
const MIN_CONIC_TOLERANCE: f64 = 1e-4;

#[inline]
fn point_to_segment_dist_sq(p: [f64; 2], a: [f64; 2], b: [f64; 2]) -> f64 {
    let abx = b[0] - a[0];
    let aby = b[1] - a[1];
    let apx = p[0] - a[0];
    let apy = p[1] - a[1];
    let ab_len_sq = abx * abx + aby * aby;
    let t = if ab_len_sq > 0.0 {
        ((apx * abx + apy * aby) / ab_len_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let dx = apx - abx * t;
    let dy = apy - aby * t;
    dx * dx + dy * dy
}

fn flatten_conic(
    a: [f64; 2],
    c: [f64; 2],
    p: [f64; 2],
    w: f64,
    tol_sq: f64,
    depth: u32,
    out: &mut Vec<[f32; 2]>,
) {
    // By AM-GM, the rational quadratic's control-point weight `2*w*u*t / (u^2 + 2*w*u*t + t^2)`
    // is bounded above by `w / (1 + w)` for all `t` in `[0, 1]` and `w >= 0`, bounding the curve's
    // maximum deviation from the chord segment `a..p`.
    let k = w / (1.0 + w);
    if depth == 0 || k * k * point_to_segment_dist_sq(c, a, p) <= tol_sq {
        out.push([p[0] as f32, p[1] as f32]);
        return;
    }
    let inv = 1.0 / (1.0 + w);
    let c0 = [(a[0] + w * c[0]) * inv, (a[1] + w * c[1]) * inv];
    let c1 = [(w * c[0] + p[0]) * inv, (w * c[1] + p[1]) * inv];
    let mid = [
        (a[0] + 2.0 * w * c[0] + p[0]) * (0.5 * inv),
        (a[1] + 2.0 * w * c[1] + p[1]) * (0.5 * inv),
    ];
    let w_new = ((1.0 + w) * 0.5).sqrt();
    if !c0[0].is_finite()
        || !c0[1].is_finite()
        || !c1[0].is_finite()
        || !c1[1].is_finite()
        || !mid[0].is_finite()
        || !mid[1].is_finite()
        || !w_new.is_finite()
    {
        out.push([p[0] as f32, p[1] as f32]);
        return;
    }
    flatten_conic(a, c0, mid, w_new, tol_sq, depth - 1, out);
    flatten_conic(mid, c1, p, w_new, tol_sq, depth - 1, out);
}

#[doc(hidden)]
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Subpath {
    pub points: Vec<[f32; 2]>,
    pub closed: bool,
}

/// A point and unit forward tangent sampled along a [`Path`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PathSample {
    /// Position on the path in path coordinates.
    pub point: [f32; 2],
    /// Unit forward tangent vector along the path (`[dx, dy]`).
    pub tangent: [f32; 2],
    /// Clockwise angle of [`Self::tangent`] in radians (`+x = 0`, `+y = π/2`).
    pub angle: f32,
}

#[derive(Clone, Copy, Debug)]
struct SampledSegment {
    a: [f32; 2],
    b: [f32; 2],
    tangent: [f32; 2],
    angle: f32,
    start_len: f64,
    end_len: f64,
    len: f64,
}

/// Precomputed cumulative-length segment table for O(log N) arc-length sampling along a
/// transformed [`Path`].
#[doc(hidden)]
#[derive(Clone, Debug, Default)]
pub struct PathSampler {
    segments: Vec<SampledSegment>,
    total_len: f64,
}

impl PathSampler {
    /// Total arc length across all finite positive-length segments.
    #[inline]
    pub fn length(&self) -> f32 {
        let len = self.total_len as f32;
        if len.is_finite() && len > 0.0 { len } else { 0.0 }
    }

    /// Samples the point, unit tangent, and clockwise tangent angle at arc-length `distance`.
    /// Returns `None` when `distance` is non-finite, outside `0.0..=self.length()`, or the path
    /// has zero length.
    pub fn sample_at(&self, distance: f32) -> Option<PathSample> {
        let total = self.length();
        if !distance.is_finite()
            || distance < 0.0
            || self.segments.is_empty()
            || total <= 0.0
            || distance > total
        {
            return None;
        }
        let d = f64::from(distance);
        let idx = self
            .segments
            .partition_point(|s| s.end_len < d)
            .min(self.segments.len() - 1);
        let seg = &self.segments[idx];
        let t = ((d - seg.start_len) / seg.len).clamp(0.0, 1.0) as f32;
        Some(PathSample {
            point: [
                seg.a[0] + (seg.b[0] - seg.a[0]) * t,
                seg.a[1] + (seg.b[1] - seg.a[1]) * t,
            ],
            tangent: seg.tangent,
            angle: seg.angle,
        })
    }
}

/// A path built from lines, arcs, and Bézier curves, flattened to polylines for
/// [`Shape`](super::Shape) and text-on-a-path layout.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Path {
    #[doc(hidden)]
    pub subpaths: Vec<Subpath>,
}

impl Path {
    pub fn new() -> Path { Path::default() }

    /// Builds a circular arc around `center` with `radius`, sweeping from `start_angle` to
    /// `end_angle` in radians (`+x = 0`, increasing clockwise toward `+y`).
    ///
    /// Sweeps clockwise when `end_angle > start_angle` and counter-clockwise when
    /// `end_angle < start_angle`. Returns an empty `Path` when any input is non-finite,
    /// `radius <= 0.0`, or `start_angle == end_angle`.
    ///
    /// ```
    /// use std::f32::consts::FRAC_PI_2;
    /// use rune_shape::Path;
    ///
    /// let arc = Path::arc([100.0, 100.0], 50.0, -FRAC_PI_2, 0.0);
    /// assert!((arc.length() - 50.0 * FRAC_PI_2).abs() < 0.25);
    /// ```
    pub fn arc(center: [f32; 2], radius: f32, start_angle: f32, end_angle: f32) -> Path {
        if !center[0].is_finite()
            || !center[1].is_finite()
            || !radius.is_finite()
            || radius <= 0.0
            || !start_angle.is_finite()
            || !end_angle.is_finite()
        {
            return Path::new();
        }
        let sweep = f64::from(end_angle) - f64::from(start_angle);
        if !sweep.is_finite() || sweep == 0.0 {
            return Path::new();
        }
        let r = f64::from(radius);
        let chord_step = if r > ARC_CHORD_TOLERANCE {
            2.0 * (1.0 - (ARC_CHORD_TOLERANCE / r).min(1.0)).acos()
        } else {
            MAX_ARC_STEP
        };
        let max_step = chord_step.clamp(1e-3, MAX_ARC_STEP);
        let n = ((sweep.abs() / max_step).ceil() as usize).clamp(1, MAX_ARC_SEGMENTS);
        let cx = f64::from(center[0]);
        let cy = f64::from(center[1]);
        let a0 = f64::from(start_angle);
        let a1 = f64::from(end_angle);
        let mut points = Vec::with_capacity(n + 1);
        for i in 0..=n {
            let theta = if i == n {
                a1
            } else {
                a0 + sweep * (i as f64 / n as f64)
            };
            let (sin, cos) = theta.sin_cos();
            let x = (cx + r * cos) as f32;
            let y = (cy + r * sin) as f32;
            if !x.is_finite() || !y.is_finite() {
                return Path::new();
            }
            points.push([x, y]);
        }
        Path {
            subpaths: vec![Subpath { points, closed: false }],
        }
    }

    /// Parses an SVG 2 path data (`d`) string into a flattened `Path`.
    ///
    /// Supports all SVG 2 path commands in absolute and relative forms (`M/m`, `L/l`, `H/h`,
    /// `V/v`, `C/c`, `S/s`, `Q/q`, `T/t`, `A/a`, `Z/z`), implicit repeated commands,
    /// scientific-notation numbers, compact flag packing, and elliptical arcs (converted to cubic
    /// Bézier segments). Follows W3C SVG 2 and Blink/Chromium error handling: parsing stops at the
    /// first syntax error or non-finite value while preserving every valid segment parsed before it.
    ///
    /// ```
    /// use rune_core::Color;
    /// use rune_shape::{LineCap, Path, Shape};
    ///
    /// let path = Path::from_svg("M0 10 C10 0 20 0 30 10 S50 20 60 10");
    /// let shape = Shape::new().stroke_path(&path, 2.0, LineCap::Round, Color::WHITE);
    /// assert!(!shape.is_empty());
    /// ```
    pub fn from_svg(d: &str) -> Path { svg_path::parse_into_path(d) }

    /// Whether this path contains no subpaths.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.subpaths.is_empty()
    }

    fn last(&self) -> [f32; 2] {
        self.subpaths.last().and_then(|s| s.points.last().copied()).unwrap_or([0.0, 0.0])
    }

    fn current(&mut self) -> &mut Subpath {
        if self.subpaths.last().is_none_or(|s| s.closed) {
            let start = self.last();
            self.subpaths.push(Subpath { points: vec![start], closed: false });
        }
        let idx = self.subpaths.len() - 1;
        &mut self.subpaths[idx]
    }

    pub(super) fn push_move_to(&mut self, p: [f32; 2]) {
        match self.subpaths.last_mut() {
            Some(s) if s.points.len() == 1 && !s.closed => s.points[0] = p,
            _ => self.subpaths.push(Subpath { points: vec![p], closed: false }),
        }
    }

    pub(super) fn push_line_to(&mut self, p: [f32; 2]) {
        self.current().points.push(p);
    }

    pub(super) fn push_quad_to(&mut self, c: [f32; 2], p: [f32; 2]) {
        let a = self.last();
        let n = segments(dist(a, c) + dist(c, p));
        let points = &mut self.current().points;
        points.reserve(n);
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            points.push([
                u * u * a[0] + 2.0 * u * t * c[0] + t * t * p[0],
                u * u * a[1] + 2.0 * u * t * c[1] + t * t * p[1],
            ]);
        }
    }

    pub(super) fn push_cubic_to(&mut self, c1: [f32; 2], c2: [f32; 2], p: [f32; 2]) {
        let a = self.last();
        let n = segments(dist(a, c1) + dist(c1, c2) + dist(c2, p));
        let points = &mut self.current().points;
        points.reserve(n);
        for i in 1..=n {
            let t = i as f32 / n as f32;
            let u = 1.0 - t;
            let (b0, b1, b2, b3) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            points.push([
                b0 * a[0] + b1 * c1[0] + b2 * c2[0] + b3 * p[0],
                b0 * a[1] + b1 * c1[1] + b2 * c2[1] + b3 * p[1],
            ]);
        }
    }

    pub(super) fn push_close(&mut self) {
        if let Some(s) = self.subpaths.last_mut() {
            s.closed = true;
        }
    }

    pub fn move_to(mut self, p: [f32; 2]) -> Path {
        self.push_move_to(p);
        self
    }

    pub fn line_to(mut self, p: [f32; 2]) -> Path {
        self.push_line_to(p);
        self
    }

    pub(super) fn push_conic_to(&mut self, c: [f32; 2], p: [f32; 2], weight: f32, tolerance: f32) {
        let a = self.last();
        if !a[0].is_finite()
            || !a[1].is_finite()
            || !c[0].is_finite()
            || !c[1].is_finite()
            || !p[0].is_finite()
            || !p[1].is_finite()
        {
            return;
        }
        if weight.is_infinite() && weight.is_sign_positive() {
            self.push_line_to(c);
            self.push_line_to(p);
            return;
        }
        if !weight.is_finite() || weight <= 0.0 {
            self.push_line_to(p);
            return;
        }
        let tol = if tolerance.is_finite() && tolerance > 0.0 {
            f64::from(tolerance).max(MIN_CONIC_TOLERANCE)
        } else {
            ARC_CHORD_TOLERANCE
        };
        let points = &mut self.current().points;
        flatten_conic(
            [f64::from(a[0]), f64::from(a[1])],
            [f64::from(c[0]), f64::from(c[1])],
            [f64::from(p[0]), f64::from(p[1])],
            f64::from(weight),
            tol * tol,
            MAX_CONIC_DEPTH,
            points,
        );
    }

    pub fn quad_to(mut self, c: [f32; 2], p: [f32; 2]) -> Path {
        self.push_quad_to(c, p);
        self
    }

    /// Appends a weighted rational quadratic Bézier (conic) curve from the current point through
    /// control point `c` to `p` with `weight`, flattened to the default `0.25` chord-error
    /// tolerance.
    ///
    /// `weight < 1` traces an elliptical arc (for example `FRAC_1_SQRT_2` for a quarter circle),
    /// `weight == 1` traces a parabola, and `weight > 1` traces a hyperbola. Following Skia's
    /// `conicTo`, non-positive or `NaN` weights collapse to a straight line to `p`, and
    /// `f32::INFINITY` emits lines through `c` to `p`. Non-finite coordinates are ignored.
    pub fn conic_to(mut self, c: [f32; 2], p: [f32; 2], weight: f32) -> Path {
        self.push_conic_to(c, p, weight, ARC_CHORD_TOLERANCE as f32);
        self
    }

    /// Like [`Self::conic_to`], flattening to a caller-supplied chord-error `tolerance` (in path
    /// units). Non-finite or non-positive tolerances fall back to the default `0.25`.
    pub fn conic_to_with_tolerance(
        mut self,
        c: [f32; 2],
        p: [f32; 2],
        weight: f32,
        tolerance: f32,
    ) -> Path {
        self.push_conic_to(c, p, weight, tolerance);
        self
    }

    pub fn cubic_to(mut self, c1: [f32; 2], c2: [f32; 2], p: [f32; 2]) -> Path {
        self.push_cubic_to(c1, c2, p);
        self
    }

    /// Adds the closed polygon through `points` as its own subpath, after any before it: an
    /// outline, then the holes or islands that go with it. Fewer than two points add nothing.
    ///
    /// ```
    /// use rune_shape::Path;
    ///
    /// let triangle = Path::new().polygon([[0.0, 0.0], [10.0, 0.0], [5.0, 8.0]]);
    /// assert_eq!(triangle, Path::new().move_to([0.0, 0.0]).line_to([10.0, 0.0]).line_to([5.0, 8.0]).close());
    /// ```
    pub fn polygon(mut self, points: impl Into<Vec<[f32; 2]>>) -> Path {
        let points = points.into();
        if points.len() < 2 {
            return self;
        }
        // A trailing `move_to` with nothing after it is replaced, as another `move_to` would.
        if self.subpaths.last().is_some_and(|s| s.points.len() == 1 && !s.closed) {
            self.subpaths.pop();
        }
        self.subpaths.push(Subpath { points, closed: true });
        self
    }

    pub fn close(mut self) -> Path {
        self.push_close();
        self
    }

    /// Returns a copy of this path rotated clockwise by `radians` about `pivot`.
    pub fn rotated(&self, radians: f32, pivot: [f32; 2]) -> Path {
        if !radians.is_finite() || radians.abs() <= 1e-6 || !pivot[0].is_finite() || !pivot[1].is_finite() {
            return self.clone();
        }
        let (sin, cos) = radians.sin_cos();
        let subpaths = self
            .subpaths
            .iter()
            .map(|s| Subpath {
                points: s.points.iter().map(|&p| gradient::rotate_point(p, pivot, sin, cos)).collect(),
                closed: s.closed,
            })
            .collect();
        Path { subpaths }
    }

    /// Axis-aligned bounding box `[min_x, min_y, width, height]` of all finite vertices in this
    /// path, or `None` when the path has no finite vertices.
    pub fn bounds(&self) -> Option<[f32; 4]> {
        let (mut min_x, mut min_y, mut max_x, mut max_y) =
            (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
        for sub in &self.subpaths {
            for &p in &sub.points {
                if p[0].is_finite() && p[1].is_finite() {
                    min_x = min_x.min(p[0]);
                    min_y = min_y.min(p[1]);
                    max_x = max_x.max(p[0]);
                    max_y = max_y.max(p[1]);
                }
            }
        }
        (min_x <= max_x && min_y <= max_y).then_some([min_x, min_y, max_x - min_x, max_y - min_y])
    }

    /// Total arc length across all finite segments of every subpath (including closing edges of
    /// closed subpaths). Returns `0.0` for empty or degenerate paths.
    pub fn length(&self) -> f32 {
        let mut total = 0.0f64;
        self.for_each_segment([0.0, 0.0], [1.0, 1.0], |_, _, len| {
            total += len;
        });
        let len = total as f32;
        if len.is_finite() && len > 0.0 { len } else { 0.0 }
    }

    /// Samples the position, unit forward tangent, and clockwise tangent angle at arc-length
    /// `distance` along this path.
    ///
    /// Returns `None` when `distance` is non-finite, outside `0.0..=self.length()`, or the path
    /// has zero length.
    pub fn sample_at(&self, distance: f32) -> Option<PathSample> {
        if !distance.is_finite() || distance < 0.0 {
            return None;
        }
        let d = f64::from(distance);
        let mut acc = 0.0f64;
        let mut hit = None;
        let mut last: Option<([f32; 2], [f32; 2], f64)> = None;
        self.for_each_segment([0.0, 0.0], [1.0, 1.0], |a, b, len| {
            let end = acc + len;
            if hit.is_none() && d <= end {
                let t = ((d - acc) / len).clamp(0.0, 1.0) as f32;
                hit = Some(sample_segment(a, b, len, t));
            }
            last = Some((a, b, len));
            acc = end;
        });
        if hit.is_some() {
            return hit;
        }
        let (a, b, len) = last?;
        let total = acc as f32;
        (total.is_finite() && total > 0.0 && distance <= total)
            .then(|| sample_segment(a, b, len, 1.0))
    }

    /// Builds a [`PathSampler`] over this path mapped by `p -> origin + p * scale`.
    #[doc(hidden)]
    pub fn transformed_sampler(&self, origin: [f32; 2], scale: [f32; 2]) -> PathSampler {
        if !origin[0].is_finite()
            || !origin[1].is_finite()
            || !scale[0].is_finite()
            || !scale[1].is_finite()
            || (scale[0] == 0.0 && scale[1] == 0.0)
        {
            return PathSampler::default();
        }
        let cap: usize = self
            .subpaths
            .iter()
            .map(|s| s.points.len().saturating_sub(1) + usize::from(s.closed && s.points.len() >= 2))
            .sum();
        let mut segments = Vec::with_capacity(cap);
        let mut total_len = 0.0f64;
        self.for_each_segment(origin, scale, |a, b, len| {
            let start_len = total_len;
            total_len += len;
            let dx = f64::from(b[0]) - f64::from(a[0]);
            let dy = f64::from(b[1]) - f64::from(a[1]);
            segments.push(SampledSegment {
                a,
                b,
                tangent: [(dx / len) as f32, (dy / len) as f32],
                angle: dy.atan2(dx) as f32,
                start_len,
                end_len: total_len,
                len,
            });
        });
        PathSampler { segments, total_len }
    }

    /// Stable 64-bit hash of every subpath's closed flag and vertex bits.
    #[doc(hidden)]
    pub fn hash_bits(&self) -> u64 {
        const K: u64 = 0x517c_c1b7_2722_0a95;
        let mix = |h: u64, v: u64| (h.rotate_left(5) ^ v).wrapping_mul(K);
        let mut h = mix(0, self.subpaths.len() as u64);
        for sub in &self.subpaths {
            h = mix(h, u64::from(sub.closed));
            h = mix(h, sub.points.len() as u64);
            for &p in &sub.points {
                let bits = u64::from(p[0].to_bits()) | (u64::from(p[1].to_bits()) << 32);
                h = mix(h, bits);
            }
        }
        h
    }

    /// Exact bitwise equality across subpaths, closed flags, and vertex coordinates.
    #[doc(hidden)]
    pub fn eq_bits(&self, other: &Self) -> bool {
        self.subpaths.len() == other.subpaths.len()
            && self.subpaths.iter().zip(&other.subpaths).all(|(a, b)| {
                a.closed == b.closed
                    && a.points.len() == b.points.len()
                    && a.points.iter().zip(&b.points).all(|(p, q)| {
                        p[0].to_bits() == q[0].to_bits() && p[1].to_bits() == q[1].to_bits()
                    })
            })
    }

    /// Retained heap bytes owned by this path's subpath and vertex buffers.
    #[doc(hidden)]
    pub fn retained_bytes(&self) -> usize {
        let mut bytes = self.subpaths.capacity().saturating_mul(std::mem::size_of::<Subpath>());
        for sub in &self.subpaths {
            bytes = bytes.saturating_add(sub.points.capacity().saturating_mul(std::mem::size_of::<[f32; 2]>()));
        }
        bytes
    }

    fn for_each_segment(
        &self,
        origin: [f32; 2],
        scale: [f32; 2],
        mut visit: impl FnMut([f32; 2], [f32; 2], f64),
    ) {
        let xf = |p: [f32; 2]| [origin[0] + p[0] * scale[0], origin[1] + p[1] * scale[1]];
        let mut emit = |raw_a: [f32; 2], raw_b: [f32; 2]| {
            let a = xf(raw_a);
            let b = xf(raw_b);
            if !a[0].is_finite() || !a[1].is_finite() || !b[0].is_finite() || !b[1].is_finite() {
                return;
            }
            let dx = f64::from(b[0]) - f64::from(a[0]);
            let dy = f64::from(b[1]) - f64::from(a[1]);
            let len = dx.hypot(dy);
            if len.is_finite() && len > 0.0 {
                visit(a, b, len);
            }
        };
        for sub in &self.subpaths {
            if sub.points.len() < 2 {
                continue;
            }
            for w in sub.points.windows(2) {
                emit(w[0], w[1]);
            }
            if sub.closed {
                emit(sub.points[sub.points.len() - 1], sub.points[0]);
            }
        }
    }
}

#[inline]
fn sample_segment(a: [f32; 2], b: [f32; 2], len: f64, t: f32) -> PathSample {
    let dx = f64::from(b[0]) - f64::from(a[0]);
    let dy = f64::from(b[1]) - f64::from(a[1]);
    PathSample {
        point: [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t],
        tangent: [(dx / len) as f32, (dy / len) as f32],
        angle: dy.atan2(dx) as f32,
    }
}

#[cfg(test)]
#[path = "path_tests.rs"]
mod tests;