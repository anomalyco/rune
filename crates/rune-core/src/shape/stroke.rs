//! Styled vector strokes: [`LineJoin`], [`StrokeStyle`], SVG 2 / Chromium dashing, and CPU
//! expansion to non-overlapping antialiased triangles (`KIND_TRIANGLE`).
//!
//! Each stroke piece expands into positive-winding ribbon contours (outer caps and joins plus
//! safe inner miter short-circuits with positive-winding pivot fallback on acute or thick bends),
//! grouped by overlapping axis-aligned bounds and resolved under [`FillRule::NonZero`] via
//! [`triangulate_compound`]. Adjacent triangles share hard interior edges and never overlap, so
//! translucent strokes composite without joint alpha double-blending across every backend.

mod dash;

use std::f64::consts::{PI, TAU};

use dash::{DashPiece, DashSubpaths, dash_polyline, normalize_dash_array};

use crate::color::Color;

use super::{FillRule, LineCap, Op, Path, Shape, triangulate_compound};

/// Default SVG 2 / Canvas 2D miter ratio limit (`miter_length / stroke_width`).
pub const DEFAULT_MITER_LIMIT: f32 = 4.0;
/// Maximum allowed miter ratio limit so acute-corner geometry stays finite and bounded.
pub const MAX_MITER_LIMIT: f32 = 1_024.0;
/// Maximum entries in a normalized (even-length) stroke dash array.
pub const MAX_STROKE_DASH_ARRAY: usize = 64;
/// Maximum finite magnitude accepted for dash lengths and offsets.
pub const MAX_STROKE_DASH_VALUE: f32 = 1_048_576.0;
/// Maximum dash pieces emitted for a single stroked polyline before falling back to solid.
pub const MAX_STROKE_DASH_SEGMENTS: usize = 2_048;
/// Maximum bounding-box span accepted by CPU stroke expansion to keep triangulation accurate.
pub const MAX_STROKE_SPAN: f32 = 262_144.0;
/// Maximum stroke width accepted by CPU stroke expansion.
pub const MAX_STROKE_WIDTH: f32 = 65_536.0;
/// Maximum absolute coordinate accepted by CPU stroke expansion (exact integer `f32` range).
pub const MAX_STROKE_COORD: f32 = 16_777_216.0;

/// Maximum chord sagitta error (in the caller's coordinate unit) when tessellating round arcs.
const ARC_TOLERANCE: f64 = 0.15;
/// Hard ceiling on polygonal steps for a full 2π round cap or zero-length dot.
const MAX_CIRCLE_STEPS: usize = 64;
/// Geometric epsilon for distinguishing non-zero edge lengths and turns in `f64`.
const GEOM_EPS: f64 = 1e-9;
/// Distance epsilon for walking dash intervals along `f64` polyline edges.
const DASH_EPS: f64 = 1e-12;

/// Triangle buffer returned by [`expand_stroke`]: vertices and `(indices, aa_edge_mask)` pairs.
type ExpandedTriangles = (Vec<[f32; 2]>, Vec<([usize; 3], u32)>);
type PieceContours = (Vec<Vec<[f32; 2]>>, [f64; 4]);

/// How consecutive segments of a stroked polyline meet at a corner, following SVG 2 / Canvas 2D
/// `stroke-linejoin` conventions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LineJoin {
    /// Sharp corner extending outer edges to their intersection, falling back to [`Self::Bevel`]
    /// when `miter_length / stroke_width > miter_limit` (`1 / sin(theta / 2) > miter_limit`).
    Miter,
    /// Circular arc of radius `width / 2` connecting the two outer segment edges.
    #[default]
    Round,
    /// Straight chamfer connecting the two outer segment edges directly.
    Bevel,
}

