//! Built-in multigraph edge routing policy ([`EdgeRouting`]) for separating parallel and
//! reciprocal edges between unordered node pairs and routing exterior concentric self-loops.

use rune::Path;

use super::geometry::cubic_bezier_controls;
use super::scratch::EMPTY_SLOT;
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

/// Precomputes one [`EdgeSlot`] per edge in `endpoints` order into pooled `slots`, before
/// hover/selection z-bucketing so highlighting an edge never swaps lanes.
///
/// Sorts canonical `(min(u, v), max(u, v), edge_idx)` tuples in place (zero hashing, zero
/// HashDoS surface, zero warm-frame allocation). Distinct `edge_idx` values preserve original
/// edge order inside every parallel and self-loop run; entries with `EMPTY_SLOT` are skipped
/// because dangling edges cannot share a pair with any edge whose endpoints both exist.
pub(super) fn compute_edge_slots_into(
    endpoints: &[(usize, usize)],
    keys: &mut Vec<(usize, usize, usize)>,
    slots: &mut Vec<EdgeSlot>,
) {
    slots.clear();
    keys.clear();
    match endpoints {
        [] => {}
        &[(u, v)] => {
            slots.push(if u != EMPTY_SLOT && u == v {
                EdgeSlot::SelfLoop { index: 0 }
            } else {
                EdgeSlot::Parallel { index: 0, count: 1 }
            });
        }
        _ => {
            slots.resize(endpoints.len(), EdgeSlot::Parallel { index: 0, count: 1 });
            for (edge_idx, &(u, v)) in endpoints.iter().enumerate() {
                if u == EMPTY_SLOT || v == EMPTY_SLOT {
                    continue;
                }
                let (lo, hi) = if u <= v { (u, v) } else { (v, u) };
                keys.push((lo, hi, edge_idx));
            }
            keys.sort_unstable();
            let mut run_start = 0usize;
            while run_start < keys.len() {
                let (lo, hi, _) = keys[run_start];
                let mut run_end = run_start + 1;
                while run_end < keys.len() && keys[run_end].0 == lo && keys[run_end].1 == hi {
                    run_end += 1;
                }
                let count = run_end - run_start;
                if lo == hi {
                    for (rank, &(_, _, edge_idx)) in keys[run_start..run_end].iter().enumerate() {
                        slots[edge_idx] = EdgeSlot::SelfLoop { index: rank };
                    }
                } else {
                    for (rank, &(_, _, edge_idx)) in keys[run_start..run_end].iter().enumerate() {
                        slots[edge_idx] = EdgeSlot::Parallel { index: rank, count };
                    }
                }
                run_start = run_end;
            }
        }
    }
}

/// Conservative world-space AABB result from [`routed_multigraph_bounds`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum MultigraphBounds {
    /// Policy falls back to the standard [`edge_path`](super::geometry::edge_path).
    Standard,
    /// Finite AABB `[min_x, min_y, width, height]` covering every route control point and vertex.
    Conservative([f32; 4]),
    /// Non-finite or overflowing coordinate encountered; caller must not cull early.
    Unknown,
}

trait RouteSink {
    fn move_to(&mut self, p: [f32; 2]);
    fn line_to(&mut self, p: [f32; 2]);
    fn quad_to(&mut self, c: [f32; 2], p: [f32; 2]);
    fn cubic_to(&mut self, c1: [f32; 2], c2: [f32; 2], p: [f32; 2]);
    fn polyline(&mut self, pts: &[[f32; 2]]) {
        if let Some((&first, rest)) = pts.split_first() {
            self.move_to(first);
            for &pt in rest {
                self.line_to(pt);
            }
        }
    }
}

struct PathSink(Path);

impl RouteSink for PathSink {
    fn move_to(&mut self, p: [f32; 2]) { self.0 = std::mem::take(&mut self.0).move_to(p); }
    fn line_to(&mut self, p: [f32; 2]) { self.0 = std::mem::take(&mut self.0).line_to(p); }
    fn quad_to(&mut self, c: [f32; 2], p: [f32; 2]) {
        self.0 = std::mem::take(&mut self.0).quad_to(c, p);
    }
    fn cubic_to(&mut self, c1: [f32; 2], c2: [f32; 2], p: [f32; 2]) {
        self.0 = std::mem::take(&mut self.0).cubic_to(c1, c2, p);
    }
}

struct BoundsSink {
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    any: bool,
    non_finite: bool,
}

