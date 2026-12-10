//! Styled vector strokes: [`LineJoin`], [`StrokeStyle`], SVG 2 / Chromium dashing, and CPU
//! expansion to non-overlapping antialiased triangles (`KIND_TRIANGLE`).
//!
//! Each stroke piece expands into positive-winding ribbon contours (outer caps and joins plus
//! safe inner miter short-circuits with positive-winding pivot fallback on acute or thick bends),
//! grouped by overlapping axis-aligned bounds and resolved under [`super::FillRule::NonZero`] via
//! [`super::triangulate_compound`]. Adjacent triangles share hard interior edges and never overlap,
//! so translucent strokes composite without joint alpha double-blending across every backend.

mod dash;
mod joins;
mod ribbon;
mod simple;

use std::f64::consts::{PI, SQRT_2};

use dash::{DashOutcome, dash_polyline_into, normalize_dash_array};
use joins::{
    cluster_aabbs_into, collapse_collinear_vertices, expand_dot, extract_snapped_boundary_loops,
    f32_ulp_at, offset_pt, push_ccw_arc, push_inner_join, push_outer_join,
};
use ribbon::{try_expand_direct_ribbon, with_stroke_scratch};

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

/// Geometric epsilon for distinguishing non-zero edge lengths and turns in `f64`.
const GEOM_EPS: f64 = 1e-9;
/// Distance epsilon for walking dash intervals along `f64` polyline edges.
const DASH_EPS: f64 = 1e-12;
/// World-space `f32` ULP threshold above which fallback contours always re-triangulate on
/// snapped world `f32` vertices so quantization cannot push neighboring dashes into overlap.
const SNAPPED_RETRIANGULATE_ULP: f64 = 1e-4;

/// Triangle buffer returned by [`expand_stroke`]: vertices and `(indices, aa_edge_mask)` pairs.
type ExpandedTriangles = (Vec<[f32; 2]>, Vec<([usize; 3], u32)>);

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
    pub fn new() -> Self { Self::default() }

    /// Sets the line cap rendered at open endpoints and dash ends.
    pub fn with_cap(mut self, cap: LineCap) -> Self { self.cap = cap; self }

    /// Sets the line join rendered at interior corners and closed-contour seams.
    pub fn with_join(mut self, join: LineJoin) -> Self { self.join = join; self }

    /// Sets the miter ratio limit (`miter_length / stroke_width`).
    ///
    /// Finite values are clamped to `1.0..=MAX_MITER_LIMIT`; non-finite values (`NaN`, `±inf`)
    /// reset to [`DEFAULT_MITER_LIMIT`] (`4.0`).
    pub fn with_miter_limit(mut self, limit: f32) -> Self {
        self.miter_limit = if limit.is_finite() { limit.clamp(1.0, MAX_MITER_LIMIT) } else { DEFAULT_MITER_LIMIT };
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
        self.dash_offset = if offset.is_finite() { offset.clamp(-MAX_STROKE_DASH_VALUE, MAX_STROKE_DASH_VALUE) } else { 0.0 };
        self
    }

    /// The configured end cap style.
    #[inline]
    pub fn cap(&self) -> LineCap { self.cap }

    /// The configured corner join style.
    #[inline]
    pub fn join(&self) -> LineJoin { self.join }

    /// The configured miter ratio limit (`1.0..=MAX_MITER_LIMIT`).
    #[inline]
    pub fn miter_limit(&self) -> f32 { self.miter_limit }

    /// The normalized even-length dash pattern, or an empty slice for a solid stroke.
    #[inline]
    pub fn dash_array(&self) -> &[f32] { &self.dash_array }

    /// The configured dash phase offset.
    #[inline]
    pub fn dash_offset(&self) -> f32 { self.dash_offset }

    /// Whether this style carries an active dash pattern.
    #[inline]
    pub fn is_dashed(&self) -> bool { !self.dash_array.is_empty() }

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
        let mut out = StrokeStyle { cap: self.cap, join: self.join, miter_limit: self.miter_limit, dash_array: Vec::new(), dash_offset: 0.0 };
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
            self.ops.push(Op::StrokeStyled { points, closed, width, style: Box::new(style), color });
        }
        self
    }

    /// Strokes every subpath of `path` using `style`, closing subpaths marked closed.
    pub fn stroke_path_styled(mut self, path: &Path, width: f32, style: &StrokeStyle, color: Color) -> Shape {
        for sub in &path.subpaths {
            self = self.stroke_styled(sub.points.clone(), sub.closed, width, style.clone(), color);
        }
        self
    }

    /// Parses SVG 2 path data `d` with [`Path::from_svg`] and strokes every subpath using `style`.
    pub fn stroke_svg_styled(self, d: &str, width: f32, style: &StrokeStyle, color: Color) -> Shape {
        self.stroke_path_styled(&Path::from_svg(d), width, style, color)
    }
}

