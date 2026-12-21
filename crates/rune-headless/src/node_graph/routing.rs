//! Built-in multigraph edge routing policy ([`EdgeRouting`]) for separating parallel and
//! reciprocal edges between unordered node pairs and routing exterior concentric self-loops.

use std::collections::HashMap;

use rune::Path;

use super::geometry::cubic_bezier_controls;
use super::types::{EdgeStyle, GraphEdge, GraphNodeId, PortSide};

/// Default perpendicular lane spacing in world points between adjacent parallel edges and
/// concentric self-loop rings.
pub const DEFAULT_PARALLEL_EDGE_SPACING: f32 = 22.0;

/// Default outward clearance in world points for the innermost exterior self-loop.
pub const DEFAULT_SELF_LOOP_RADIUS: f32 = 36.0;

/// Cubic Bézier handle multiplier so the midpoint (`t = 0.5`) achieves exact `1.0 * reach`.
const CUBIC_MIDPOINT_SCALE: f32 = 4.0 / 3.0;

/// Cubic Bézier handle fraction approximating a circular quarter-turn (`4 * (sqrt(2) - 1) / 3`).
const QUARTER_CIRCLE_KAPPA: f32 = 0.552_284_8;

/// Built-in routing policy controlling parallel/reciprocal lane separation and exterior
/// self-loops on [`NodeGraphState`](super::NodeGraphState).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EdgeRouting {
    parallel_separation: bool,
    self_loop_routing: bool,
    parallel_spacing: f32,
    self_loop_radius: f32,
}

impl Default for EdgeRouting {
    fn default() -> Self {
        Self::standard()
    }
}

impl EdgeRouting {
    /// Standard routing: disables both parallel lane separation and exterior self-loop routing.
    pub fn standard() -> Self {
        Self {
            parallel_separation: false,
            self_loop_routing: false,
            parallel_spacing: DEFAULT_PARALLEL_EDGE_SPACING,
            self_loop_radius: DEFAULT_SELF_LOOP_RADIUS,
        }
    }

    /// Multigraph routing: enables both unordered node-pair lane separation and exterior
    /// concentric self-loops with default spacing and radius.
    pub fn multigraph() -> Self {
        Self {
            parallel_separation: true,
            self_loop_routing: true,
            parallel_spacing: DEFAULT_PARALLEL_EDGE_SPACING,
            self_loop_radius: DEFAULT_SELF_LOOP_RADIUS,
        }
    }

    /// Enables or disables lane separation for parallel and reciprocal edges sharing two nodes.
    pub fn with_parallel_separation(mut self, enabled: bool) -> Self {
        self.parallel_separation = enabled;
        self
    }

    /// Enables or disables exterior concentric routing for same-node self-loop edges.
    pub fn with_self_loop_routing(mut self, enabled: bool) -> Self {
        self.self_loop_routing = enabled;
        self
    }

    /// Sets spacing in world points between adjacent parallel lanes and concentric self-loop rings
    /// when finite and strictly positive.
    pub fn with_parallel_spacing(mut self, spacing: f32) -> Self {
        if spacing.is_finite() && spacing > 0.0 {
            self.parallel_spacing = spacing;
        }
        self
    }

    /// Sets the innermost outward clearance in world points for exterior self-loops when finite
    /// and strictly positive.
    pub fn with_self_loop_radius(mut self, radius: f32) -> Self {
        if radius.is_finite() && radius > 0.0 {
            self.self_loop_radius = radius;
        }
        self
    }

    /// Whether parallel and reciprocal edges sharing an unordered node pair are separated.
    pub fn parallel_separation(&self) -> bool {
        self.parallel_separation
    }

    /// Whether same-node self-loops are routed strictly outside their node rectangle.
    pub fn self_loop_routing(&self) -> bool {
        self.self_loop_routing
    }

    /// Spacing in world points between adjacent parallel lanes and concentric self-loop rings.
    pub fn parallel_spacing(&self) -> f32 {
        self.parallel_spacing
    }

    /// Innermost outward clearance in world points for exterior self-loops.
    pub fn self_loop_radius(&self) -> f32 {
        self.self_loop_radius
    }

    /// Returns `true` when either parallel separation or self-loop routing is enabled.
    pub fn is_multigraph(&self) -> bool {
        self.parallel_separation || self.self_loop_routing
    }
}

/// Deterministic lane or concentric ring index assigned to an edge in `state.edges` order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EdgeSlot {
    Parallel { index: usize, count: usize },
    SelfLoop { index: usize },
}

