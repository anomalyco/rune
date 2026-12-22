//! Pure geometry, port anchor calculation, Bézier/step routing, and distance hit-testing.

use std::collections::HashMap;

use rune::Path;

use super::types::{
    EdgeStyle, GraphNode, GraphNodeId, GraphPortId, PortEndpoint, PortSide, PortSpec,
};

/// Number of linear segments used when sampling a cubic Bézier for hit testing.
const HIT_TEST_SAMPLES: usize = 24;

/// Snaps `point` to a square grid of `spacing` world points when `spacing` is finite and positive.
pub fn snap_point(point: [f32; 2], spacing: Option<f32>) -> [f32; 2] {
    snap_point_xy(point, spacing.map(|s| [s, s]))
}

/// Snaps `point` independently along X and Y using `spacing` (`[step_x, step_y]`) in world points.
/// Each axis snaps when its step is finite and positive; non-positive or non-finite steps leave
/// that axis unsnapped.
pub fn snap_point_xy(point: [f32; 2], spacing: Option<[f32; 2]>) -> [f32; 2] {
    let Some([sx, sy]) = spacing else {
        return [point[0] + 0.0, point[1] + 0.0];
    };
    let x = if sx.is_finite() && sx > 0.0 {
        (point[0] / sx).round() * sx + 0.0
    } else {
        point[0] + 0.0
    };
    let y = if sy.is_finite() && sy > 0.0 {
        (point[1] / sy).round() * sy + 0.0
    } else {
        point[1] + 0.0
    };
    [x, y]
}

/// Normalizes two opposite corners into `[min_x, min_y, width, height]`.
pub fn normalize_rect(a: [f32; 2], b: [f32; 2]) -> [f32; 4] {
    let min_x = a[0].min(b[0]);
    let min_y = a[1].min(b[1]);
    let max_x = a[0].max(b[0]);
    let max_y = a[1].max(b[1]);
    [min_x, min_y, (max_x - min_x).max(0.0), (max_y - min_y).max(0.0)]
}

/// Returns `true` when axis-aligned rectangles `[x, y, w, h]` intersect (inclusive of edges).
pub fn rects_intersect(a: [f32; 4], b: [f32; 4]) -> bool {
    a[0] <= b[0] + b[2]
        && a[0] + a[2] >= b[0]
        && a[1] <= b[1] + b[3]
        && a[1] + a[3] >= b[1]
}

/// Returns `true` when `point` lies inside axis-aligned rectangle `[x, y, w, h]` (inclusive).
pub(crate) fn point_in_rect(point: [f32; 2], rect: [f32; 4]) -> bool {
    point[0] >= rect[0]
        && point[0] <= rect[0] + rect[2]
        && point[1] >= rect[1]
        && point[1] <= rect[1] + rect[3]
}

/// Computes the local anchor offset `[x, y]` of `port_id` relative to `node`'s top-left corner.
pub fn port_local_anchor(node: &GraphNode, port_id: &GraphPortId) -> Option<[f32; 2]> {
    port_local_anchor_for_size(node, node.size, port_id)
}

const INLINE_PORT_DEDUP_LIMIT: usize = 8;

#[inline]
fn port_side_index(side: PortSide) -> usize {
    match side {
        PortSide::Left => 0,
        PortSide::Right => 1,
        PortSide::Top => 2,
        PortSide::Bottom => 3,
    }
}

#[inline]
fn port_anchor_from_slot(
    side: PortSide,
    offset: Option<f32>,
    index_on_side: usize,
    same_side_count: usize,
    size: [f32; 2],
) -> [f32; 2] {
    let [w, h] = size;
    let fraction = if let Some(explicit) = offset.filter(|v| v.is_finite()) {
        explicit.clamp(0.0, 1.0)
    } else if same_side_count == 0 {
        0.5
    } else {
        // Keep auto-placed side ports below the header strip on Left/Right for balanced cards.
        let raw = (index_on_side as f32 + 1.0) / (same_side_count as f32 + 1.0);
        match side {
            PortSide::Left | PortSide::Right if h >= 72.0 => {
                let top_pad = 36.0 / h;
                let bottom_pad = 10.0 / h;
                let span = (1.0 - top_pad - bottom_pad).max(0.15);
                (top_pad + raw * span).clamp(0.08, 0.92)
            }
            _ => raw,
        }
    };
    match side {
        PortSide::Left => [0.0, h * fraction],
        PortSide::Right => [w, h * fraction],
        PortSide::Top => [w * fraction, 0.0],
        PortSide::Bottom => [w * fraction, h],
    }
}