/// Expands a polyline stroke into non-overlapping antialiased triangles (`(vertices, tris)`),
/// where each triangle's 3-bit mask flags only true outer/hole contour edges.
///
/// Returns an empty mesh when `points` has fewer than 2 entries, `width` is non-positive or
/// exceeds [`MAX_STROKE_WIDTH`], any coordinate is non-finite or exceeds [`MAX_STROKE_COORD`],
/// the polyline bounding span exceeds [`MAX_STROKE_SPAN`], or the dash pattern leaves zero ink.
#[doc(hidden)]
pub fn expand_stroke(points: &[[f32; 2]], closed: bool, width: f32, style: &StrokeStyle) -> ExpandedTriangles {
    let mut verts = Vec::new();
    let mut tris = Vec::new();
    expand_stroke_into(points, closed, width, style, &mut verts, &mut tris);
    (verts, tris)
}

/// Expands a polyline stroke directly into caller-owned vertex and triangle buffers, reusing
/// bounded thread-local scratch buffers and emitting non-overlapping ribbon triangles in
/// `O(N)`-expected time whenever the stroke is locally clean and non-self-crossing.
#[doc(hidden)]
pub fn expand_stroke_into(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
) {
    let _ = expand_stroke_into_impl(points, closed, width, style, out_verts, out_tris);
}

#[cfg(test)]
pub(crate) fn expand_stroke_with_mode(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
) -> (Vec<[f32; 2]>, Vec<([usize; 3], u32)>, bool) {
    let mut verts = Vec::new();
    let mut tris = Vec::new();
    let used_direct = expand_stroke_into_impl(points, closed, width, style, &mut verts, &mut tris);
    (verts, tris, used_direct)
}