/// Cap, join, miter-limit, and dash parameters for [`Shape::stroke_styled`],
/// [`Shape::stroke_path_styled`], and [`Shape::stroke_svg_styled`].
///
/// Defaults match [`Shape::stroke`]: [`LineCap::Round`], [`LineJoin::Round`], `miter_limit: 4.0`,
/// and a solid (undashed) pattern.
///
/// ```
/// use rune_core::Color;
/// use rune_core::shape::{LineCap, LineJoin, Shape, StrokeStyle};
///
/// let style = StrokeStyle::new()
///     .with_cap(LineCap::Square)
///     .with_join(LineJoin::Miter)
///     .with_miter_limit(4.0)
///     .with_dash_array([6.0, 3.0])
///     .with_dash_offset(1.5);
/// let shape = Shape::new().stroke_styled(
///     [[0.0, 0.0], [20.0, 0.0], [20.0, 20.0]],
///     false,
///     2.0,
///     style,
///     Color::WHITE,
/// );
/// assert!(!shape.is_empty());
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct StrokeStyle {
    cap: LineCap,
    join: LineJoin,
    miter_limit: f32,
    dash_array: Vec<f32>,
    dash_offset: f32,
}

impl Default for StrokeStyle {
    fn default() -> Self {
        Self {
            cap: LineCap::Round,
            join: LineJoin::Round,
            miter_limit: DEFAULT_MITER_LIMIT,
            dash_array: Vec::new(),
            dash_offset: 0.0,
        }
    }
}

impl StrokeStyle {
    /// Creates a default [`StrokeStyle`] (round caps, round joins, miter limit `4.0`, solid).
    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the line cap rendered at open endpoints and dash ends.
    pub fn with_cap(mut self, cap: LineCap) -> Self {
        self.cap = cap;
        self
    }

    /// Sets the line join rendered at interior corners and closed-contour seams.
    pub fn with_join(mut self, join: LineJoin) -> Self {
        self.join = join;
        self
    }

    /// Sets the miter ratio limit (`miter_length / stroke_width`).
    ///
    /// Finite values are clamped to `1.0..=MAX_MITER_LIMIT`; non-finite values (`NaN`, `±inf`)
    /// reset to [`DEFAULT_MITER_LIMIT`] (`4.0`).
    pub fn with_miter_limit(mut self, limit: f32) -> Self {
        self.miter_limit = if limit.is_finite() {
            limit.clamp(1.0, MAX_MITER_LIMIT)
        } else {
            DEFAULT_MITER_LIMIT
        };
        self
    }

    /// Sets the SVG 2 / Canvas 2D dash pattern (`[on, off, ...]`).
    ///
    /// Odd-length arrays are repeated once to even length. Empty arrays, all-zero arrays,
    /// arrays containing any negative or non-finite entry, arrays with all-zero gap lengths, or
    /// arrays whose normalized length exceeds [`MAX_STROKE_DASH_ARRAY`] reset to a solid stroke.
    pub fn with_dash_array(mut self, dashes: impl AsRef<[f32]>) -> Self {
        self.dash_array = normalize_dash_array(dashes.as_ref());
        self
    }

    /// Sets the starting phase offset into the dash pattern (in stroke units).
    ///
    /// Positive offsets advance into the pattern (shifting dashes backward along the path);
    /// negative offsets shift dashes forward. Non-finite values reset to `0.0`.
    pub fn with_dash_offset(mut self, offset: f32) -> Self {
        self.dash_offset = if offset.is_finite() {
            offset.clamp(-MAX_STROKE_DASH_VALUE, MAX_STROKE_DASH_VALUE)
        } else {
            0.0
        };
        self
    }

    /// The configured end cap style.
    #[inline]
    pub fn cap(&self) -> LineCap {
        self.cap
    }

    /// The configured corner join style.
    #[inline]
    pub fn join(&self) -> LineJoin {
        self.join
    }

    /// The configured miter ratio limit (`1.0..=MAX_MITER_LIMIT`).
    #[inline]
    pub fn miter_limit(&self) -> f32 {
        self.miter_limit
    }

    /// The normalized even-length dash pattern, or an empty slice for a solid stroke.
    #[inline]
    pub fn dash_array(&self) -> &[f32] {
        &self.dash_array
    }

