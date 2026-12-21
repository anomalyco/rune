//! Edge routes for layered diagrams. Each edge leaves and enters its nodes straight along the
//! rank axis, takes one direct S-curve or rank-aligned bypass lane when clear (or the fewest of
//! the layout's bend points with monotone Hermite slopes), and places arrowheads along the end
//! tangents. Labels sit on the curve when it runs straight through them, or align with a port.
//!
//! Everything here works in the layout's own axes (ranks run down `y`); callers map points to
//! the screen with [`Ctx::screen`].

mod curve;
mod lanes;

use std::cell::RefCell;
use std::collections::HashMap;

use super::draw::{ClusterChains, NodeShape, boundary, outline, outline_with_radius};
use super::fan::{FanEnd, departure, spread};
use super::grid::{Grid, QuerySpan, overlaps};
use super::layered::{LoopSide, Placed};
use curve::{along, anchor_slopes, curve_with_slopes, samples_ok, seg_dist};
use crate::canvas::contains_polygon as inside;

/// Clearance between an edge and nodes it passes.
const NODE_GAP: f32 = 5.0;
/// Clearance between an edge and the box of a subgraph it passes.
const CLUSTER_GAP: f32 = 2.0;
/// Clearance between a moved label and anything else.
const LABEL_GAP: f32 = 2.0;
/// The least distance between two edges' ends on the same side of a node: an arrowhead's width
/// and a little air, so heads arriving together sit side by side instead of on one point.
pub(super) const PORT_GAP: f32 = 14.0;
/// Candidate-entry count above which [`Ctx::clear_segment`] probes a multi-cell grid per sample.
const STREAM_THRESHOLD: usize = 32;

/// The drawing an edge routes through.
pub(crate) struct Ctx<'a> {
    pub placed: &'a Placed,
    /// Screen sizes and shapes per node, then per subgraph an edge stops on ([`Ctx::cluster_ends`]).
    pub sizes: Vec<[f32; 2]>,
    pub shapes: Vec<NodeShape>,
    /// Label box sizes per edge, in layout axes.
    pub labels: Vec<Option<[f32; 2]>>,
    /// The layout's `x` is the screen's `y`.
    pub across: bool,
    /// Edge ends per edge, `(from, to)` as the source wrote them.
    pub ends: Vec<(usize, usize)>,
    /// Centres in layout axes, in the order of `sizes`.
    centers: Vec<[f32; 2]>,
    /// Node and cluster-stop outlines in layout axes, stored flat in CSR layout.
    outlines: Outlines,
    /// Port offsets `[start, end]` per edge, across the rank axis, for ends moved apart from
    /// others on the same side of a node ([`Ctx::fanned`]).
    slots: Vec<[Option<f32>; 2]>,
    /// Flat CSR offsets and entries for the subgraphs each of `sizes` sits in, innermost last
    /// ([`Ctx::homes`]); an edge keeps out of every other subgraph's box.
    home_off: Vec<usize>,
    home_items: Vec<usize>,
    /// The subgraph each of `sizes` past the nodes is.
    stops: Vec<usize>,
    /// Whether edge `i` shares its unordered endpoints with another edge.
    twins: Vec<bool>,
    /// Padded node AABBs (`0..real`, expanded by `NODE_GAP`) and their spatial index.
    node_boxes: Vec<[f32; 4]>,
    node_grid: Grid,
    /// Precomputed `(owner_edge_or_max, rect)` for edge labels and subgraph titles, plus spatial index.
    label_rects: Vec<(usize, [f32; 4])>,
    label_grid: Grid,
    /// Non-empty cluster boxes `(cluster_idx, padded_rect)` (expanded by `CLUSTER_GAP`) and index.
    cluster_rects: Vec<(usize, [f32; 4])>,
    cluster_grid: Grid,
    /// Anchors and label computed during [`Ctx::fanned`] for edges whose slots stayed unfanned.
    cached_flip: bool,
    cached: Vec<Option<CachedRoute>>,
    /// Reusable obstacle-query scratch buffers for [`Ctx::clear_segment`].
    scratch: RefCell<QueryScratch>,
}

type CachedRoute = (Vec<[f32; 2]>, Option<[f32; 2]>);

/// Flat CSR storage for node and cluster-stop outlines in layout axes.
///
/// Implements [`std::ops::Index`] so the child module `lanes` keeps reading `self.outlines[v]`
/// directly as `&[[f32; 2]]`.
struct Outlines {
    off: Vec<usize>,
    pts: Vec<[f32; 2]>,
}