/// Core stroke expansion implementation. Returns `true` iff at least one stroke piece ran and
/// every emitted piece took the direct ribbon fast path without falling back to planar arrangement.
fn expand_stroke_into_impl(
    points: &[[f32; 2]],
    closed: bool,
    width: f32,
    style: &StrokeStyle,
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
) -> bool {
    out_verts.clear();
    out_tris.clear();
    if points.len() < 2 || !width.is_finite() || width <= 0.0 || width > MAX_STROKE_WIDTH {
        return false;
    }
    let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
    let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
    for &[x, y] in points {
        if !x.is_finite() || !y.is_finite() || x.abs() > MAX_STROKE_COORD || y.abs() > MAX_STROKE_COORD {
            return false;
        }
        let (fx, fy) = (f64::from(x), f64::from(y));
        min_x = min_x.min(fx);
        max_x = max_x.max(fx);
        min_y = min_y.min(fy);
        max_y = max_y.max(fy);
    }
    let span = (max_x - min_x).max(max_y - min_y);
    if !span.is_finite() || span > f64::from(MAX_STROKE_SPAN) {
        return false;
    }
    // Re-center in `f64` around the bounding-box midpoint so downstream `f32` triangulation keeps
    // full mantissa precision even when strokes sit far from the origin.
    let anchor = [min_x + (max_x - min_x) * 0.5, min_y + (max_y - min_y) * 0.5];
    let hw = f64::from(width) * 0.5;
    let miter_limit = f64::from(style.miter_limit.clamp(1.0, MAX_MITER_LIMIT));
    let pad_scale = match style.join {
        LineJoin::Miter => miter_limit.max(SQRT_2),
        LineJoin::Round | LineJoin::Bevel => {
            if style.cap == LineCap::Square { SQRT_2 } else { 1.0 }
        }
    };
    let max_abs_world =
        min_x.abs().max(max_x.abs()).max(min_y.abs()).max(max_y.abs()) + hw * pad_scale;
    let coord_ulp = f32_ulp_at(max_abs_world);

    with_stroke_scratch(|scratch| {
        scratch.local.clear();
        scratch.local.reserve(points.len());
        for &[x, y] in points {
            scratch.local.push([f64::from(x) - anchor[0], f64::from(y) - anchor[1]]);
        }

        let dashed = if style.dash_array.is_empty() {
            DashOutcome::Solid
        } else {
            dash_polyline_into(
                &scratch.local, closed, &style.dash_array, style.dash_offset, style.cap, &mut scratch.dash,
            )
        };

        match dashed {
            DashOutcome::Empty => false,
            DashOutcome::Solid => {
                if try_expand_direct_ribbon(
                    &scratch.local, closed, anchor, hw, style.cap, style.join, miter_limit, &mut scratch.ribbon,
                ) {
                    append_direct_world_mesh(&scratch.ribbon.verts, &scratch.ribbon.tris, out_verts, out_tris);
                    return true;
                }
                let contours = convert_piece_contours(
                    &scratch.local, closed, [1.0, 0.0], hw, style.cap, style.join, miter_limit,
                );
                if !contours.is_empty() {
                    let (local_verts, tris) = triangulate_compound(&contours, FillRule::NonZero);
                    append_verified_world_mesh(&local_verts, &tris, anchor, coord_ulp, out_verts, out_tris);
                }
                false
            }
            DashOutcome::Pieces => {
                if scratch.dash.pieces.len() == 1 {
                    let p = scratch.dash.pieces[0];
                    let pts = &scratch.dash.pts[p.start as usize..(p.start + p.len) as usize];
                    if try_expand_direct_ribbon(
                        pts, p.closed, anchor, hw, style.cap, style.join, miter_limit, &mut scratch.ribbon,
                    ) {
                        append_direct_world_mesh(&scratch.ribbon.verts, &scratch.ribbon.tris, out_verts, out_tris);
                        return true;
                    }
                    let contours = convert_piece_contours(
                        pts, p.closed, p.dot_dir, hw, style.cap, style.join, miter_limit,
                    );
                    if !contours.is_empty() {
                        let (local_verts, tris) = triangulate_compound(&contours, FillRule::NonZero);
                        append_verified_world_mesh(&local_verts, &tris, anchor, coord_ulp, out_verts, out_tris);
                    }
                    return false;
                }

                // Conservative bound for every piece's expanded silhouette so disjoint dashes stay
                // on the O(N)-expected direct ribbon path while touching or post-snap-overlapping
                // dashes cluster together.
                let pad = hw * pad_scale + 1e-3;
                scratch.dash.boxes.clear();
                scratch.dash.boxes.reserve(scratch.dash.pieces.len());
                for p in &scratch.dash.pieces {
                    let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
                    for &[px, py] in &scratch.dash.pts[p.start as usize..(p.start + p.len) as usize] {
                        b[0] = b[0].min(px - pad);
                        b[1] = b[1].min(py - pad);
                        b[2] = b[2].max(px + pad);
                        b[3] = b[3].max(py + pad);
                    }
                    scratch.dash.boxes.push(b);
                }
                cluster_aabbs_into(&mut scratch.dash, 2.0 * coord_ulp);
                let mut all_direct = !scratch.dash.group_ranges.is_empty();
                for gi in 0..scratch.dash.group_ranges.len() {
                    let (g_start, g_len) = scratch.dash.group_ranges[gi];
                    if g_len == 1 {
                        let idx = scratch.dash.group_members[g_start as usize];
                        let p = scratch.dash.pieces[idx];
                        let pts = &scratch.dash.pts[p.start as usize..(p.start + p.len) as usize];
                        if try_expand_direct_ribbon(
                            pts, p.closed, anchor, hw, style.cap, style.join, miter_limit, &mut scratch.ribbon,
                        ) {
                            append_direct_world_mesh(
                                &scratch.ribbon.verts, &scratch.ribbon.tris, out_verts, out_tris,
                            );
                            continue;
                        }
                    }
                    all_direct = false;
                    let mut contours = Vec::new();
                    for m_off in g_start as usize..(g_start + g_len) as usize {
                        let idx = scratch.dash.group_members[m_off];
                        let p = scratch.dash.pieces[idx];
                        let pts = &scratch.dash.pts[p.start as usize..(p.start + p.len) as usize];
                        contours.extend(convert_piece_contours(
                            pts, p.closed, p.dot_dir, hw, style.cap, style.join, miter_limit,
                        ));
                    }
                    if contours.is_empty() {
                        continue;
                    }
                    let (local_verts, tris) = triangulate_compound(&contours, FillRule::NonZero);
                    if !append_verified_world_mesh(
                        &local_verts, &tris, anchor, coord_ulp, out_verts, out_tris,
                    ) {
                        return false;
                    }
                }
                all_direct
            }
        }
    })
}