fn unordered_pair<'a>(
    a: &'a GraphNodeId,
    b: &'a GraphNodeId,
) -> (&'a GraphNodeId, &'a GraphNodeId) {
    if a <= b { (a, b) } else { (b, a) }
}

/// Precomputes one [`EdgeSlot`] per edge in `edges` order, before hover/selection z-bucketing so
/// highlighting an edge never swaps lanes.
pub(crate) fn compute_edge_slots(edges: &[GraphEdge]) -> Vec<EdgeSlot> {
    match edges {
        [] => return Vec::new(),
        [edge] => {
            return vec![if edge.from.node == edge.to.node {
                EdgeSlot::SelfLoop { index: 0 }
            } else {
                EdgeSlot::Parallel { index: 0, count: 1 }
            }];
        }
        _ => {}
    }
    // Maps each unordered non-self-loop pair to `(seen, count)` using std SipHash.
    let mut pairs: HashMap<(&GraphNodeId, &GraphNodeId), (usize, usize)> =
        HashMap::with_capacity(edges.len());
    for edge in edges {
        if edge.from.node != edge.to.node {
            pairs.entry(unordered_pair(&edge.from.node, &edge.to.node)).or_insert((0, 0)).1 += 1;
        }
    }
    let mut loop_seen: HashMap<&GraphNodeId, usize> = HashMap::new();
    let mut slots = Vec::with_capacity(edges.len());
    for edge in edges {
        if edge.from.node == edge.to.node {
            let next = loop_seen.entry(&edge.from.node).or_insert(0);
            let index = *next;
            *next += 1;
            slots.push(EdgeSlot::SelfLoop { index });
        } else {
            let entry = pairs
                .entry(unordered_pair(&edge.from.node, &edge.to.node))
                .or_insert((0, 0));
            let index = entry.0;
            entry.0 += 1;
            slots.push(EdgeSlot::Parallel { index, count: entry.1 });
        }
    }
    slots
}

/// Computes the deterministic [`EdgeSlot`] for `target` without heap allocation, matching
/// [`compute_edge_slots`] for every edge present in `edges`.
pub(crate) fn slot_for_edge(edges: &[GraphEdge], target: &GraphEdge) -> EdgeSlot {
    if target.from.node == target.to.node {
        let mut index = 0usize;
        for edge in edges {
            if edge.from.node == edge.to.node && edge.from.node == target.from.node {
                if edge.id == target.id {
                    return EdgeSlot::SelfLoop { index };
                }
                index += 1;
            }
        }
        return EdgeSlot::SelfLoop { index };
    }
    let key = unordered_pair(&target.from.node, &target.to.node);
    let mut count = 0usize;
    let mut found = None;
    for edge in edges {
        if edge.from.node != edge.to.node && unordered_pair(&edge.from.node, &edge.to.node) == key {
            if found.is_none() && edge.id == target.id {
                found = Some(count);
            }
            count += 1;
        }
    }
    match found {
        Some(index) => EdgeSlot::Parallel { index, count },
        None => EdgeSlot::Parallel { index: count, count: count + 1 },
    }
}

/// Computes a built-in multigraph world-space [`Path`] for `edge`, or `None` to fall back to the
/// standard [`edge_path`](super::geometry::edge_path) (including solo edges and center lanes).
#[allow(clippy::too_many_arguments)]
pub(crate) fn routed_multigraph_path(
    routing: EdgeRouting,
    edge: &GraphEdge,
    slot: EdgeSlot,
    from: [f32; 2],
    from_side: PortSide,
    from_rect: [f32; 4],
    to: [f32; 2],
    to_side: PortSide,
    to_rect: [f32; 4],
) -> Option<Path> {
    match slot {
        EdgeSlot::Parallel { index, count } => {
            if !routing.parallel_separation || count < 2 {
                return None;
            }
            let lane = index as f32 - (count - 1) as f32 * 0.5;
            let dist = lane * routing.parallel_spacing;
            if dist.abs() <= f32::EPSILON {
                return None;
            }
            let max_dist = (count - 1) as f32 * 0.5 * routing.parallel_spacing;
            let (min_rect, max_rect) =
                if edge.from.node <= edge.to.node { (from_rect, to_rect) } else { (to_rect, from_rect) };
            let normal = canonical_pair_normal(min_rect, max_rect);
            Some(parallel_edge_path(
                edge.style,
                from,
                from_side,
                to,
                to_side,
                normal,
                dist,
                max_dist,
                routing.parallel_spacing,
            ))
        }
        EdgeSlot::SelfLoop { index } => {
            if !routing.self_loop_routing {
                return None;
            }
            let reach = routing.self_loop_radius + index as f32 * routing.parallel_spacing;
            Some(self_loop_path(
                edge.style,
                from,
                from_side,
                to,
                to_side,
                from_rect,
                reach,
                routing.parallel_spacing,
                index,
            ))
        }
    }
}