    /// The configured dash phase offset.
    #[inline]
    pub fn dash_offset(&self) -> f32 {
        self.dash_offset
    }

    /// Whether this style carries an active dash pattern.
    #[inline]
    pub fn is_dashed(&self) -> bool {
        !self.dash_array.is_empty()
    }

    /// Advances `dash_offset` forward by `delta` wrapped modulo the pattern period so
    /// [`Shape::trimmed`] keeps dashes pinned along the original path.
    pub(super) fn advance_dash_offset(&mut self, delta: f32) {
        if self.dash_array.is_empty() || !delta.is_finite() {
            return;
        }
        let period: f64 = self.dash_array.iter().map(|&v| f64::from(v)).sum();
        if !period.is_finite() || period <= 0.0 {
            return;
        }
        let next = (f64::from(self.dash_offset) + f64::from(delta)).rem_euclid(period);
        self.dash_offset = if next.is_finite() && next < period { next as f32 } else { 0.0 };
    }

    /// Returns a copy with dash lengths and offset scaled by `factor` (e.g. device px per pt).
    /// Falls back to a solid stroke if `factor` is invalid or any scaled entry overflows.
    #[doc(hidden)]
    pub fn scaled(&self, factor: f32) -> StrokeStyle {
        if self.dash_array.is_empty() || (factor - 1.0).abs() <= f32::EPSILON {
            return self.clone();
        }
        let mut out = StrokeStyle {
            cap: self.cap,
            join: self.join,
            miter_limit: self.miter_limit,
            dash_array: Vec::new(),
            dash_offset: 0.0,
        };
        if !factor.is_finite() || factor <= 0.0 {
            return out;
        }
        let f = f64::from(factor);
        let mut scaled = Vec::with_capacity(self.dash_array.len());
        let mut sum = 0.0f64;
        for &v in &self.dash_array {
            let sv = (f64::from(v) * f) as f32;
            if !sv.is_finite() || sv < 0.0 {
                return out;
            }
            scaled.push(sv);
            sum += f64::from(sv);
        }
        let off = (f64::from(self.dash_offset) * f) as f32;
        if sum.is_finite() && sum > 0.0 && off.is_finite() {
            out.dash_array = scaled;
            out.dash_offset = off;
        }
        out
    }
}

impl Shape {
    /// Strokes a polyline through `points` with full [`StrokeStyle`] control (caps including
    /// [`LineCap::Square`], [`LineJoin`], miter limit, and dashes).
    ///
    /// Styled and translucent strokes expand into non-overlapping antialiased triangles so
    /// overlapping corners and crossings composite without alpha double-blending.
    pub fn stroke_styled(
        mut self,
        points: impl Into<Vec<[f32; 2]>>,
        closed: bool,
        width: f32,
        style: StrokeStyle,
        color: Color,
    ) -> Shape {
        let points = points.into();
        if points.len() >= 2 && width.is_finite() && width > 0.0 {
            self.ops.push(Op::StrokeStyled {
                points,
                closed,
                width,
                style: Box::new(style),
                color,
            });
        }
        self
    }

    /// Strokes every subpath of `path` using `style`, closing subpaths marked closed.
    pub fn stroke_path_styled(
        mut self,
        path: &Path,
        width: f32,
        style: &StrokeStyle,
        color: Color,
    ) -> Shape {
        for sub in &path.subpaths {
            self = self.stroke_styled(sub.points.clone(), sub.closed, width, style.clone(), color);
        }
        self
    }

    /// Parses SVG 2 path data `d` with [`Path::from_svg`] and strokes every subpath using `style`.
    pub fn stroke_svg_styled(
        self,
        d: &str,
        width: f32,
        style: &StrokeStyle,
        color: Color,
    ) -> Shape {
        let path = Path::from_svg(d);
        self.stroke_path_styled(&path, width, style, color)
    }
}