/// Like [`port_local_anchor_for_size`], also returning the port's [`PortSide`] from the single
/// [`GraphNode::find_port`] lookup.
pub(crate) fn port_local_anchor_with_side(
    node: &GraphNode,
    size: [f32; 2],
    port_id: &GraphPortId,
) -> Option<([f32; 2], PortSide)> {
    let spec = node.find_port(port_id)?;
    let mut same_side_count = 0usize;
    let mut index_on_side = 0usize;
    if spec.offset.is_none_or(|v| !v.is_finite()) {
        for p in &node.ports {
            if p.side == spec.side && p.offset.is_none_or(|v| !v.is_finite()) {
                if p.id == *port_id {
                    index_on_side = same_side_count;
                }
                same_side_count += 1;
            }
        }
    }
    Some((
        port_anchor_from_slot(spec.side, spec.offset, index_on_side, same_side_count, size),
        spec.side,
    ))
}

/// Like [`port_local_anchor`], using an explicit `size` (such as a group's live refitted size).
pub(crate) fn port_local_anchor_for_size(
    node: &GraphNode,
    size: [f32; 2],
    port_id: &GraphPortId,
) -> Option<[f32; 2]> {
    port_local_anchor_with_side(node, size, port_id).map(|(anchor, _)| anchor)
}

/// Visits every port in `ports` with its local anchor `[x, y]` for `size`, matching
/// [`port_local_anchor_for_size`] (including first-spec / last-auto-slot parity on duplicate IDs)
/// in O(P) time while avoiding heap allocation when `ports.len() <= INLINE_PORT_DEDUP_LIMIT` and
/// IDs are unique.
pub(super) fn for_each_port_anchor<'a>(
    ports: &'a [PortSpec],
    size: [f32; 2],
    scratch: &mut HashMap<&'a GraphPortId, (&'a PortSpec, usize)>,
    mut visit: impl FnMut(&'a PortSpec, [f32; 2]),
) {
    if ports.is_empty() {
        return;
    }
    let use_map = ports.len() > INLINE_PORT_DEDUP_LIMIT
        || (0..ports.len()).any(|i| ports[i + 1..].iter().any(|q| q.id == ports[i].id));
    let mut totals = [0usize; 4];
    let mut has_dups = false;
    if use_map {
        scratch.clear();
        for port in ports {
            let is_auto = port.offset.is_none_or(|v| !v.is_finite());
            let side_idx = port_side_index(port.side);
            let slot = totals[side_idx];
            scratch
                .entry(&port.id)
                .and_modify(|(first, idx)| {
                    has_dups = true;
                    if is_auto
                        && first.side == port.side
                        && first.offset.is_none_or(|v| !v.is_finite())
                    {
                        *idx = slot;
                    }
                })
                .or_insert((port, slot));
            if is_auto {
                totals[side_idx] += 1;
            }
        }
    } else {
        for port in ports {
            if port.offset.is_none_or(|v| !v.is_finite()) {
                totals[port_side_index(port.side)] += 1;
            }
        }
    }
    if has_dups {
        for port in ports {
            if let Some(&(first, idx)) = scratch.get(&port.id) {
                let count = totals[port_side_index(first.side)];
                visit(port, port_anchor_from_slot(first.side, first.offset, idx, count, size));
            }
        }
        return;
    }
    let mut cursors = [0usize; 4];
    for port in ports {
        let is_auto = port.offset.is_none_or(|v| !v.is_finite());
        let side_idx = port_side_index(port.side);
        let idx = cursors[side_idx];
        if is_auto {
            cursors[side_idx] += 1;
        }
        visit(port, port_anchor_from_slot(port.side, port.offset, idx, totals[side_idx], size));
    }
}