fn canonical_pair_normal(min_rect: [f32; 4], max_rect: [f32; 4]) -> [f32; 2] {
    let c_min = [min_rect[0] + min_rect[2] * 0.5, min_rect[1] + min_rect[3] * 0.5];
    let c_max = [max_rect[0] + max_rect[2] * 0.5, max_rect[1] + max_rect[3] * 0.5];
    let dx = c_max[0] - c_min[0];
    let dy = c_max[1] - c_min[1];
    let len = dx.hypot(dy);
    if len.is_finite() && len > 1e-4 { [-dy / len, dx / len] } else { [0.0, 1.0] }
}

fn polyline_path(pts: &[[f32; 2]]) -> Path {
    let mut path = Path::new();
    if let Some((&first, rest)) = pts.split_first() {
        path = path.move_to(first);
        for &pt in rest {
            path = path.line_to(pt);
        }
    }
    path
}

fn add2(a: [f32; 2], b: [f32; 2]) -> [f32; 2] {
    [a[0] + b[0], a[1] + b[1]]
}

fn scale2(v: [f32; 2], s: f32) -> [f32; 2] {
    [v[0] * s, v[1] * s]
}

fn parallel_edge_path(
    style: EdgeStyle,
    from: [f32; 2],
    from_side: PortSide,
    to: [f32; 2],
    to_side: PortSide,
    normal: [f32; 2],
    dist: f32,
    max_dist: f32,
    spacing: f32,
) -> Path {
    match style {
        EdgeStyle::Bezier => {
            let (c1, c2) = cubic_bezier_controls(from, from_side, to, to_side);
            let shift = scale2(normal, dist * CUBIC_MIDPOINT_SCALE);
            Path::new().move_to(from).cubic_to(add2(c1, shift), add2(c2, shift), to)
        }
        EdgeStyle::Straight => {
            let mid = [(from[0] + to[0]) * 0.5, (from[1] + to[1]) * 0.5];
            let ctrl = add2(mid, scale2(normal, dist * 2.0));
            Path::new().move_to(from).quad_to(ctrl, to)
        }
        EdgeStyle::Step => {
            parallel_step_path(from, from_side, to, to_side, normal, dist, max_dist, spacing)
        }
    }
}

/// Ensures opposite-facing 6-point bypass stubs keep at least `min_span` separation along the
/// primary axis so narrow gaps (such as `a + stub == b - stub`) never collapse onto one line.
fn bypass_stubs(
    a: f32,
    b: f32,
    na: f32,
    nb: f32,
    stub: f32,
    min_span: f32,
    forward: bool,
) -> (f32, f32) {
    let s1 = a + na * stub;
    let s2 = b + nb * stub;
    let span = (s2 - s1).abs();
    if span >= min_span {
        return (s1, s2);
    }
    let extra = (min_span - span) * 0.5;
    if forward {
        let shrunk = stub - extra;
        if shrunk >= 4.0 {
            (a + na * shrunk, b + nb * shrunk)
        } else {
            let crossed = stub + (span + min_span) * 0.5;
            (a + na * crossed, b + nb * crossed)
        }
    } else {
        (a + na * (stub + extra), b + nb * (stub + extra))
    }
}