impl BoundsSink {
    fn new() -> Self {
        Self {
            min_x: f32::INFINITY,
            min_y: f32::INFINITY,
            max_x: f32::NEG_INFINITY,
            max_y: f32::NEG_INFINITY,
            any: false,
            non_finite: false,
        }
    }

    fn include(&mut self, p: [f32; 2]) {
        if !p[0].is_finite() || !p[1].is_finite() {
            self.non_finite = true;
            return;
        }
        self.min_x = self.min_x.min(p[0]);
        self.min_y = self.min_y.min(p[1]);
        self.max_x = self.max_x.max(p[0]);
        self.max_y = self.max_y.max(p[1]);
        self.any = true;
    }

    fn finish(self) -> MultigraphBounds {
        if self.non_finite || !self.any {
            return MultigraphBounds::Unknown;
        }
        let w = self.max_x - self.min_x;
        let h = self.max_y - self.min_y;
        if w.is_finite() && h.is_finite() && (self.min_x + w).is_finite() && (self.min_y + h).is_finite() {
            MultigraphBounds::Conservative([self.min_x, self.min_y, w, h])
        } else {
            MultigraphBounds::Unknown
        }
    }
}

impl RouteSink for BoundsSink {
    fn move_to(&mut self, p: [f32; 2]) { self.include(p); }
    fn line_to(&mut self, p: [f32; 2]) { self.include(p); }
    fn quad_to(&mut self, c: [f32; 2], p: [f32; 2]) { self.include(c); self.include(p); }
    fn cubic_to(&mut self, c1: [f32; 2], c2: [f32; 2], p: [f32; 2]) {
        self.include(c1);
        self.include(c2);
        self.include(p);
    }
}

/// Computes the deterministic [`EdgeSlot`] for `target` without heap allocation, matching
/// [`compute_edge_slots_into`] for every edge whose endpoints exist in the node index.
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

/// Returns `true` only when `raw` (inflated by `edge_pad` plus `f32` rounding slack) is provably
/// disjoint from `vis`. Any non-finite value, negative extent, or extreme coordinate returns
/// `false` so callers run exact path construction and intersection checks.
pub(super) fn multigraph_bounds_outside_vis(raw: [f32; 4], edge_pad: f32, vis: [f32; 4]) -> bool {
    if !edge_pad.is_finite()
        || edge_pad < 0.0
        || raw[2] < 0.0
        || raw[3] < 0.0
        || vis[2] < 0.0
        || vis[3] < 0.0
        || !raw.into_iter().all(f32::is_finite)
        || !vis.into_iter().all(f32::is_finite)
    {
        return false;
    }
    let (rx0, ry0, rw, rh) = (raw[0] - edge_pad, raw[1] - edge_pad, raw[2] + edge_pad * 2.0, raw[3] + edge_pad * 2.0);
    if !(rx0.is_finite() && ry0.is_finite() && rw.is_finite() && rh.is_finite()
        && (rx0 + rw).is_finite() && (ry0 + rh).is_finite()
        && (vis[0] + vis[2]).is_finite() && (vis[1] + vis[3]).is_finite())
    {
        return false;
    }
    let (x0, y0, w, h) = (f64::from(raw[0]), f64::from(raw[1]), f64::from(raw[2]), f64::from(raw[3]));
    let max_coord = x0.abs().max(y0.abs()).max((x0 + w).abs()).max((y0 + h).abs()).max(f64::from(edge_pad));
    if max_coord > 1e30 {
        return false;
    }
    // ~84 f32 ULPs + 1e-3 floor absorbs curve-flattening and f32 bounds-inflation rounding.
    let pad = f64::from(edge_pad) + max_coord * 1e-5 + 1e-3;
    let (bx0, by0) = (f64::from(vis[0]), f64::from(vis[1]));
    x0 + w + pad < bx0 || x0 - pad > bx0 + f64::from(vis[2])
        || y0 + h + pad < by0 || y0 - pad > by0 + f64::from(vis[3])
}