/// Returns cubic Bézier control points `(c1, c2)` in world points connecting `from` (exiting
/// along `from_side`) to `to` (entering along `to_side`).
pub fn cubic_bezier_controls(
    from: [f32; 2],
    from_side: PortSide,
    to: [f32; 2],
    to_side: PortSide,
) -> ([f32; 2], [f32; 2]) {
    let finite = |p: [f32; 2]| {
        [if p[0].is_finite() { p[0] } else { 0.0 }, if p[1].is_finite() { p[1] } else { 0.0 }]
    };
    let from = finite(from);
    let to = finite(to);
    let dx = to[0] - from[0];
    let dy = to[1] - from[1];
    let dist = dx.hypot(dy);
    let handle = if dist.is_finite() { (dist * 0.45).clamp(32.0, 180.0) } else { 32.0 };
    let n1 = from_side.outward_normal();
    let n2 = to_side.outward_normal();
    let c1 = [from[0] + n1[0] * handle, from[1] + n1[1] * handle];
    let c2 = [to[0] + n2[0] * handle, to[1] + n2[1] * handle];
    (c1, c2)
}

/// Evaluates a cubic Bézier curve at parameter `t` in `0.0..=1.0`.
pub fn eval_cubic(p0: [f32; 2], c1: [f32; 2], c2: [f32; 2], p3: [f32; 2], t: f32) -> [f32; 2] {
    let u = 1.0 - t;
    let b0 = u * u * u;
    let b1 = 3.0 * u * u * t;
    let b2 = 3.0 * u * t * t;
    let b3 = t * t * t;
    [
        b0 * p0[0] + b1 * c1[0] + b2 * c2[0] + b3 * p3[0],
        b0 * p0[1] + b1 * c1[1] + b2 * c2[1] + b3 * p3[1],
    ]
}

fn step_edge_points_inline(
    from: [f32; 2],
    from_side: PortSide,
    to: [f32; 2],
    to_side: PortSide,
) -> ([[f32; 2]; 6], usize) {
    let stub = 20.0;
    let n1 = from_side.outward_normal();
    let n2 = to_side.outward_normal();
    let s1 = [from[0] + n1[0] * stub, from[1] + n1[1] * stub];
    let s2 = [to[0] + n2[0] * stub, to[1] + n2[1] * stub];
    let mid_x = (s1[0] + s2[0]) * 0.5;
    let mid_y = (s1[1] + s2[1]) * 0.5;
    let horizontal_from = matches!(from_side, PortSide::Left | PortSide::Right);
    let horizontal_to = matches!(to_side, PortSide::Left | PortSide::Right);
    if horizontal_from && horizontal_to {
        let going_forward = (to[0] - from[0]) * n1[0] >= stub * 2.0;
        if going_forward {
            ([from, [mid_x, from[1]], [mid_x, to[1]], to, [0.0, 0.0], [0.0, 0.0]], 4)
        } else {
            ([from, s1, [s1[0], mid_y], [s2[0], mid_y], s2, to], 6)
        }
    } else if !horizontal_from && !horizontal_to {
        let going_forward = (to[1] - from[1]) * n1[1] >= stub * 2.0;
        if going_forward {
            ([from, [from[0], mid_y], [to[0], mid_y], to, [0.0, 0.0], [0.0, 0.0]], 4)
        } else {
            ([from, s1, [mid_x, s1[1]], [mid_x, s2[1]], s2, to], 6)
        }
    } else if horizontal_from {
        ([from, s1, [s2[0], s1[1]], s2, to, [0.0, 0.0]], 5)
    } else {
        ([from, s1, [s1[0], s2[1]], s2, to, [0.0, 0.0]], 5)
    }
}