/// Expands a polyline stroke into non-overlapping antialiased triangles (`(vertices, tris)`),
/// where each triangle's 3-bit mask flags only true outer/hole contour edges.
///
/// Returns an empty mesh when `points` has fewer than 2 entries, `width` is non-positive or
/// exceeds [`MAX_STROKE_WIDTH`], any coordinate is non-finite or exceeds [`MAX_STROKE_COORD`],
/// the polyline bounding span exceeds [`MAX_STROKE_SPAN`], or the dash pattern leaves zero ink.
#[doc(hidden)]
pub fn expand_stroke(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
) -> ExpandedTriangles {
    if points.len() < 2 || !width.is_finite() || width <= 0.0 || width > MAX_STROKE_WIDTH {
        return (Vec::new(), Vec::new());
    }
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for &[x, y] in points {
        if !x.is_finite()
            || !y.is_finite()
            || x.abs() > MAX_STROKE_COORD
            || y.abs() > MAX_STROKE_COORD
        {
            return (Vec::new(), Vec::new());
        }
        let (fx, fy) = (f64::from(x), f64::from(y));
        min_x = min_x.min(fx);
        max_x = max_x.max(fx);
        min_y = min_y.min(fy);
        max_y = max_y.max(fy);
    }
    let span = (max_x - min_x).max(max_y - min_y);
    if !span.is_finite() || span > f64::from(MAX_STROKE_SPAN) {
        return (Vec::new(), Vec::new());
    }
    // Re-center in `f64` around the bounding-box midpoint so downstream `f32` triangulation keeps
    // full mantissa precision even when strokes sit far from the origin.
    let anchor = [min_x + (max_x - min_x) * 0.5, min_y + (max_y - min_y) * 0.5];
    let local: Vec<[f64; 2]> = points
        .iter()
        .map(|&[x, y]| [f64::from(x) - anchor[0], f64::from(y) - anchor[1]])
        .collect();

    let hw = f64::from(width) * 0.5;
    let miter_limit = f64::from(style.miter_limit.clamp(1.0, MAX_MITER_LIMIT));
    let pieces = if style.dash_array.is_empty() {
        vec![DashPiece { points: local, closed, dot_dir: [1.0, 0.0] }]
    } else {
        match dash_polyline(&local, closed, &style.dash_array, style.dash_offset, style.cap) {
            DashSubpaths::Solid => {
                vec![DashPiece { points: local, closed, dot_dir: [1.0, 0.0] }]
            }
            DashSubpaths::Empty => return (Vec::new(), Vec::new()),
            DashSubpaths::Pieces(list) => list,
        }
    };

    let mut piece_contours: Vec<PieceContours> = Vec::with_capacity(pieces.len());
    for piece in &pieces {
        let raw = expand_piece_contours(piece, hw, style.cap, style.join, miter_limit);
        if raw.is_empty() {
            continue;
        }
        let mut bbox = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
        let mut converted = Vec::with_capacity(raw.len());
        let mut ok = true;
        for loop_pts in raw {
            if loop_pts.len() < 3 {
                continue;
            }
            let mut out_loop = Vec::with_capacity(loop_pts.len());
            for [lx, ly] in loop_pts {
                if !lx.is_finite() || !ly.is_finite() {
                    ok = false;
                    break;
                }
                bbox[0] = bbox[0].min(lx);
                bbox[1] = bbox[1].min(ly);
                bbox[2] = bbox[2].max(lx);
                bbox[3] = bbox[3].max(ly);
                let (fx, fy) = (lx as f32, ly as f32);
                if !fx.is_finite() || !fy.is_finite() {
                    ok = false;
                    break;
                }
                out_loop.push([fx, fy]);
            }
            if !ok {
                break;
            }
            if out_loop.len() >= 3 {
                converted.push(out_loop);
            }
        }
        if ok && !converted.is_empty() && bbox.iter().all(|v| v.is_finite()) {
            piece_contours.push((converted, bbox));
        }
    }

    if piece_contours.is_empty() {
        return (Vec::new(), Vec::new());
    }

    let (local_verts, tris) = triangulate_clustered(piece_contours);
    let mut world_verts = Vec::with_capacity(local_verts.len());
    for [vx, vy] in local_verts {
        let wx = (f64::from(vx) + anchor[0]) as f32;
        let wy = (f64::from(vy) + anchor[1]) as f32;
        if !wx.is_finite() || !wy.is_finite() {
            return (Vec::new(), Vec::new());
        }
        world_verts.push([wx, wy]);
    }
    (world_verts, tris)
}