fn parallel_step_path(
    from: [f32; 2],
    from_side: PortSide,
    to: [f32; 2],
    to_side: PortSide,
    normal: [f32; 2],
    dist: f32,
    max_dist: f32,
    spacing: f32,
) -> Path {
    let stub = 20.0_f32;
    let min_span = spacing.max(stub);
    let n1 = from_side.outward_normal();
    let n2 = to_side.outward_normal();
    let s1 = add2(from, scale2(n1, stub));
    let s2 = add2(to, scale2(n2, stub));
    let shift_x = dist * if normal[0].abs() > 1e-4 { normal[0].signum() } else { 1.0 };
    let shift_y = dist * if normal[1].abs() > 1e-4 { normal[1].signum() } else { 1.0 };
    let horiz_from = matches!(from_side, PortSide::Left | PortSide::Right);
    let horiz_to = matches!(to_side, PortSide::Left | PortSide::Right);
    if horiz_from && horiz_to {
        let forward = (to[0] - from[0]) * n1[0] >= stub * 2.0 && from_side != to_side;
        let collinear = (from[1] - to[1]).abs() <= spacing;
        if from_side == to_side && !collinear {
            let outer = if n1[0] > 0.0 { s1[0].max(s2[0]) } else { s1[0].min(s2[0]) };
            let lane_x = outer + n1[0] * (dist + max_dist);
            polyline_path(&[from, [lane_x, from[1]], [lane_x, to[1]], to])
        } else if forward && !collinear && max_dist * 2.0 + 1.0 <= (s2[0] - s1[0]).abs() {
            let mid_x = (s1[0] + s2[0]) * 0.5 + shift_x;
            polyline_path(&[from, [mid_x, from[1]], [mid_x, to[1]], to])
        } else {
            let (bx1, bx2) = if from_side == to_side {
                if (s2[0] - s1[0]).abs() >= 1.0 {
                    (s1[0], s2[0])
                } else {
                    (s1[0], s2[0] + n1[0] * spacing)
                }
            } else {
                bypass_stubs(from[0], to[0], n1[0], n2[0], stub, min_span, forward)
            };
            let lane_y = (s1[1] + s2[1]) * 0.5 + shift_y;
            polyline_path(&[from, [bx1, from[1]], [bx1, lane_y], [bx2, lane_y], [bx2, to[1]], to])
        }
    } else if !horiz_from && !horiz_to {
        let forward = (to[1] - from[1]) * n1[1] >= stub * 2.0 && from_side != to_side;
        let collinear = (from[0] - to[0]).abs() <= spacing;
        if from_side == to_side && !collinear {
            let outer = if n1[1] > 0.0 { s1[1].max(s2[1]) } else { s1[1].min(s2[1]) };
            let lane_y = outer + n1[1] * (dist + max_dist);
            polyline_path(&[from, [from[0], lane_y], [to[0], lane_y], to])
        } else if forward && !collinear && max_dist * 2.0 + 1.0 <= (s2[1] - s1[1]).abs() {
            let mid_y = (s1[1] + s2[1]) * 0.5 + shift_y;
            polyline_path(&[from, [from[0], mid_y], [to[0], mid_y], to])
        } else {
            let (by1, by2) = if from_side == to_side {
                if (s2[1] - s1[1]).abs() >= 1.0 {
                    (s1[1], s2[1])
                } else {
                    (s1[1], s2[1] + n1[1] * spacing)
                }
            } else {
                bypass_stubs(from[1], to[1], n1[1], n2[1], stub, min_span, forward)
            };
            let lane_x = (s1[0] + s2[0]) * 0.5 + shift_x;
            polyline_path(&[from, [from[0], by1], [lane_x, by1], [lane_x, by2], [to[0], by2], to])
        }
    } else if horiz_from {
        let lane_y = s1[1] + shift_y;
        polyline_path(&[from, s1, [s1[0], lane_y], [s2[0], lane_y], s2, to])
    } else {
        let lane_x = s1[0] + shift_x;
        polyline_path(&[from, s1, [lane_x, s1[1]], [lane_x, s2[1]], s2, to])
    }
}