/// Computes orthogonal step polyline vertices in world points between `from` and `to`.
pub fn step_edge_points(
    from: [f32; 2],
    from_side: PortSide,
    to: [f32; 2],
    to_side: PortSide,
) -> Vec<[f32; 2]> {
    let (pts, len) = step_edge_points_inline(from, from_side, to, to_side);
    pts[..len].to_vec()
}

/// Builds a vector [`Path`] for an edge in world coordinates.
pub fn edge_path(
    style: EdgeStyle,
    from: [f32; 2],
    from_side: PortSide,
    to: [f32; 2],
    to_side: PortSide,
) -> Path {
    projected_edge_path(style, from, from_side, to, to_side, |p| p)
}

/// Replaces `path_buf`'s subpaths with a projected built-in edge curve while preserving its outer
/// `Vec<Subpath>` capacity across calls.
pub(super) fn fill_standard_edge_path(
    path_buf: &mut Path,
    style: EdgeStyle,
    from: [f32; 2],
    from_side: PortSide,
    to: [f32; 2],
    to_side: PortSide,
    project: impl Fn([f32; 2]) -> [f32; 2],
) {
    let mut path = std::mem::take(path_buf);
    path.subpaths.clear();
    path = match style {
        EdgeStyle::Bezier => {
            let (c1, c2) = cubic_bezier_controls(from, from_side, to, to_side);
            path.move_to(project(from)).cubic_to(project(c1), project(c2), project(to))
        }
        EdgeStyle::Straight => path.move_to(project(from)).line_to(project(to)),
        EdgeStyle::Step => {
            let (pts, len) = step_edge_points_inline(from, from_side, to, to_side);
            if let Some((&first, rest)) = pts[..len].split_first() {
                path = path.move_to(project(first));
                for &pt in rest {
                    path = path.line_to(project(pt));
                }
            }
            path
        }
    };
    *path_buf = path;
}

/// Builds a single owned polyline for a projected built-in edge without cloning points or
/// allocating a fresh outer `Path.subpaths` vector (reusing `path_buf` for cubic Béziers).
pub(super) fn build_projected_edge_points(
    path_buf: &mut Path,
    style: EdgeStyle,
    from: [f32; 2],
    from_side: PortSide,
    to: [f32; 2],
    to_side: PortSide,
    project: impl Fn([f32; 2]) -> [f32; 2],
) -> Vec<[f32; 2]> {
    match style {
        EdgeStyle::Straight => vec![project(from), project(to)],
        EdgeStyle::Step => {
            let (raw, len) = step_edge_points_inline(from, from_side, to, to_side);
            raw[..len].iter().copied().map(project).collect()
        }
        EdgeStyle::Bezier => {
            fill_standard_edge_path(path_buf, style, from, from_side, to, to_side, project);
            path_buf.subpaths.pop().map_or_else(Vec::new, |sub| sub.points)
        }
    }
}

/// Builds a vector [`Path`] whose control points / vertices are computed in world space and then
/// mapped through `project` so painted curves match [`distance_to_edge`] at every zoom scale.
pub(crate) fn projected_edge_path(
    style: EdgeStyle,
    from_world: [f32; 2],
    from_side: PortSide,
    to_world: [f32; 2],
    to_side: PortSide,
    project: impl Fn([f32; 2]) -> [f32; 2],
) -> Path {
    let mut path = Path::new();
    fill_standard_edge_path(&mut path, style, from_world, from_side, to_world, to_side, project);
    path
}

/// Computes the visual midpoint of an edge in world coordinates (for placing label badges).
pub fn edge_midpoint(
    style: EdgeStyle,
    from: [f32; 2],
    from_side: PortSide,
    to: [f32; 2],
    to_side: PortSide,
) -> [f32; 2] {
    match style {
        EdgeStyle::Bezier => {
            let (c1, c2) = cubic_bezier_controls(from, from_side, to, to_side);
            eval_cubic(from, c1, c2, to, 0.5)
        }
        EdgeStyle::Straight => [(from[0] + to[0]) * 0.5, (from[1] + to[1]) * 0.5],
        EdgeStyle::Step => {
            let (pts, len) = step_edge_points_inline(from, from_side, to, to_side);
            polyline_midpoint(&pts[..len])
        }
    }
}