/// Computes a conservative world-space AABB for a built-in multigraph route without allocating a
/// [`Path`]. Shares [`dispatch_multigraph_route`] with [`routed_multigraph_path`] as the single
/// source of truth and returns [`MultigraphBounds::Unknown`] on any non-finite or overflowing
/// coordinate so callers never falsely cull.
#[allow(clippy::too_many_arguments)]
pub(super) fn routed_multigraph_bounds(
    routing: EdgeRouting,
    edge: &GraphEdge,
    slot: EdgeSlot,
    from: [f32; 2],
    from_side: PortSide,
    from_rect: [f32; 4],
    to: [f32; 2],
    to_side: PortSide,
    to_rect: [f32; 4],
) -> MultigraphBounds {
    if !from[0].is_finite()
        || !from[1].is_finite()
        || !to[0].is_finite()
        || !to[1].is_finite()
        || !from_rect.into_iter().all(f32::is_finite)
        || !to_rect.into_iter().all(f32::is_finite)
    {
        return MultigraphBounds::Unknown;
    }
    let mut sink = BoundsSink::new();
    if dispatch_multigraph_route(
        routing, edge, slot, from, from_side, from_rect, to, to_side, to_rect, &mut sink,
    ) {
        sink.finish()
    } else {
        MultigraphBounds::Standard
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
    let mut sink = PathSink(Path::new());
    dispatch_multigraph_route(
        routing, edge, slot, from, from_side, from_rect, to, to_side, to_rect, &mut sink,
    )
    .then_some(sink.0)
}

#[allow(clippy::too_many_arguments)]
fn dispatch_multigraph_route(
    routing: EdgeRouting,
    edge: &GraphEdge,
    slot: EdgeSlot,
    from: [f32; 2],
    from_side: PortSide,
    from_rect: [f32; 4],
    to: [f32; 2],
    to_side: PortSide,
    to_rect: [f32; 4],
    sink: &mut impl RouteSink,
) -> bool {
    match slot {
        EdgeSlot::Parallel { index, count } => {
            if !routing.parallel_separation || count < 2 {
                return false;
            }
            let lane = index as f32 - (count - 1) as f32 * 0.5;
            let dist = lane * routing.parallel_spacing;
            if dist.abs() <= f32::EPSILON {
                return false;
            }
            let max_dist = (count - 1) as f32 * 0.5 * routing.parallel_spacing;
            let (min_rect, max_rect) =
                if edge.from.node <= edge.to.node { (from_rect, to_rect) } else { (to_rect, from_rect) };
            let normal = canonical_pair_normal(min_rect, max_rect);
            parallel_edge_path(
                edge.style, from, from_side, to, to_side, normal, dist, max_dist,
                routing.parallel_spacing, sink,
            );
            true
        }
        EdgeSlot::SelfLoop { index } => {
            if !routing.self_loop_routing {
                return false;
            }
            let reach = routing.self_loop_radius + index as f32 * routing.parallel_spacing;
            self_loop_path(
                edge.style, from, from_side, to, to_side, from_rect, reach,
                routing.parallel_spacing, index, sink,
            );
            true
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
    sink: &mut impl RouteSink,
) {
    match style {
        EdgeStyle::Bezier => {
            let (c1, c2) = cubic_bezier_controls(from, from_side, to, to_side);
            let shift = scale2(normal, dist * CUBIC_MIDPOINT_SCALE);
            sink.move_to(from);
            sink.cubic_to(add2(c1, shift), add2(c2, shift), to);
        }
        EdgeStyle::Straight => {
            let mid = [(from[0] + to[0]) * 0.5, (from[1] + to[1]) * 0.5];
            let ctrl = add2(mid, scale2(normal, dist * 2.0));
            sink.move_to(from);
            sink.quad_to(ctrl, to);
        }
        EdgeStyle::Step => {
            parallel_step_path(from, from_side, to, to_side, normal, dist, max_dist, spacing, sink);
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
    sink: &mut impl RouteSink,
) {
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
            sink.polyline(&[from, [lane_x, from[1]], [lane_x, to[1]], to])
        } else if forward && !collinear && max_dist * 2.0 + 1.0 <= (s2[0] - s1[0]).abs() {
            let mid_x = (s1[0] + s2[0]) * 0.5 + shift_x;
            sink.polyline(&[from, [mid_x, from[1]], [mid_x, to[1]], to])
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
            sink.polyline(&[from, [bx1, from[1]], [bx1, lane_y], [bx2, lane_y], [bx2, to[1]], to])
        }
    } else if !horiz_from && !horiz_to {
        let forward = (to[1] - from[1]) * n1[1] >= stub * 2.0 && from_side != to_side;
        let collinear = (from[0] - to[0]).abs() <= spacing;
        if from_side == to_side && !collinear {
            let outer = if n1[1] > 0.0 { s1[1].max(s2[1]) } else { s1[1].min(s2[1]) };
            let lane_y = outer + n1[1] * (dist + max_dist);
            sink.polyline(&[from, [from[0], lane_y], [to[0], lane_y], to])
        } else if forward && !collinear && max_dist * 2.0 + 1.0 <= (s2[1] - s1[1]).abs() {
            let mid_y = (s1[1] + s2[1]) * 0.5 + shift_y;
            sink.polyline(&[from, [from[0], mid_y], [to[0], mid_y], to])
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
            sink.polyline(&[from, [from[0], by1], [lane_x, by1], [lane_x, by2], [to[0], by2], to])
        }
    } else if horiz_from {
        let lane_y = s1[1] + shift_y;
        sink.polyline(&[from, s1, [s1[0], lane_y], [s2[0], lane_y], s2, to])
    } else {
        let lane_x = s1[0] + shift_x;
        sink.polyline(&[from, s1, [lane_x, s1[1]], [lane_x, s2[1]], s2, to])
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
    sink: &mut impl RouteSink,
) {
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
                sink.polyline(&[from, add2(from, out), add2(to, out), to]);
                return;
            }
            let t = scale2(tangent, dir);
            let mid = [(from[0] + to[0]) * 0.5, (from[1] + to[1]) * 0.5];
            let sh = (reach * 0.3).clamp(0.5_f32.min(reach * 0.5), (reach * 0.5).min(12.0));
            let sh_vec = scale2(n1, sh);
            let side_a = scale2(t, -min_half);
            let side_b = scale2(t, min_half);
            sink.polyline(&[
                from,
                add2(from, sh_vec),
                add2(add2(mid, sh_vec), side_a),
                add2(add2(mid, out), side_a),
                add2(add2(mid, out), side_b),
                add2(add2(mid, sh_vec), side_b),
                add2(to, sh_vec),
                to,
            ]);
            return;
        }
        let flare = (reach * 0.35 - span.abs() * 0.25).max(0.0) * dir;
        let lift = scale2(n1, reach * CUBIC_MIDPOINT_SCALE);
        let c1 = add2(add2(from, lift), scale2(tangent, -flare));
        let c2 = add2(add2(to, lift), scale2(tangent, flare));
        sink.move_to(from);
        sink.cubic_to(c1, c2, to);
        return;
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
            sink.polyline(&[from, p1, corner, p2, to]);
            return;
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
        sink.move_to(from);
        if d1 > 1e-3 {
            let turn1 = add2(p1, scale2(n2, r1));
            sink.cubic_to(
                add2(from, scale2(n1, reach * QUARTER_CIRCLE_KAPPA)),
                add2(p1, scale2(n2, r1 * (1.0 - QUARTER_CIRCLE_KAPPA))),
                turn1,
            );
            if d1 > r1 + 1e-3 {
                sink.line_to(q1);
            }
        } else {
            sink.line_to(q1);
        }
        sink.cubic_to(
            add2(q1, scale2(n2, reach * QUARTER_CIRCLE_KAPPA)),
            add2(q2, scale2(n1, reach * QUARTER_CIRCLE_KAPPA)),
            q2,
        );
        if d2 > 1e-3 {
            let turn2 = add2(p2, scale2(n1, r2));
            if d2 > r2 + 1e-3 {
                sink.line_to(turn2);
            }
            sink.cubic_to(
                add2(p2, scale2(n1, r2 * (1.0 - QUARTER_CIRCLE_KAPPA))),
                add2(to, scale2(n2, reach * QUARTER_CIRCLE_KAPPA)),
                to,
            );
        } else {
            sink.line_to(to);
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
            if horizontal {
                sink.polyline(&[from, p1, [p1[0], flank], [p2[0], flank], p2, to]);
            } else {
                sink.polyline(&[from, p1, [flank, p1[1]], [flank, p2[1]], p2, to]);
            }
            return;
        }
        let f1 = if horizontal { [from[0], flank] } else { [flank, from[1]] };
        let f2 = if horizontal { [to[0], flank] } else { [flank, to[1]] };
        let cap1 = scale2(n1, reach * CUBIC_MIDPOINT_SCALE);
        let cap2 = scale2(n2, reach * CUBIC_MIDPOINT_SCALE);
        sink.move_to(from);
        sink.cubic_to(add2(from, cap1), add2(f1, cap1), f1);
        sink.line_to(f2);
        sink.cubic_to(add2(f2, cap2), add2(to, cap2), to);
    }
}