/// Expands one dash piece into positive-winding CCW/CW homological ribbon contours.
fn expand_piece_contours(
    piece: &DashPiece,
    hw: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
) -> Vec<Vec<[f64; 2]>> {
    let mut clean: Vec<[f64; 2]> = Vec::with_capacity(piece.points.len());
    for &p in &piece.points {
        if clean.last().is_none_or(|&prev| dist2_sq(prev, p) > GEOM_EPS * GEOM_EPS) {
            clean.push(p);
        }
    }
    if piece.closed {
        while clean.len() > 1 && dist2_sq(clean[0], clean[clean.len() - 1]) <= GEOM_EPS * GEOM_EPS {
            clean.pop();
        }
    }
    if clean.is_empty() {
        return Vec::new();
    }
    if clean.len() == 1 {
        return expand_dot(clean[0], piece.dot_dir, hw, cap);
    }

    let n_pts = clean.len();
    let m = if piece.closed { n_pts } else { n_pts - 1 };
    let mut starts = Vec::with_capacity(m);
    let mut dirs = Vec::with_capacity(m);
    let mut left_n = Vec::with_capacity(m);
    let mut right_n = Vec::with_capacity(m);
    let mut lens = Vec::with_capacity(m);
    for i in 0..m {
        let a = clean[i];
        let b = clean[(i + 1) % n_pts];
        let l = (b[0] - a[0]).hypot(b[1] - a[1]);
        if l <= GEOM_EPS {
            continue;
        }
        let d = [(b[0] - a[0]) / l, (b[1] - a[1]) / l];
        starts.push(a);
        dirs.push(d);
        left_n.push([-d[1], d[0]]);
        right_n.push([d[1], -d[0]]);
        lens.push(l);
    }
    let m = dirs.len();
    if m == 0 {
        return expand_dot(clean[0], piece.dot_dir, hw, cap);
    }

    let push_right = |out: &mut Vec<[f64; 2]>, prev: usize, cur: usize, p: [f64; 2]| {
        let cross = dirs[prev][0] * dirs[cur][1] - dirs[prev][1] * dirs[cur][0];
        let dot = dirs[prev][0] * dirs[cur][0] + dirs[prev][1] * dirs[cur][1];
        if cross > GEOM_EPS {
            push_outer_join(out, p, right_n[prev], right_n[cur], dot, hw, join, miter_limit);
        } else if cross < -GEOM_EPS {
            push_inner_join(
                out,
                p,
                right_n[prev],
                right_n[cur],
                -cross,
                dot,
                lens[prev],
                lens[cur],
                hw,
            );
        } else if dot < 0.0 {
            out.push([p[0] + right_n[prev][0] * hw, p[1] + right_n[prev][1] * hw]);
            if join == LineJoin::Round {
                push_ccw_arc(out, p, right_n[prev], PI, hw);
            }
            out.push([p[0] + right_n[cur][0] * hw, p[1] + right_n[cur][1] * hw]);
        }
    };
    let push_left = |out: &mut Vec<[f64; 2]>, prev: usize, cur: usize, p: [f64; 2]| {
        let cross = dirs[prev][0] * dirs[cur][1] - dirs[prev][1] * dirs[cur][0];
        let dot = dirs[prev][0] * dirs[cur][0] + dirs[prev][1] * dirs[cur][1];
        if cross < -GEOM_EPS {
            push_outer_join(out, p, left_n[cur], left_n[prev], dot, hw, join, miter_limit);
        } else if cross > GEOM_EPS {
            push_inner_join(
                out,
                p,
                left_n[cur],
                left_n[prev],
                cross,
                dot,
                lens[prev],
                lens[cur],
                hw,
            );
        } else if dot < 0.0 {
            out.push([p[0] + left_n[cur][0] * hw, p[1] + left_n[cur][1] * hw]);
            out.push(p);
            out.push([p[0] + left_n[prev][0] * hw, p[1] + left_n[prev][1] * hw]);
        }
    };

    if piece.closed {
        let mut right = Vec::with_capacity(m * 2);
        let mut left = Vec::with_capacity(m * 2);
        for (i, &start) in starts.iter().enumerate() {
            let prev = (i + m - 1) % m;
            push_right(&mut right, prev, i, start);
        }
        for i in (0..m).rev() {
            let prev = (i + m - 1) % m;
            push_left(&mut left, prev, i, starts[i]);
        }
        vec![right, left]
    } else {
        let mut poly = Vec::with_capacity(m * 4 + 8);
        let p0 = clean[0];
        let pm = clean[n_pts - 1];
        if cap == LineCap::Square {
            poly.push([
                p0[0] + (right_n[0][0] - dirs[0][0]) * hw,
                p0[1] + (right_n[0][1] - dirs[0][1]) * hw,
            ]);
        } else {
            poly.push([p0[0] + right_n[0][0] * hw, p0[1] + right_n[0][1] * hw]);
        }
        for (i, &start) in starts.iter().enumerate().skip(1) {
            push_right(&mut poly, i - 1, i, start);
        }
        let last = m - 1;
        if cap == LineCap::Square {
            poly.push([
                pm[0] + (right_n[last][0] + dirs[last][0]) * hw,
                pm[1] + (right_n[last][1] + dirs[last][1]) * hw,
            ]);
            poly.push([
                pm[0] + (left_n[last][0] + dirs[last][0]) * hw,
                pm[1] + (left_n[last][1] + dirs[last][1]) * hw,
            ]);
        } else {
            poly.push([pm[0] + right_n[last][0] * hw, pm[1] + right_n[last][1] * hw]);
            if cap == LineCap::Round {
                push_ccw_arc(&mut poly, pm, right_n[last], PI, hw);
            }
            poly.push([pm[0] + left_n[last][0] * hw, pm[1] + left_n[last][1] * hw]);
        }
        for i in (1..m).rev() {
            push_left(&mut poly, i - 1, i, starts[i]);
        }
        if cap == LineCap::Square {
            poly.push([
                p0[0] + (left_n[0][0] - dirs[0][0]) * hw,
                p0[1] + (left_n[0][1] - dirs[0][1]) * hw,
            ]);
        } else {
            poly.push([p0[0] + left_n[0][0] * hw, p0[1] + left_n[0][1] * hw]);
            if cap == LineCap::Round {
                push_ccw_arc(&mut poly, p0, left_n[0], PI, hw);
            }
        }
        vec![poly]
    }
}