fn polyline_midpoint(pts: &[[f32; 2]]) -> [f32; 2] {
    if pts.is_empty() {
        return [0.0, 0.0];
    }
    if pts.len() == 1 {
        return pts[0];
    }
    let total: f32 = pts.windows(2).map(|w| (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1])).sum();
    if total <= f32::EPSILON {
        return pts[0];
    }
    let half = total * 0.5;
    let mut walked = 0.0;
    for w in pts.windows(2) {
        let len = (w[1][0] - w[0][0]).hypot(w[1][1] - w[0][1]);
        if walked + len >= half && len > f32::EPSILON {
            let t = (half - walked) / len;
            return [w[0][0] + (w[1][0] - w[0][0]) * t, w[0][1] + (w[1][1] - w[0][1]) * t];
        }
        walked += len;
    }
    pts[pts.len() - 1]
}

/// Shortest Euclidean distance from `p` to line segment `a`–`b`.
pub fn distance_to_segment(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    if !p[0].is_finite()
        || !p[1].is_finite()
        || !a[0].is_finite()
        || !a[1].is_finite()
        || !b[0].is_finite()
        || !b[1].is_finite()
    {
        return f32::INFINITY;
    }
    let (px, py) = (f64::from(p[0]), f64::from(p[1]));
    let (ax, ay) = (f64::from(a[0]), f64::from(a[1]));
    let (bx, by) = (f64::from(b[0]), f64::from(b[1]));
    let abx = bx - ax;
    let aby = by - ay;
    let len_sq = abx * abx + aby * aby;
    if len_sq == 0.0 {
        return (px - ax).hypot(py - ay) as f32;
    }
    let t = (((px - ax) * abx + (py - ay) * aby) / len_sq).clamp(0.0, 1.0);
    let proj_x = ax + abx * t;
    let proj_y = ay + aby * t;
    (px - proj_x).hypot(py - proj_y) as f32
}

#[cfg(test)]
/// Extracts flattened `(points, closed)` subpaths from a [`Path`].
pub(crate) fn extract_path_subpaths(path: &Path) -> Vec<(Vec<[f32; 2]>, bool)> {
    path.subpaths
        .iter()
        .filter(|sub| sub.points.len() >= 2)
        .map(|sub| (sub.points.clone(), sub.closed))
        .collect()
}

/// Shortest Euclidean distance from `point` to any finite segment of a flattened [`Path`].
/// Returns `f32::INFINITY` when `path` has no finite segments.
pub fn distance_to_path(point: [f32; 2], path: &Path) -> f32 {
    let mut min_d = f32::INFINITY;
    for sub in &path.subpaths {
        let pts = &sub.points;
        if pts.len() < 2 {
            continue;
        }
        for w in pts.windows(2) {
            if w[0][0].is_finite()
                && w[0][1].is_finite()
                && w[1][0].is_finite()
                && w[1][1].is_finite()
            {
                min_d = min_d.min(distance_to_segment(point, w[0], w[1]));
            }
        }
        if sub.closed {
            let a = pts[pts.len() - 1];
            let b = pts[0];
            if a[0].is_finite() && a[1].is_finite() && b[0].is_finite() && b[1].is_finite() {
                min_d = min_d.min(distance_to_segment(point, a, b));
            }
        }
    }
    min_d
}

/// Visual arc-length midpoint of `path`, or the center of its bounding box when zero-length.
pub fn path_midpoint(path: &Path) -> Option<[f32; 2]> {
    let len = path.length();
    if len.is_finite() && len > 0.0 {
        path.sample_at(len * 0.5).map(|s| s.point)
    } else {
        path.bounds().map(|b| [b[0] + b[2] * 0.5, b[1] + b[3] * 0.5])
    }
}