impl Outlines {
    fn with_capacity(rows: usize) -> Self {
        if rows == 0 {
            return Self { off: Vec::new(), pts: Vec::new() };
        }
        let mut off = Vec::with_capacity(rows + 1);
        off.push(0);
        Self { off, pts: Vec::with_capacity(rows * 4) }
    }

    fn push(&mut self, pts: &[[f32; 2]], across: bool) {
        if self.off.is_empty() {
            self.off.push(0);
        }
        if across {
            self.pts.extend(pts.iter().map(|&p| [p[1], p[0]]));
        } else {
            self.pts.extend_from_slice(pts);
        }
        self.off.push(self.pts.len());
    }
}

impl std::ops::Index<usize> for Outlines {
    type Output = [[f32; 2]];

    #[inline]
    fn index(&self, i: usize) -> &Self::Output {
        &self.pts[self.off[i]..self.off[i + 1]]
    }
}

/// Scratch buffers reused across [`Ctx::clear_segment`] probes within one routing pass.
#[derive(Default)]
struct QueryScratch {
    nodes: Vec<usize>,
    boxes: Vec<[f32; 4]>,
    foreign: Vec<[f32; 4]>,
    label_seen: Vec<u32>,
    cluster_seen: Vec<u32>,
    stamp: u32,
}

impl QueryScratch {
    fn begin(&mut self, label_len: usize, cluster_len: usize) -> u32 {
        self.nodes.clear();
        self.boxes.clear();
        self.foreign.clear();
        if self.label_seen.len() < label_len {
            self.label_seen.resize(label_len, 0);
        }
        if self.cluster_seen.len() < cluster_len {
            self.cluster_seen.resize(cluster_len, 0);
        }
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.label_seen.fill(0);
            self.cluster_seen.fill(0);
            self.stamp = 1;
        }
        self.stamp
    }
}

/// An edge drawn: its curve and the tips and directions of its heads, in screen points.
pub(crate) struct Route {
    pub curve: Vec<[f32; 2]>,
    pub tip_start: [f32; 2],
    pub tip_end: [f32; 2],
    /// Unit directions the heads point, out of the curve.
    pub dir_start: [f32; 2],
    pub dir_end: [f32; 2],
    pub label: Option<[f32; 2]>,
}

impl<'a> Ctx<'a> {
    pub(crate) fn new(placed: &'a Placed, sizes: &[[f32; 2]], shapes: Vec<NodeShape>, labels: Vec<Option<[f32; 2]>>, across: bool, ends: Vec<(usize, usize)>, rect_radius: f32) -> Self {
        let swap = |p: [f32; 2]| if across { [p[1], p[0]] } else { p };
        let mut outlines = Outlines::with_capacity(sizes.len());
        for v in 0..sizes.len() {
            let pts = outline_with_radius(shapes[v], swap(placed.centers[v]), sizes[v], rect_radius);
            outlines.push(&pts, across);
        }
        let centers = placed.centers.clone();
        let twins = compute_twins(&ends);
        let node_boxes: Vec<[f32; 4]> = (0..sizes.len())
            .map(|v| {
                let (c, s) = (centers[v], swap(sizes[v]));
                [c[0] - s[0] / 2.0 - NODE_GAP, c[1] - s[1] / 2.0 - NODE_GAP, c[0] + s[0] / 2.0 + NODE_GAP, c[1] + s[1] / 2.0 + NODE_GAP]
            })
            .collect();
        let node_grid = Grid::new(&node_boxes);
        let label_rects: Vec<(usize, [f32; 4])> = (0..labels.len())
            .filter_map(|j| {
                let (at, s) = (placed.labels[j]?, labels[j]?);
                Some((j, [at[0] - s[0] / 2.0, at[1] - s[1] / 2.0, at[0] + s[0] / 2.0, at[1] + s[1] / 2.0]))
            })
            .collect();
        let label_grid = Grid::new_mapped(&label_rects, |x| x.1);
        let cluster_rects: Vec<(usize, [f32; 4])> = placed
            .clusters
            .iter()
            .enumerate()
            .filter(|(_, b)| **b != [0.0; 4])
            .map(|(c, b)| (c, [b[0] - CLUSTER_GAP, b[1] - CLUSTER_GAP, b[2] + CLUSTER_GAP, b[3] + CLUSTER_GAP]))
            .collect();
        let cluster_grid = Grid::new_mapped(&cluster_rects, |x| x.1);
        Ctx {
            placed, sizes: sizes.to_vec(), shapes, labels, across, ends, centers, outlines,
            slots: Vec::new(), home_off: Vec::new(), home_items: Vec::new(), stops: Vec::new(), twins,
            node_boxes, node_grid, label_rects, label_grid, cluster_rects, cluster_grid,
            cached_flip: false, cached: Vec::new(), scratch: RefCell::default(),
        }
    }