/// Appends already-verified world-space ribbon vertices and triangles into output buffers.
fn append_direct_world_mesh(
    world_verts: &[[f32; 2]],
    tris: &[([usize; 3], u32)],
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
) {
    if tris.is_empty() {
        return;
    }
    let base = out_verts.len();
    out_verts.extend_from_slice(world_verts);
    out_tris.reserve(tris.len());
    if base == 0 {
        out_tris.extend_from_slice(tris);
    } else {
        out_tris.extend(tris.iter().map(|&([a, b, c], aa)| ([a + base, b + base, c + base], aa)));
    }
}

#[inline]
fn tri_area2_f64(a: [f32; 2], b: [f32; 2], c: [f32; 2]) -> f64 {
    (f64::from(b[0]) - f64::from(a[0])) * (f64::from(c[1]) - f64::from(a[1]))
        - (f64::from(b[1]) - f64::from(a[1])) * (f64::from(c[0]) - f64::from(a[0]))
}

/// Shifts anchor-relative fallback triangles into final world `f32` coordinates and verifies
/// that post-anchor rounding did not flip, collapse, or overlap any triangle. Whenever coarse
/// `f32` quantization (`coord_ulp > 1e-4`) can shift boundary edges or any triangle flips/collapses,
/// re-triangulates the quantized world-space boundary loops under `FillRule::NonZero` so no
/// flipped or overlapping triangle is ever emitted.
/// Returns `false` (clearing both output buffers) if any shifted coordinate overflows to non-finite.
fn append_verified_world_mesh(
    local_verts: &[[f32; 2]],
    local_tris: &[([usize; 3], u32)],
    anchor: [f64; 2],
    coord_ulp: f64,
    out_verts: &mut Vec<[f32; 2]>,
    out_tris: &mut Vec<([usize; 3], u32)>,
) -> bool {
    if local_tris.is_empty() {
        return true;
    }
    let base = out_verts.len();
    out_verts.reserve(local_verts.len());
    for &[vx, vy] in local_verts {
        let (wx, wy) = ((f64::from(vx) + anchor[0]) as f32, (f64::from(vy) + anchor[1]) as f32);
        if !wx.is_finite() || !wy.is_finite() {
            out_verts.clear();
            out_tris.clear();
            return false;
        }
        out_verts.push([wx, wy]);
    }
    let world_slice = &out_verts[base..];
    let all_positive = local_tris.iter().all(|&([a, b, c], _)| {
        let a2 = tri_area2_f64(world_slice[a], world_slice[b], world_slice[c]);
        a2.is_finite() && a2 > 0.0
    });
    if coord_ulp <= SNAPPED_RETRIANGULATE_ULP && all_positive {
        out_tris.reserve(local_tris.len());
        if base == 0 {
            out_tris.extend_from_slice(local_tris);
        } else {
            out_tris.extend(local_tris.iter().map(|&([a, b, c], aa)| ([a + base, b + base, c + base], aa)));
        }
        return true;
    }

    // Choose per-axis integer anchor only where subtraction reduces magnitude (Sterbenz-exact in
    // `f32`) so recentering quantized world vertices loses zero mantissa bits.
    let (rx, ry) = (anchor[0].round(), anchor[1].round());
    let snap_x = if world_slice.iter().all(|p| (f64::from(p[0]) - rx).abs() <= f64::from(p[0]).abs()) {
        rx
    } else {
        0.0
    };
    let snap_y = if world_slice.iter().all(|p| (f64::from(p[1]) - ry).abs() <= f64::from(p[1]).abs()) {
        ry
    } else {
        0.0
    };
    let snap_anchor = [snap_x, snap_y];

    let mut cur_loops = extract_snapped_boundary_loops(world_slice, local_tris, snap_anchor);
    out_verts.truncate(base);
    for pass in 0..3 {
        if cur_loops.is_empty() {
            return true;
        }
        let (re_verts, re_tris) = triangulate_compound(&cur_loops, FillRule::NonZero);
        if re_tris.is_empty() {
            return true;
        }
        out_verts.reserve(re_verts.len());
        let mut any_shifted = false;
        for &[vx, vy] in &re_verts {
            let (wx, wy) = (
                (f64::from(vx) + snap_anchor[0]) as f32,
                (f64::from(vy) + snap_anchor[1]) as f32,
            );
            if !wx.is_finite() || !wy.is_finite() {
                out_verts.clear();
                out_tris.clear();
                return false;
            }
            if (f64::from(wx) - snap_anchor[0]) as f32 != vx
                || (f64::from(wy) - snap_anchor[1]) as f32 != vy
            {
                any_shifted = true;
            }
            out_verts.push([wx, wy]);
        }
        let re_world = &out_verts[base..];
        let re_all_positive = re_tris.iter().all(|&([a, b, c], _)| {
            let a2 = tri_area2_f64(re_world[a], re_world[b], re_world[c]);
            a2.is_finite() && a2 > 0.0
        });
        if (!any_shifted && re_all_positive) || pass == 2 {
            out_tris.reserve(re_tris.len());
            for &([a, b, c], aa) in &re_tris {
                let a2 = tri_area2_f64(re_world[a], re_world[b], re_world[c]);
                if a2.is_finite() && a2 > 0.0 {
                    out_tris.push(([a + base, b + base, c + base], aa));
                }
            }
            return true;
        }
        cur_loops = extract_snapped_boundary_loops(re_world, &re_tris, snap_anchor);
        out_verts.truncate(base);
    }
    true
}