/// Expands a zero-length subpath or zero-length dash dot according to `cap`.
fn expand_dot(center: [f64; 2], dir: [f64; 2], hw: f64, cap: LineCap) -> Vec<Vec<[f64; 2]>> {
    match cap {
        LineCap::Butt => Vec::new(),
        LineCap::Square => {
            let len = dir[0].hypot(dir[1]);
            let d = if len > GEOM_EPS { [dir[0] / len, dir[1] / len] } else { [1.0, 0.0] };
            let n = [-d[1], d[0]];
            vec![vec![
                [center[0] + (-d[0] - n[0]) * hw, center[1] + (-d[1] - n[1]) * hw],
                [center[0] + (d[0] - n[0]) * hw, center[1] + (d[1] - n[1]) * hw],
                [center[0] + (d[0] + n[0]) * hw, center[1] + (d[1] + n[1]) * hw],
                [center[0] + (-d[0] + n[0]) * hw, center[1] + (-d[1] + n[1]) * hw],
            ]]
        }
        LineCap::Round => {
            let steps = arc_steps(hw, TAU).max(8);
            let mut ring = Vec::with_capacity(steps);
            for i in 0..steps {
                let angle = TAU * (i as f64) / (steps as f64);
                let (s, c) = angle.sin_cos();
                ring.push([center[0] + c * hw, center[1] + s * hw]);
            }
            vec![ring]
        }
    }
}