fn self_loop_path(
    style: EdgeStyle,
    from: [f32; 2],
    from_side: PortSide,
    to: [f32; 2],
    to_side: PortSide,
    rect: [f32; 4],
    reach: f32,
    spacing: f32,
    loop_idx: usize,
) -> Path {
    let n1 = from_side.outward_normal();
    let n2 = to_side.outward_normal();
    if from_side == to_side {
        let out = scale2(n1, reach);
        let tangent = [-n1[1], n1[0]];
        let span = (to[0] - from[0]) * tangent[0] + (to[1] - from[1]) * tangent[1];
        let dir = if span < -1e-4 { -1.0 } else { 1.0 };
        if style == EdgeStyle::Step {
            let base = spacing.max(16.0);
            let min_half = base * 0.5 + loop_idx as f32 * (base * 0.25);
            if span.abs() >= min_half * 2.0 {
                return polyline_path(&[from, add2(from, out), add2(to, out), to]);
            }
            let t = scale2(tangent, dir);
            let mid = [(from[0] + to[0]) * 0.5, (from[1] + to[1]) * 0.5];
            let sh = (reach * 0.3).clamp(0.5_f32.min(reach * 0.5), (reach * 0.5).min(12.0));
            let sh_vec = scale2(n1, sh);
            let side_a = scale2(t, -min_half);
            let side_b = scale2(t, min_half);
            return polyline_path(&[
                from,
                add2(from, sh_vec),
                add2(add2(mid, sh_vec), side_a),
                add2(add2(mid, out), side_a),
                add2(add2(mid, out), side_b),
                add2(add2(mid, sh_vec), side_b),
                add2(to, sh_vec),
                to,
            ]);
        }
        let flare = (reach * 0.35 - span.abs() * 0.25).max(0.0) * dir;
        let lift = scale2(n1, reach * CUBIC_MIDPOINT_SCALE);
        let c1 = add2(add2(from, lift), scale2(tangent, -flare));
        let c2 = add2(add2(to, lift), scale2(tangent, flare));
        return Path::new().move_to(from).cubic_to(c1, c2, to);
    }

    let (nx, ny) = (rect[0], rect[1]);
    let (nw, nh) = (rect[2].max(0.0), rect[3].max(0.0));
    let (left, right, top, bottom) = (nx, nx + nw, ny, ny + nh);
    let opposite = (n1[0] + n2[0]).abs() <= 0.5 && (n1[1] + n2[1]).abs() <= 0.5;
    if !opposite {
        let p1 = add2(from, scale2(n1, reach));
        let p2 = add2(to, scale2(n2, reach));
        let horiz_from = matches!(from_side, PortSide::Left | PortSide::Right);
        if style == EdgeStyle::Step {
            let corner = if horiz_from { [p1[0], p2[1]] } else { [p2[0], p1[1]] };
            return polyline_path(&[from, p1, corner, p2, to]);
        }
        let corner_v = [
            if matches!(from_side, PortSide::Left) || matches!(to_side, PortSide::Left) {
                left
            } else {
                right
            },
            if matches!(from_side, PortSide::Top) || matches!(to_side, PortSide::Top) {
                top
            } else {
                bottom
            },
        ];
        let q1 = add2(corner_v, scale2(n1, reach));
        let q2 = add2(corner_v, scale2(n2, reach));
        let d1 = ((corner_v[0] - from[0]) * n2[0] + (corner_v[1] - from[1]) * n2[1]).max(0.0);
        let d2 = ((corner_v[0] - to[0]) * n1[0] + (corner_v[1] - to[1]) * n1[1]).max(0.0);
        let r1 = reach.min(d1);
        let r2 = reach.min(d2);
        let mut path = Path::new().move_to(from);
        if d1 > 1e-3 {
            let turn1 = add2(p1, scale2(n2, r1));
            path = path.cubic_to(
                add2(from, scale2(n1, reach * QUARTER_CIRCLE_KAPPA)),
                add2(p1, scale2(n2, r1 * (1.0 - QUARTER_CIRCLE_KAPPA))),
                turn1,
            );
            if d1 > r1 + 1e-3 {
                path = path.line_to(q1);
            }
        } else {
            path = path.line_to(q1);
        }
        path = path.cubic_to(
            add2(q1, scale2(n2, reach * QUARTER_CIRCLE_KAPPA)),
            add2(q2, scale2(n1, reach * QUARTER_CIRCLE_KAPPA)),
            q2,
        );
        if d2 > 1e-3 {
            let turn2 = add2(p2, scale2(n1, r2));
            if d2 > r2 + 1e-3 {
                path = path.line_to(turn2);
            }
            path.cubic_to(
                add2(p2, scale2(n1, r2 * (1.0 - QUARTER_CIRCLE_KAPPA))),
                add2(to, scale2(n2, reach * QUARTER_CIRCLE_KAPPA)),
                to,
            )
        } else {
            path.line_to(to)
        }
    } else {
        let horizontal = matches!(from_side, PortSide::Left | PortSide::Right);
        let flank = if horizontal {
            if (from[1] + to[1]) * 0.5 <= ny + nh * 0.5 { top - reach } else { bottom + reach }
        } else if (from[0] + to[0]) * 0.5 <= nx + nw * 0.5 {
            left - reach
        } else {
            right + reach
        };
        if style == EdgeStyle::Step {
            let p1 = add2(from, scale2(n1, reach));
            let p2 = add2(to, scale2(n2, reach));
            return if horizontal {
                polyline_path(&[from, p1, [p1[0], flank], [p2[0], flank], p2, to])
            } else {
                polyline_path(&[from, p1, [flank, p1[1]], [flank, p2[1]], p2, to])
            };
        }
        let f1 = if horizontal { [from[0], flank] } else { [flank, from[1]] };
        let f2 = if horizontal { [to[0], flank] } else { [flank, to[1]] };
        let cap1 = scale2(n1, reach * CUBIC_MIDPOINT_SCALE);
        let cap2 = scale2(n2, reach * CUBIC_MIDPOINT_SCALE);
        Path::new()
            .move_to(from)
            .cubic_to(add2(from, cap1), add2(f1, cap1), f1)
            .line_to(f2)
            .cubic_to(add2(f2, cap2), add2(to, cap2), to)
    }
}