/// Approximate shortest distance from world point `point` to a routed edge curve.
pub fn distance_to_edge(
    point: [f32; 2],
    style: EdgeStyle,
    from: [f32; 2],
    from_side: PortSide,
    to: [f32; 2],
    to_side: PortSide,
) -> f32 {
    match style {
        EdgeStyle::Straight => distance_to_segment(point, from, to),
        EdgeStyle::Step => {
            let (pts, len) = step_edge_points_inline(from, from_side, to, to_side);
            pts[..len]
                .windows(2)
                .map(|w| distance_to_segment(point, w[0], w[1]))
                .fold(f32::INFINITY, f32::min)
        }
        EdgeStyle::Bezier => {
            let (c1, c2) = cubic_bezier_controls(from, from_side, to, to_side);
            let mut min_d = f32::INFINITY;
            let mut prev = from;
            for i in 1..=HIT_TEST_SAMPLES {
                let t = i as f32 / HIT_TEST_SAMPLES as f32;
                let curr = eval_cubic(from, c1, c2, to, t);
                let d = distance_to_segment(point, prev, curr);
                if d < min_d {
                    min_d = d;
                }
                prev = curr;
            }
            min_d
        }
    }
}

/// Returns exact unpadded `[min_x, min_y, max_x, max_y]` extents across all flattened vertices in
/// `path` (avoiding `f32` `max - min` rounding in [`Path::bounds`]). Returns `None` when `path`
/// has zero vertices, and `Some([f32::NAN; 4])` if any vertex coordinate is non-finite so callers
/// retain the path conservatively.
pub(super) fn path_extents(path: &Path) -> Option<[f32; 4]> {
    let (mut min_x, mut min_y) = (f32::INFINITY, f32::INFINITY);
    let (mut max_x, mut max_y) = (f32::NEG_INFINITY, f32::NEG_INFINITY);
    let mut any = false;
    for sub in &path.subpaths {
        for &p in &sub.points {
            if !p[0].is_finite() || !p[1].is_finite() {
                return Some([f32::NAN; 4]);
            }
            min_x = min_x.min(p[0]);
            min_y = min_y.min(p[1]);
            max_x = max_x.max(p[0]);
            max_y = max_y.max(p[1]);
            any = true;
        }
    }
    any.then_some([min_x, min_y, max_x, max_y])
}

/// Computes unpadded conservative world-space extents `[min_x, min_y, max_x, max_y]` for an edge
/// curve without subtracting `max - min` (avoiding `f32` overflow on extreme endpoints).
pub(super) fn edge_extents(
    style: EdgeStyle,
    from: [f32; 2],
    from_side: PortSide,
    to: [f32; 2],
    to_side: PortSide,
) -> [f32; 4] {
    let mut min_x = from[0].min(to[0]);
    let mut min_y = from[1].min(to[1]);
    let mut max_x = from[0].max(to[0]);
    let mut max_y = from[1].max(to[1]);
    match style {
        EdgeStyle::Bezier => {
            let (c1, c2) = cubic_bezier_controls(from, from_side, to, to_side);
            for p in [c1, c2] {
                min_x = min_x.min(p[0]);
                min_y = min_y.min(p[1]);
                max_x = max_x.max(p[0]);
                max_y = max_y.max(p[1]);
            }
        }
        EdgeStyle::Step => {
            let (pts, len) = step_edge_points_inline(from, from_side, to, to_side);
            for &p in &pts[..len] {
                min_x = min_x.min(p[0]);
                min_y = min_y.min(p[1]);
                max_x = max_x.max(p[0]);
                max_y = max_y.max(p[1]);
            }
        }
        EdgeStyle::Straight => {}
    }
    [min_x, min_y, max_x, max_y]
}

/// Computes a conservative world-space bounding box `[x, y, w, h]` containing an edge curve.
pub(crate) fn edge_bounds(
    style: EdgeStyle,
    from: [f32; 2],
    from_side: PortSide,
    to: [f32; 2],
    to_side: PortSide,
    pad: f32,
) -> [f32; 4] {
    let [min_x, min_y, max_x, max_y] = edge_extents(style, from, from_side, to, to_side);
    [
        min_x - pad,
        min_y - pad,
        (max_x - min_x) + pad * 2.0,
        (max_y - min_y) + pad * 2.0,
    ]
}