    /// The subgraphs each node sits in, innermost last, given each node's innermost cluster and
    /// `chains` (each subgraph's chain from the outermost). Call after [`Ctx::cluster_ends`]: a
    /// subgraph an edge stops on is its end's home.
    pub(crate) fn homes(mut self, node_clusters: &[Option<usize>], chains: &ClusterChains) -> Self {
        self.home_off.clear();
        self.home_items.clear();
        let rows = node_clusters.len() + self.stops.len();
        if rows == 0 || chains.is_empty() {
            return self;
        }
        let total: usize = node_clusters.iter().flatten().chain(&self.stops).map(|&c| chains.of(c).len()).sum();
        if total == 0 {
            return self;
        }
        self.home_off.reserve(rows + 1);
        self.home_items.reserve(total);
        self.home_off.push(0);
        for &c in node_clusters {
            if let Some(c) = c {
                self.home_items.extend_from_slice(chains.of(c));
            }
            self.home_off.push(self.home_items.len());
        }
        for &c in &self.stops {
            self.home_items.extend_from_slice(chains.of(c));
            self.home_off.push(self.home_items.len());
        }
        self
    }

    /// Node or cluster-stop `i`'s outline in layout axes.
    fn outline(&self, i: usize) -> &[[f32; 2]] {
        &self.outlines[i]
    }

    /// The subgraphs enclosing node or cluster-stop `i`, innermost last.
    fn home(&self, i: usize) -> &[usize] {
        &self.home_items[self.home_off[i]..self.home_off[i + 1]]
    }

    /// Whether node or cluster-stop `v` sits inside cluster `c`.
    fn in_home(&self, v: usize, c: usize) -> bool {
        v < self.home_off.len().saturating_sub(1) && self.home(v).contains(&c)
    }

    /// Stops edge ends on subgraph borders, `[start, end]` per edge: each subgraph named joins as
    /// a box the edge meets the way it meets a node, and that nodes keep clear of.
    pub(crate) fn cluster_ends(mut self, on: &[[Option<usize>; 2]]) -> Self {
        let mut cluster_node = Vec::new();
        for (i, ends) in on.iter().enumerate().take(self.ends.len()) {
            for (k, c) in ends.iter().enumerate() {
                let Some(b) = c.and_then(|c| self.placed.clusters.get(c).copied().filter(|b| *b != [0.0; 4]).map(|b| (c, b))) else { continue };
                if cluster_node.is_empty() {
                    cluster_node.resize(self.placed.clusters.len(), usize::MAX);
                }
                if cluster_node[b.0] == usize::MAX {
                    let [x0, y0, x1, y1] = b.1;
                    let (c, size) = ([(x0 + x1) / 2.0, (y0 + y1) / 2.0], self.screen([x1 - x0, y1 - y0]));
                    let shape = NodeShape::Rect;
                    let pts = outline(shape, self.screen(c), size);
                    self.outlines.push(&pts, self.across);
                    self.centers.push(c);
                    self.sizes.push(size);
                    self.shapes.push(shape);
                    cluster_node[b.0] = self.sizes.len() - 1;
                    self.stops.push(b.0);
                }
                let v = cluster_node[b.0];
                if k == 0 {
                    self.ends[i].0 = v;
                } else {
                    self.ends[i].1 = v;
                }
            }
        }
        if !cluster_node.is_empty() {
            self.twins = compute_twins(&self.ends);
        }
        self
    }

    /// Keeps edges and labels off subgraph titles, given as screen rects.
    pub(crate) fn titles(mut self, titles: impl IntoIterator<Item = [f32; 4]>) -> Self {
        self.label_rects.retain(|&(j, _)| j != usize::MAX);
        let (before, across) = (self.label_rects.len(), self.across);
        self.label_rects.extend(titles.into_iter().map(|r| (usize::MAX, if across { [r[1], r[0], r[3], r[2]] } else { r })));
        if self.label_rects.len() > before {
            self.label_grid = Grid::new_mapped(&self.label_rects, |x| x.1);
        }
        self
    }