/// Emits an outer corner join sweeping CCW from unit normal `o1` to `o2`.
#[allow(clippy::too_many_arguments)]
fn push_outer_join(
    out: &mut Vec<[f64; 2]>,
    p: [f64; 2],
    o1: [f64; 2],
    o2: [f64; 2],
    dot: f64,
    hw: f64,
    join: LineJoin,
    miter_limit: f64,
) {
    match join {
        LineJoin::Miter => {
            let denom = 1.0 + dot;
            if denom > 1e-12 && denom * miter_limit * miter_limit >= 2.0 {
                let k = hw / denom;
                let mx = p[0] + (o1[0] + o2[0]) * k;
                let my = p[1] + (o1[1] + o2[1]) * k;
                if mx.is_finite() && my.is_finite() {
                    out.push([mx, my]);
                    return;
                }
            }
            out.push([p[0] + o1[0] * hw, p[1] + o1[1] * hw]);
            out.push([p[0] + o2[0] * hw, p[1] + o2[1] * hw]);
        }
        LineJoin::Bevel => {
            out.push([p[0] + o1[0] * hw, p[1] + o1[1] * hw]);
            out.push([p[0] + o2[0] * hw, p[1] + o2[1] * hw]);
        }
        LineJoin::Round => {
            out.push([p[0] + o1[0] * hw, p[1] + o1[1] * hw]);
            let mut sweep = (o1[0] * o2[1] - o1[1] * o2[0]).atan2(o1[0] * o2[0] + o1[1] * o2[1]);
            if sweep < 0.0 {
                sweep += TAU;
            }
            if sweep > 1e-4 {
                push_ccw_arc(out, p, o1, sweep, hw);
            }
            out.push([p[0] + o2[0] * hw, p[1] + o2[1] * hw]);
        }
    }
}

/// Emits an inner corner join: uses the exact inner miter when it lies safely within both
/// neighbouring half-segments (`t_in < 0.49 * min(len1, len2)`), otherwise routes through the
/// centerline pivot `p` so the overlap loop retains strictly positive winding under `NonZero`.
#[allow(clippy::too_many_arguments)]
fn push_inner_join(
    out: &mut Vec<[f64; 2]>,
    p: [f64; 2],
    in_first: [f64; 2],
    in_second: [f64; 2],
    abs_cross: f64,
    dot: f64,
    len1: f64,
    len2: f64,
    hw: f64,
) {
    let denom = 1.0 + dot;
    if denom > 1e-12 {
        let t_in = (hw * abs_cross) / denom;
        if t_in < 0.49 * len1.min(len2) {
            let k = hw / denom;
            let mx = p[0] + (in_first[0] + in_second[0]) * k;
            let my = p[1] + (in_first[1] + in_second[1]) * k;
            if mx.is_finite() && my.is_finite() {
                out.push([mx, my]);
                return;
            }
        }
    }
    out.push([p[0] + in_first[0] * hw, p[1] + in_first[1] * hw]);
    out.push(p);
    out.push([p[0] + in_second[0] * hw, p[1] + in_second[1] * hw]);
}

/// Emits interior points (excluding start and end) of a CCW circular arc from unit direction `u`.
fn push_ccw_arc(out: &mut Vec<[f64; 2]>, center: [f64; 2], u: [f64; 2], sweep: f64, hw: f64) {
    let steps = arc_steps(hw, sweep);
    if steps <= 1 {
        return;
    }
    let a0 = u[1].atan2(u[0]);
    for i in 1..steps {
        let angle = a0 + sweep * (i as f64) / (steps as f64);
        let (s, c) = angle.sin_cos();
        out.push([center[0] + c * hw, center[1] + s * hw]);
    }
}