/// Converts one piece's `f64` ribbon contours into finite `f32` loops for `triangulate_compound`.
fn convert_piece_contours(
    points: &[[f64; 2]],
    closed: bool,
    dot_dir: [f64; 2],
    hw: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
) -> Vec<Vec<[f32; 2]>> {
    let raw = expand_piece_contours(points, closed, dot_dir, hw, cap, join, miter_limit);
    let mut converted = Vec::with_capacity(raw.len());
    for loop_pts in raw {
        if loop_pts.len() < 3 {
            continue;
        }
        let mut out_loop = Vec::with_capacity(loop_pts.len());
        for [lx, ly] in loop_pts {
            let (fx, fy) = (lx as f32, ly as f32);
            if !lx.is_finite() || !ly.is_finite() || !fx.is_finite() || !fy.is_finite() {
                return Vec::new();
            }
            out_loop.push([fx, fy]);
        }
        if out_loop.len() >= 3 {
            converted.push(out_loop);
        }
    }
    converted
}

/// Expands one dash piece into positive-winding CCW/CW homological ribbon contours.
fn expand_piece_contours(
    points: &[[f64; 2]],
    closed: bool,
    dot_dir: [f64; 2],
    hw: f64,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f64,
) -> Vec<Vec<[f64; 2]>> {
    let mut clean: Vec<[f64; 2]> = Vec::with_capacity(points.len());
    for &p in points {
        if clean.last().is_none_or(|&prev| dist2_sq(prev, p) > GEOM_EPS * GEOM_EPS) {
            clean.push(p);
        }
    }
    if closed {
        while clean.len() > 1 && dist2_sq(clean[0], clean[clean.len() - 1]) <= GEOM_EPS * GEOM_EPS {
            clean.pop();
        }
    }
    collapse_collinear_vertices(&mut clean, closed);
    if clean.is_empty() {
        return Vec::new();
    }
    if clean.len() == 1 {
        return expand_dot(clean[0], dot_dir, hw, cap);
    }

    let n_pts = clean.len();
    let m = if closed { n_pts } else { n_pts - 1 };
    let (mut starts, mut dirs, mut left_n, mut right_n, mut lens) = (
        Vec::with_capacity(m),
        Vec::with_capacity(m),
        Vec::with_capacity(m),
        Vec::with_capacity(m),
        Vec::with_capacity(m),
    );
    for i in 0..m {
        let (a, b) = (clean[i], clean[(i + 1) % n_pts]);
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
        return expand_dot(clean[0], dot_dir, hw, cap);
    }

    let push_right = |out: &mut Vec<[f64; 2]>, prev: usize, cur: usize, p: [f64; 2]| {
        let cross = dirs[prev][0] * dirs[cur][1] - dirs[prev][1] * dirs[cur][0];
        let dot = dirs[prev][0] * dirs[cur][0] + dirs[prev][1] * dirs[cur][1];
        if cross > GEOM_EPS {
            push_outer_join(out, p, right_n[prev], right_n[cur], dot, hw, join, miter_limit);
        } else if cross < -GEOM_EPS {
            push_inner_join(out, p, right_n[prev], right_n[cur], -cross, dot, lens[prev], lens[cur], hw);
        } else if dot < 0.0 {
            out.push(offset_pt(p, right_n[prev], hw));
            if join == LineJoin::Round {
                push_ccw_arc(out, p, right_n[prev], PI, hw);
            }
            out.push(offset_pt(p, right_n[cur], hw));
        }
    };
    let push_left = |out: &mut Vec<[f64; 2]>, prev: usize, cur: usize, p: [f64; 2]| {
        let cross = dirs[prev][0] * dirs[cur][1] - dirs[prev][1] * dirs[cur][0];
        let dot = dirs[prev][0] * dirs[cur][0] + dirs[prev][1] * dirs[cur][1];
        if cross < -GEOM_EPS {
            push_outer_join(out, p, left_n[cur], left_n[prev], dot, hw, join, miter_limit);
        } else if cross > GEOM_EPS {
            push_inner_join(out, p, left_n[cur], left_n[prev], cross, dot, lens[prev], lens[cur], hw);
        } else if dot < 0.0 {
            out.push(offset_pt(p, left_n[cur], hw));
            out.push(p);
            out.push(offset_pt(p, left_n[prev], hw));
        }
    };

    if closed {
        let (mut right, mut left) = (Vec::with_capacity(m * 2), Vec::with_capacity(m * 2));
        for (i, &start) in starts.iter().enumerate() {
            push_right(&mut right, (i + m - 1) % m, i, start);
        }
        for i in (0..m).rev() {
            push_left(&mut left, (i + m - 1) % m, i, starts[i]);
        }
        vec![right, left]
    } else {
        let mut poly = Vec::with_capacity(m * 4 + 8);
        let (p0, pm, last) = (clean[0], clean[n_pts - 1], m - 1);
        let ext = |n: [f64; 2], d: [f64; 2], s: f64| {
            if cap == LineCap::Square { [n[0] + d[0] * s, n[1] + d[1] * s] } else { n }
        };
        poly.push(offset_pt(p0, ext(right_n[0], dirs[0], -1.0), hw));
        for (i, &start) in starts.iter().enumerate().skip(1) {
            push_right(&mut poly, i - 1, i, start);
        }
        poly.push(offset_pt(pm, ext(right_n[last], dirs[last], 1.0), hw));
        if cap == LineCap::Round {
            push_ccw_arc(&mut poly, pm, right_n[last], PI, hw);
        }
        poly.push(offset_pt(pm, ext(left_n[last], dirs[last], 1.0), hw));
        for i in (1..m).rev() {
            push_left(&mut poly, i - 1, i, starts[i]);
        }
        poly.push(offset_pt(p0, ext(left_n[0], dirs[0], -1.0), hw));
        if cap == LineCap::Round {
            push_ccw_arc(&mut poly, p0, left_n[0], PI, hw);
        }
        vec![poly]
    }
}

#[inline]
fn lerp2(a: [f64; 2], b: [f64; 2], t: f64) -> [f64; 2] {
    let k = t.clamp(0.0, 1.0);
    [a[0] + (b[0] - a[0]) * k, a[1] + (b[1] - a[1]) * k]
}

#[inline]
fn dist2_sq(a: [f64; 2], b: [f64; 2]) -> f64 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    dx * dx + dy * dy
}

#[cfg(test)]
#[path = "stroke_tests.rs"]
mod tests;