/// Returns the opposite node side for a free-floating draft wire's entry tangent.
pub(crate) fn opposite_side(side: PortSide) -> PortSide {
    match side {
        PortSide::Left => PortSide::Right,
        PortSide::Right => PortSide::Left,
        PortSide::Top => PortSide::Bottom,
        PortSide::Bottom => PortSide::Top,
    }
}

/// Looks up a node and port spec by endpoint.
pub(crate) fn lookup_endpoint<'a>(
    nodes: &'a [GraphNode],
    ep: &PortEndpoint,
) -> Option<(&'a GraphNode, &'a PortSpec)> {
    let node = nodes.iter().find(|n| n.id == ep.node)?;
    let port = node.find_port(&ep.port)?;
    Some((node, port))
}

/// Computes a node's world position by walking parent-relative offsets with a cycle guard.
pub(crate) fn resolve_world_position(nodes: &[GraphNode], id: &GraphNodeId) -> Option<[f32; 2]> {
    let mut current = nodes.iter().find(|n| &n.id == id)?;
    let mut pos = current.position;
    let mut hops = 0usize;
    let limit = nodes.len();
    while let Some(parent_id) = &current.parent {
        if hops >= limit {
            break;
        }
        let Some(parent) = nodes.iter().find(|n| &n.id == parent_id) else {
            break;
        };
        pos[0] += parent.position[0];
        pos[1] += parent.position[1];
        current = parent;
        hops += 1;
    }
    Some(pos)
}

/// Returns `true` when `node_id` has any ancestor satisfying `predicate` (with cycle guard).
pub(crate) fn has_ancestor_in(
    nodes: &[GraphNode],
    node_id: &GraphNodeId,
    predicate: impl Fn(&GraphNodeId) -> bool,
) -> bool {
    let Some(mut current) = nodes.iter().find(|n| &n.id == node_id) else {
        return false;
    };
    let mut hops = 0usize;
    let limit = nodes.len();
    while let Some(parent_id) = &current.parent {
        if hops >= limit {
            return false;
        }
        if predicate(parent_id) {
            return true;
        }
        let Some(parent) = nodes.iter().find(|n| &n.id == parent_id) else {
            return false;
        };
        current = parent;
        hops += 1;
    }
    false
}

/// Like [`has_ancestor_in`], using a precomputed first-match SipHash node index map.
pub(super) fn has_ancestor_in_indexed(
    nodes: &[GraphNode],
    index: &HashMap<&GraphNodeId, usize>,
    node_id: &GraphNodeId,
    predicate: impl Fn(&GraphNodeId) -> bool,
) -> bool {
    let Some(&start) = index.get(node_id) else {
        return false;
    };
    let mut current = &nodes[start];
    let mut hops = 0usize;
    let limit = nodes.len();
    while let Some(parent_id) = &current.parent {
        if hops >= limit {
            return false;
        }
        if predicate(parent_id) {
            return true;
        }
        let Some(&parent_idx) = index.get(parent_id) else {
            return false;
        };
        current = &nodes[parent_idx];
        hops += 1;
    }
    false
}

/// Returns the parent-chain depth of `node_id` (`0` for root nodes), with a cycle guard.
pub(crate) fn ancestor_depth(nodes: &[GraphNode], node_id: &GraphNodeId) -> usize {
    let Some(mut current) = nodes.iter().find(|n| &n.id == node_id) else {
        return 0;
    };
    let mut depth = 0usize;
    let limit = nodes.len();
    while let Some(parent_id) = &current.parent {
        if depth >= limit {
            break;
        }
        let Some(parent) = nodes.iter().find(|n| &n.id == parent_id) else {
            break;
        };
        depth += 1;
        current = parent;
    }
    depth
}