/// Polygonal step count for an arc of radius `r` and angle `sweep` within [`ARC_TOLERANCE`].
fn arc_steps(r: f64, sweep: f64) -> usize {
    if !r.is_finite() || r <= 0.0 || !sweep.is_finite() || sweep <= 1e-4 {
        return 1;
    }
    let min_steps = (sweep / (PI * 0.25)).ceil().max(1.0) as usize;
    let max_steps = ((sweep / TAU) * (MAX_CIRCLE_STEPS as f64)).ceil().max(1.0) as usize;
    let cos_half = (1.0 - ARC_TOLERANCE / r).clamp(-1.0, 1.0);
    let dtheta = 2.0 * cos_half.acos();
    let tol_steps = if dtheta > 1e-4 { (sweep / dtheta).ceil() as usize } else { max_steps };
    tol_steps.clamp(min_steps, max_steps.max(min_steps).min(MAX_CIRCLE_STEPS))
}

/// Clusters dash pieces whose AABBs overlap and triangulates each cluster independently under
/// [`FillRule::NonZero`] so disjoint dashes avoid cross-piece intersection sweeps while touching
/// or overlapping dashes union with zero double-blending.
fn triangulate_clustered(pieces: Vec<PieceContours>) -> ExpandedTriangles {
    let count = pieces.len();
    if count == 1 {
        return triangulate_compound(&pieces[0].0, FillRule::NonZero);
    }

    let mut parent: Vec<usize> = (0..count).collect();
    let mut order: Vec<usize> = (0..count).collect();
    order.sort_by(|&a, &b| pieces[a].1[0].total_cmp(&pieces[b].1[0]));

    for idx_a in 0..count {
        let i = order[idx_a];
        let bi = pieces[i].1;
        let pad_i = ((bi[2] - bi[0]).max(bi[3] - bi[1]).max(1.0)) * 1e-5;
        for &j in &order[idx_a + 1..] {
            let bj = pieces[j].1;
            let pad = pad_i.max(((bj[2] - bj[0]).max(bj[3] - bj[1]).max(1.0)) * 1e-5);
            if bj[0] > bi[2] + pad {
                break;
            }
            if bj[1] <= bi[3] + pad && bi[1] <= bj[3] + pad {
                uf_union(&mut parent, i, j);
            }
        }
    }

    let mut groups: Vec<Vec<Vec<[f32; 2]>>> = vec![Vec::new(); count];
    for (i, (contours, _)) in pieces.into_iter().enumerate() {
        let root = uf_find(&mut parent, i);
        groups[root].extend(contours);
    }

    let mut all_verts = Vec::new();
    let mut all_tris = Vec::new();
    for group in groups {
        if group.is_empty() {
            continue;
        }
        let (verts, tris) = triangulate_compound(&group, FillRule::NonZero);
        if tris.is_empty() {
            continue;
        }
        let base = all_verts.len();
        all_verts.extend(verts);
        all_tris.extend(
            tris.into_iter().map(|([a, b, c], aa)| ([a + base, b + base, c + base], aa)),
        );
    }
    (all_verts, all_tris)
}

fn uf_find(parent: &mut [usize], mut x: usize) -> usize {
    while parent[x] != x {
        parent[x] = parent[parent[x]];
        x = parent[x];
    }
    x
}

fn uf_union(parent: &mut [usize], a: usize, b: usize) {
    let ra = uf_find(parent, a);
    let rb = uf_find(parent, b);
    if ra != rb {
        parent[rb] = ra;
    }
}

#[inline]
fn lerp2(a: [f64; 2], b: [f64; 2], t: f64) -> [f64; 2] {
    let k = t.clamp(0.0, 1.0);
    [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k]
}

#[inline]
fn dist2_sq(a: [f64; 2], b: [f64; 2]) -> f64 {
    let dx = b[0] - a[0];
    let dy = b[1] - a[1];
    dx * dx + dy * dy
}

#[cfg(test)]
#[path = "stroke_tests.rs"]
mod tests;