    /// Fans out edge ends that would meet a node at the same point: ends on one side of a node
    /// closer than [`PORT_GAP`] spread apart, in the order of where the edges come from, so they
    /// don't cross. Call last: it routes every edge once to find where each would meet its nodes.
    pub(crate) fn fanned(mut self, flip: bool) -> Self {
        let count = self.ends.len();
        let mut natural = vec![[0.0f32; 2]; count];
        let mut sides = vec![[0i8; 2]; count];
        let mut cached: Vec<Option<CachedRoute>> = vec![None; count];
        self.slots = vec![[None; 2]; count];
        // Second pass re-orders a face if fanning one end forced an edge onto a different bypass
        // lane, keeping pass-0 natural ports as run anchors so groups do not drift.
        for pass in 0..2 {
            let mut ends: Vec<FanEnd> = Vec::with_capacity(count * 2);
            for (i, slot) in cached.iter_mut().enumerate() {
                let (from, to) = self.ends[i];
                if from == to || self.placed.paths.get(i).is_none_or(|p| p.len() < 2) {
                    continue;
                }
                let (anchors, _) = slot.get_or_insert_with(|| self.route_anchors(i, flip));
                let n = anchors.len();
                if pass == 0 {
                    // `dir_start` in layout axes is `[0, -s0]`, `dir_end` is `[0, s1]`.
                    let side = |dy: f32| if dy > 0.0 { -1 } else { 1 };
                    let s0 = (anchors[1][1] - anchors[0][1]).signum();
                    let s1 = (anchors[n - 1][1] - anchors[n - 2][1]).signum();
                    sides[i] = [side(-s0), side(s1)];
                    natural[i] = [anchors[0][0], anchors[n - 1][0]];
                }
                ends.push((from, sides[i][0], natural[i][0], departure(anchors, true), i, 0));
                ends.push((to, sides[i][1], natural[i][1], departure(anchors, false), i, 1));
            }
            crate::sort::small_sort_unstable_by(&mut ends, |p, q| (p.0, p.1).cmp(&(q.0, q.1)).then(p.2.total_cmp(&q.2)).is_lt());
            let mut changed = false;
            for group in ends.chunk_by(|p, q| (p.0, p.1) == (q.0, q.1)) {
                let (c, reach) = (self.centers[group[0].0][0], self.fan_reach(group[0].0));
                for (x, &(_, _, nat, _, i, k)) in spread(group, c, reach).into_iter().zip(group) {
                    let prev = self.slots[i][k].unwrap_or(nat);
                    let moved = (x - prev).abs() > 0.5;
                    if group.len() > 1 || (x - nat).abs() > 0.5 {
                        self.slots[i][k] = Some(x);
                    }
                    if moved {
                        cached[i] = None;
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
        self.cached_flip = flip;
        self.cached = cached;
        self
    }

    fn slot(&self, i: usize) -> [Option<f32>; 2] {
        self.slots.get(i).copied().unwrap_or_default()
    }

    /// A layout point on the screen (and back: the map is its own inverse).
    pub(crate) fn screen(&self, p: [f32; 2]) -> [f32; 2] {
        if self.across { [p[1], p[0]] } else { p }
    }

    fn size(&self, v: usize) -> [f32; 2] {
        self.screen(self.sizes[v])
    }

    fn flat_side(&self, v: usize) -> bool {
        match self.shapes[v] {
            NodeShape::Cylinder | NodeShape::LinedCylinder => !self.across,
            s => s.flat(),
        }
    }

    /// How far along `v`'s side its shape stays flat/usable for ports.
    fn shape_reach(&self, v: usize) -> f32 {
        let half = self.size(v)[0] / 2.0;
        match self.shapes[v] {
            _ if self.flat_side(v) => (half - 10.0).max(half * 0.5),
            // Their flat top and bottom, short of the round or slanted ends.
            NodeShape::Stadium if !self.across => (half - self.size(v)[1] / 2.0 - 2.0).max(half * 0.4),
            NodeShape::Hexagon if !self.across => (half - self.size(v)[1] / 4.0 - 6.0).max(half * 0.4),
            NodeShape::Diamond | NodeShape::Hexagon => half * 0.6,
            _ => half * 0.45,
        }
    }

    /// Where a single edge may touch node `v`: within this far of its centre across the rank
    /// axis. In `LR`/`RL` layouts, regular nodes keep single arrows vertically centred on their
    /// left/right sides instead of sliding into corners; multi-edge sides spread via [`Ctx::fan_reach`].
    fn port_reach(&self, v: usize) -> f32 {
        if self.across && v < self.sizes.len() - self.stops.len() { 0.0 } else { self.shape_reach(v) }
    }

    /// How far from its centre fanned ends may spread across `v`: on a flat side, nearly to its corners.
    fn fan_reach(&self, v: usize) -> f32 {
        let reach = self.shape_reach(v);
        if self.flat_side(v) { reach.max(self.size(v)[0] / 2.0 - 6.0) } else { reach }
    }

    /// The point on `v`'s outline straight along the rank axis from `x`, on the side `s` points to.
    fn port(&self, v: usize, x: f32, s: f32) -> [f32; 2] {
        let c = self.centers[v][0];
        self.port_within(v, x.clamp(c - self.port_reach(v), c + self.port_reach(v)), s)
    }

    /// [`Ctx::port`], with `x` as far out as a fanned end may go.
    fn port_within(&self, v: usize, x: f32, s: f32) -> [f32; 2] {
        let c = self.centers[v];
        let x = x.clamp(c[0] - self.fan_reach(v), c[0] + self.fan_reach(v));
        let poly = self.outline(v);
        let mut best: Option<f32> = None;
        for i in 0..poly.len() {
            let (a, b) = (poly[i], poly[(i + 1) % poly.len()]);
            if (a[0] - x) * (b[0] - x) > 0.0 || (a[0] - b[0]).abs() < 1e-4 {
                continue;
            }
            let y = a[1] + (b[1] - a[1]) * (x - a[0]) / (b[0] - a[0]);
            if best.is_none_or(|y0| (y - y0) * s > 0.0) {
                best = Some(y);
            }
        }
        match best {
            Some(y) if (y - c[1]) * s >= 0.0 => [x, y],
            _ => {
                let t = boundary(self.shapes[v], self.screen(c), self.sizes[v], self.screen([x, c[1] + s * 1e4]));
                self.screen(t)
            }
        }
    }

    /// Outermost coordinate on node `v`'s screen-space outline on `side` at screen coordinate
    /// `cross` (`y` for `Left`/`Right`, `x` for `Top`/`Bottom`), falling back to its bounding-box
    /// edge if no segment crosses.
    pub(crate) fn outline_at(&self, v: usize, side: LoopSide, cross: f32) -> f32 {
        let (out_ax, cross_ax, sign) = match side {
            LoopSide::Right => (0, 1, 1.0),
            LoopSide::Left => (0, 1, -1.0),
            LoopSide::Bottom => (1, 0, 1.0),
            LoopSide::Top => (1, 0, -1.0),
        };
        let poly = self.outline(v);
        let mut best: Option<f32> = None;
        for i in 0..poly.len() {
            let a = self.screen(poly[i]);
            let b = self.screen(poly[(i + 1) % poly.len()]);
            if (a[cross_ax] - cross) * (b[cross_ax] - cross) > 0.0 || (a[cross_ax] - b[cross_ax]).abs() < 1e-4 {
                continue;
            }
            let val = a[out_ax] + (b[out_ax] - a[out_ax]) * (cross - a[cross_ax]) / (b[cross_ax] - a[cross_ax]);
            if best.is_none_or(|prev| (val - prev) * sign > 0.0) {
                best = Some(val);
            }
        }
        best.unwrap_or_else(|| self.screen(self.centers[v])[out_ax] + sign * self.sizes[v][out_ax] / 2.0)
    }

    /// Whether `p` keeps `gap` away from node `v`.
    fn clear_of(&self, v: usize, p: [f32; 2], gap: f32) -> bool {
        let (c, s) = (self.centers[v], self.size(v));
        if (p[0] - c[0]).abs() > s[0] / 2.0 + gap || (p[1] - c[1]).abs() > s[1] / 2.0 + gap {
            return true;
        }
        let poly = self.outline(v);
        !inside(poly, p) && (0..poly.len()).all(|i| seg_dist(p, poly[i], poly[(i + 1) % poly.len()]) > gap)
    }

    /// Whether the cubic from `a` to `b` (with endpoint slopes `m0`, `m1`) stays clear of every
    /// node but `ends`, other labels, and foreign clusters.
    fn clear_segment(&self, edge: usize, a: [f32; 2], b: [f32; 2], m0: f32, m1: f32, ends: (usize, usize)) -> bool {
        const EMPTY_NODES: &[usize] = &[];
        const EMPTY_RECTS: &[[f32; 4]] = &[];
        // Every point on a monotone Hermite / zero-slope cubic lies within the convex hull of its
        // control points, which is bounded by the segment's AABB.
        let q = [a[0].min(b[0]) - 1e-3, a[1].min(b[1]) - 1e-3, a[0].max(b[0]) + 1e-3, a[1].max(b[1]) + 1e-3];
        let node_span = self.node_grid.query_span(q);
        let label_span = self.label_grid.query_span(q);
        let cluster_span = self.cluster_grid.query_span(q);
        if node_span.entries == 0 && label_span.entries == 0 && cluster_span.entries == 0 {
            return true;
        }
        let q_finite = q[0].is_finite() && q[1].is_finite() && q[2].is_finite() && q[3].is_finite();
        let stream = |span: QuerySpan| q_finite && span.cells > 4 && span.entries > STREAM_THRESHOLD;
        let (stream_nodes, stream_labels, stream_clusters) = (stream(node_span), stream(label_span), stream(cluster_span));
        let (need_nodes, need_labels, need_clusters) = (
            !stream_nodes && node_span.entries > 0,
            !stream_labels && label_span.entries > 0,
            !stream_clusters && cluster_span.entries > 0,
        );
        let (from, to) = self.ends[edge];
        let mut scratch_guard = if need_nodes || need_labels || need_clusters { Some(self.scratch.borrow_mut()) } else { None };
        if let Some(scratch) = scratch_guard.as_deref_mut() {
            let stamp = scratch.begin(
                if need_labels { self.label_rects.len() } else { 0 },
                if need_clusters { self.cluster_rects.len() } else { 0 },
            );
            let QueryScratch { nodes, boxes, foreign, label_seen, cluster_seen, .. } = scratch;
            if need_nodes {
                self.node_grid.query(q, |v| {
                    if v != ends.0 && v != ends.1 && overlaps(self.node_boxes[v], q) {
                        nodes.push(v);
                    }
                });
                if nodes.len() > 1 {
                    crate::sort::sort_usize(nodes);
                    nodes.dedup();
                }
            }
            // `boxes` and `foreign` are private scratch read only via `.is_empty()` and `.all(...)`
            // below, so skipping repeat multi-cell hits by entry `idx` preserves the exact boolean
            // result (including when distinct entries share identical coords) without an O(k^2) scan.
            if need_labels {
                self.label_grid.query(q, |idx| {
                    if label_seen[idx] == stamp {
                        return;
                    }
                    label_seen[idx] = stamp;
                    let (j, r) = self.label_rects[idx];
                    if j != edge && overlaps(r, q) {
                        boxes.push(r);
                    }
                });
            }
            if need_clusters {
                self.cluster_grid.query(q, |idx| {
                    if cluster_seen[idx] == stamp {
                        return;
                    }
                    cluster_seen[idx] = stamp;
                    let (c, r) = self.cluster_rects[idx];
                    if overlaps(r, q) && !self.in_home(from, c) && !self.in_home(to, c) {
                        foreign.push(r);
                    }
                });
            }
        }
        let (nodes, boxes, foreign) = match scratch_guard.as_deref() {
            Some(s) => (s.nodes.as_slice(), s.boxes.as_slice(), s.foreign.as_slice()),
            None => (EMPTY_NODES, EMPTY_RECTS, EMPTY_RECTS),
        };
        // Skip per-sample streaming on grids whose covered cells contain no entry overlapping `q`.
        let stream_nodes = stream_nodes
            && self.node_grid.query_any(q, |v| v != ends.0 && v != ends.1 && overlaps(self.node_boxes[v], q));
        let stream_labels = stream_labels && self.label_grid.query_any(q, |idx| {
            let (j, r) = self.label_rects[idx];
            j != edge && overlaps(r, q)
        });
        let stream_clusters = stream_clusters && self.cluster_grid.query_any(q, |idx| {
            let (c, r) = self.cluster_rects[idx];
            overlaps(r, q) && !self.in_home(from, c) && !self.in_home(to, c)
        });
        if !stream_nodes && !stream_labels && !stream_clusters && nodes.is_empty() && boxes.is_empty() && foreign.is_empty() {
            return true;
        }
        let node_max = self.node_grid.max_abs();
        let hits_rect = |p: [f32; 2], r: [f32; 4]| !(p[0] < r[0] || p[0] > r[2] || p[1] < r[1] || p[1] > r[3]);
        samples_ok(a, b, m0, m1, |p| {
            let p_finite = p[0].is_finite() && p[1].is_finite();
            let nodes_ok = if stream_nodes {
                let pq = if p_finite {
                    // Pad by a few ULPs of the active scale so `|p - c| <= s/2 + NODE_GAP`
                    // rounding never straddles a cell boundary outside `node_boxes[v]`.
                    let eps = node_max.max(p[0].abs()).max(p[1].abs()).max(1.0) * (8.0 * f32::EPSILON) + 1e-3;
                    [p[0] - eps, p[1] - eps, p[0] + eps, p[1] + eps]
                } else {
                    q
                };
                !self.node_grid.query_any(pq, |v| {
                    v != ends.0 && v != ends.1 && overlaps(self.node_boxes[v], q) && !self.clear_of(v, p, NODE_GAP)
                })
            } else {
                nodes.iter().all(|&v| self.clear_of(v, p, NODE_GAP))
            };
            if !nodes_ok {
                return false;
            }
            let pt = if p_finite { [p[0], p[1], p[0], p[1]] } else { q };
            let labels_ok = if stream_labels {
                !self.label_grid.query_any(pt, |idx| {
                    let (j, r) = self.label_rects[idx];
                    j != edge && hits_rect(p, r) && overlaps(r, q)
                })
            } else {
                boxes.iter().all(|&r| !hits_rect(p, r))
            };
            if !labels_ok {
                return false;
            }
            if stream_clusters {
                !self.cluster_grid.query_any(pt, |idx| {
                    let (c, r) = self.cluster_rects[idx];
                    hits_rect(p, r) && overlaps(r, q) && !self.in_home(from, c) && !self.in_home(to, c)
                })
            } else {
                foreign.iter().all(|&r| !hits_rect(p, r))
            }
        })
    }

    fn clear(&self, edge: usize, a: [f32; 2], b: [f32; 2], ends: (usize, usize)) -> bool {
        self.clear_segment(edge, a, b, 0.0, 0.0, ends)
    }

    /// Flattens `anchors` with monotone Hermite slopes, falling back to zero slope at any interior
    /// bend whose smoothed segment would clip a node, label, or foreign cluster.
    fn curve_for(&self, edge: usize, anchors: &[[f32; 2]]) -> Vec<[f32; 2]> {
        let mut slopes = anchor_slopes(anchors);
        let ends = self.ends[edge];
        for k in 0..anchors.len().saturating_sub(1) {
            if (slopes[k] != 0.0 || slopes[k + 1] != 0.0)
                && !self.clear_segment(edge, anchors[k], anchors[k + 1], slopes[k], slopes[k + 1], ends)
            {
                slopes[k] = 0.0;
                slopes[k + 1] = 0.0;
            }
        }
        curve_with_slopes(anchors, &slopes)
    }

    /// Edge `i`'s route, with its heads' insets `[start, end]` taken off the line.
    pub(crate) fn route(&self, i: usize, flip: bool, insets: [f32; 2]) -> Route {
        let (mut anchors, at) = if flip == self.cached_flip
            && let Some(Some((a, l))) = self.cached.get(i)
        {
            (a.clone(), *l)
        } else {
            self.route_anchors(i, flip)
        };
        let n = anchors.len();
        let (s0, s1) = ((anchors[1][1] - anchors[0][1]).signum(), (anchors[n - 1][1] - anchors[n - 2][1]).signum());
        let (tip_start, tip_end) = (anchors[0], anchors[n - 1]);
        let room = |a: [f32; 2], b: [f32; 2], inset: f32| (b[1] - a[1]).abs() > inset + 4.0;
        if room(anchors[0], anchors[1], insets[0]) {
            anchors[0][1] += s0 * insets[0];
        }
        if room(anchors[n - 2], anchors[n - 1], insets[1]) {
            anchors[n - 1][1] -= s1 * insets[1];
        }
        Route {
            curve: self.curve_for(i, &anchors).into_iter().map(|p| self.screen(p)).collect(),
            tip_start: self.screen(tip_start),
            tip_end: self.screen(tip_end),
            dir_start: self.screen([0.0, -s0]),
            dir_end: self.screen([0.0, s1]),
            label: at.map(|p| self.screen(p)),
        }
    }

    fn route_anchors(&self, i: usize, flip: bool) -> (Vec<[f32; 2]>, Option<[f32; 2]>) {
        let mut path = self.placed.paths[i].clone();
        if flip {
            path.reverse();
        }
        let label = self.placed.labels[i];
        // Edges between the same two nodes keep the layout's separate tracks.
        let twin = self.twins[i];
        let label_at = label.and_then(|l| path.iter().position(|&p| p == l));
        let mut anchors = self.anchors(i, &path, twin, None);
        let mut at = label;
        if let (Some(l), Some(size), false) = (label, self.labels[i], twin) {
            // The label sits on the line where it crosses the label's rank, if the line runs
            // straight through it there; a slanted line would jog across the gap.
            let line = self.curve_for(i, &anchors);
            let upright = |p: &[f32; 2]| match (along(&line, p[1] - size[1] / 2.0), along(&line, p[1] + size[1] / 2.0)) {
                (Some(a), Some(b)) => (a - b).abs() < 1.0,
                _ => false,
            };
            let on = along(&line, l[1]).map(|x| [x, l[1]]);
            match on.filter(|p| upright(p) && self.label_fits(i, *p, size)) {
                Some(p) => at = Some(p),
                None => {
                    anchors = self.anchors(i, &path, false, label_at);
                    // The line meets the label square on: into its near side, out of its far one.
                    if let Some(k) = anchors.iter().position(|&p| p == l).filter(|&k| k > 0 && k + 1 < anchors.len()) {
                        let (prev, next) = (anchors[k - 1], anchors[k + 1]);
                        let s = (next[1] - prev[1]).signum();
                        let h = size[1] / 2.0 * s;
                        let ends = self.ends[i];
                        let overshoot = l[0] < prev[0].min(next[0]) - 0.5 || l[0] > prev[0].max(next[0]) + 0.5;
                        let fits_at = |x: f32| {
                            (l[1] - h - prev[1]) * s > 4.0
                                && (next[1] - (l[1] + h)) * s > 4.0
                                && self.label_fits(i, [x, l[1]], size)
                                && self.clear(i, prev, [x, l[1] - h], ends)
                                && self.clear(i, [x, l[1] + h], next, ends)
                        };
                        let lx = [next[0], prev[0]]
                            .into_iter()
                            .find(|&x| ((l[0] - x).abs() <= 8.0 || overshoot) && fits_at(x))
                            .unwrap_or(l[0]);
                        at = Some([lx, l[1]]);
                        anchors.splice(k..=k, [[lx, l[1] - h], [lx, l[1] + h]]);
                    }
                }
            }
        }
        (anchors, at)
    }

    /// Ports on both nodes, then the cleanest clear route: one direct S-curve when open, one
    /// rank-aligned bypass lane when a single channel clears what's in between, or the fewest of
    /// `path`'s bend points (`all` keeps every one, and `at` one in particular).
    fn anchors(&self, i: usize, path: &[[f32; 2]], all: bool, at: Option<usize>) -> Vec<[f32; 2]> {
        let keep = |k: usize| all || Some(k) == at;
        let (from, to) = self.ends[i];
        let n = path.len();
        let ends = (from, to);
        let s0 = (path[1][1] - path[0][1]).signum();
        let s1 = (path[n - 1][1] - path[n - 2][1]).signum();
        if !all
            && at.is_none()
            && let Some(pair) = self.direct(i, path, s0, s1)
        {
            return pair.to_vec();
        }
        let slot = self.slot(i);
        let end_port = |v: usize, slotted: Option<f32>, aim: f32, dir: f32| match slotted {
            Some(x) => self.port_within(v, x, dir),
            None => self.port(v, aim, dir),
        };
        let (start, end) = (end_port(from, slot[0], path[1][0], s0), end_port(to, slot[1], path[n - 2][0], -s1));
        if !all
            && at.is_none()
            && s0 == s1
            && let Some(lane) = self.single_lane(i, path, start, end, s0)
        {
            return lane;
        }
        let pt = |j: usize| if j == 0 { start } else if j == n - 1 { end } else { path[j] };

        // Greedy: from each kept point, jump to the farthest point the curve reaches cleanly.
        let mut out = Vec::with_capacity(n);
        out.push(start);
        let mut k = 0;
        while k < n - 1 {
            let stop = (k + 1..n).find(|&j| j == n - 1 || keep(j)).unwrap_or(n - 1);
            let next = (k + 1..=stop).rfind(|&j| j == k + 1 || self.clear(i, pt(k), pt(j), ends)).unwrap_or(k + 1);
            out.push(pt(next));
            k = next;
        }
        let m = out.len();
        let near = |v: usize, toward: [f32; 2], s: f32, slotted: Option<f32>| {
            let (c, r) = (self.centers[v][0], self.port_reach(v));
            let (span, aim) = if r > 0.0 { (r, toward[0]) } else { (self.shape_reach(v), c) };
            let mut xs = [0.0f32; 10];
            for (k, slot) in xs[..9].iter_mut().enumerate() {
                *slot = c - span + 2.0 * span * k as f32 / 8.0;
            }
            xs[9] = aim.clamp(c - span, c + span);
            crate::sort::small_sort_unstable_by(&mut xs, |a, b| (a - aim).abs().total_cmp(&(b - aim).abs()).then_with(|| a.total_cmp(b)).is_lt());
            slotted.into_iter().chain(xs).map(|x| self.port_within(v, x, s)).find(|&p| self.clear(i, p, toward, ends))
        };
        if let Some(a) = near(from, out[1], s0, slot[0]) {
            out[0] = a;
        }
        if let Some(b) = near(to, out[m - 2], -s1, slot[1]) {
            out[m - 1] = b;
        }
        out
    }
}

fn compute_twins(ends: &[(usize, usize)]) -> Vec<bool> {
    let mut counts: HashMap<(usize, usize), usize> = HashMap::with_capacity(ends.len());
    for &(a, b) in ends {
        *counts.entry((a.min(b), a.max(b))).or_insert(0) += 1;
    }
    ends.iter().map(|&(a, b)| counts[&(a.min(b), a.max(b))] > 1).collect()
}

#[cfg(test)]
#[path = "route_tests.rs"]
mod tests;