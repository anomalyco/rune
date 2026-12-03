//! Edge routes for layered diagrams. Each edge leaves and enters its nodes straight along the
//! rank axis, takes one direct S-curve or rank-aligned bypass lane when clear (or the fewest of
//! the layout's bend points with monotone Hermite slopes), and places arrowheads along the end
//! tangents. Labels sit on the curve when it runs straight through them, or align with a port.
//!
//! Everything here works in the layout's own axes (ranks run down `y`); callers map points to
//! the screen with [`Ctx::screen`].

use std::collections::HashMap;

use super::draw::{NodeShape, boundary, outline};
use super::grid::{Grid, overlaps};
use super::layered::Placed;
use crate::canvas::{bezier, contains_polygon as inside, dist, lerp};

/// Clearance between an edge and nodes it passes.
const NODE_GAP: f32 = 5.0;
/// Clearance between an edge and the box of a subgraph it passes.
const CLUSTER_GAP: f32 = 2.0;
/// Clearance between a moved label and anything else.
const LABEL_GAP: f32 = 2.0;
/// The least distance between two edges' ends on the same side of a node: an arrowhead's width
/// and a little air, so heads arriving together sit side by side instead of on one point.
const PORT_GAP: f32 = 14.0;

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
    /// Node outlines in layout axes.
    outlines: Vec<Vec<[f32; 2]>>,
    /// Port offsets `[start, end]` per edge, across the rank axis, for ends moved apart from
    /// others on the same side of a node ([`Ctx::fanned`]).
    slots: Vec<[Option<f32>; 2]>,
    /// The subgraphs each of `sizes` sits in, innermost last ([`Ctx::homes`]); an edge keeps out
    /// of every other subgraph's box.
    homes: Vec<Vec<usize>>,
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
}

type CachedRoute = (Vec<[f32; 2]>, Option<[f32; 2]>);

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
    pub(crate) fn new(placed: &'a Placed, sizes: &[[f32; 2]], shapes: Vec<NodeShape>, labels: Vec<Option<[f32; 2]>>, across: bool, ends: Vec<(usize, usize)>) -> Self {
        let swap = |p: [f32; 2]| if across { [p[1], p[0]] } else { p };
        let outlines = (0..sizes.len()).map(|v| outline(shapes[v], swap(placed.centers[v]), sizes[v]).into_iter().map(swap).collect()).collect();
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
            slots: Vec::new(), homes: Vec::new(), stops: Vec::new(), twins,
            node_boxes, node_grid, label_rects, label_grid, cluster_rects, cluster_grid,
            cached_flip: false, cached: Vec::new(),
        }
    }

    /// The subgraphs each node sits in, innermost last, given per subgraph as its chain from the
    /// outermost. Call after [`Ctx::cluster_ends`]: a subgraph an edge stops on is its end's home.
    pub(crate) fn homes(mut self, nodes: impl IntoIterator<Item = Vec<usize>>, chains: &[Vec<usize>]) -> Self {
        self.homes = nodes.into_iter().collect();
        self.homes.extend(self.stops.iter().map(|&c| chains[c].clone()));
        self
    }

    /// Whether node or cluster-stop `v` sits inside cluster `c`.
    fn in_home(&self, v: usize, c: usize) -> bool {
        self.homes.get(v).is_some_and(|h| h.contains(&c))
    }

    /// Stops edge ends on subgraph borders, `[start, end]` per edge: each subgraph named joins as
    /// a box the edge meets the way it meets a node, and that nodes keep clear of.
    pub(crate) fn cluster_ends(mut self, on: &[[Option<usize>; 2]]) -> Self {
        let mut boxes: Vec<(usize, usize)> = Vec::new();
        for (i, ends) in on.iter().enumerate().take(self.ends.len()) {
            for (k, c) in ends.iter().enumerate() {
                let Some(b) = c.and_then(|c| self.placed.clusters.get(c).copied().filter(|b| *b != [0.0; 4]).map(|b| (c, b))) else { continue };
                let v = match boxes.iter().find(|x| x.0 == b.0) {
                    Some(&(_, v)) => v,
                    None => {
                        let [x0, y0, x1, y1] = b.1;
                        let (c, size) = ([(x0 + x1) / 2.0, (y0 + y1) / 2.0], self.screen([x1 - x0, y1 - y0]));
                        let shape = NodeShape::Rect;
                        self.outlines.push(outline(shape, self.screen(c), size).into_iter().map(|p| self.screen(p)).collect());
                        self.centers.push(c);
                        self.sizes.push(size);
                        self.shapes.push(shape);
                        boxes.push((b.0, self.sizes.len() - 1));
                        self.stops.push(b.0);
                        self.sizes.len() - 1
                    }
                };
                if k == 0 {
                    self.ends[i].0 = v;
                } else {
                    self.ends[i].1 = v;
                }
            }
        }
        if !boxes.is_empty() {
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
        // (node, side, port x, adjacent anchor's x, edge, which end) for every end.
        let mut ends: Vec<(usize, i8, f32, f32, usize, usize)> = Vec::new();
        let mut cached: Vec<Option<CachedRoute>> = vec![None; self.ends.len()];
        for (i, slot) in cached.iter_mut().enumerate() {
            let (from, to) = self.ends[i];
            if from == to || self.placed.paths.get(i).is_none_or(|p| p.len() < 2) {
                continue;
            }
            let (anchors, at) = self.route_anchors(i, flip);
            let n = anchors.len();
            let s0 = (anchors[1][1] - anchors[0][1]).signum();
            let s1 = (anchors[n - 1][1] - anchors[n - 2][1]).signum();
            let (a, b) = (anchors[0], anchors[n - 1]);
            // `dir_start` in layout axes is `[0, -s0]`, `dir_end` is `[0, s1]`.
            let side = |dy: f32| if dy > 0.0 { -1 } else { 1 };
            ends.push((from, side(-s0), a[0], anchors[1][0], i, 0));
            ends.push((to, side(s1), b[0], anchors[n - 2][0], i, 1));
            *slot = Some((anchors, at));
        }
        ends.sort_by(|p, q| (p.0, p.1).cmp(&(q.0, q.1)).then(p.2.total_cmp(&q.2)));
        self.slots = vec![[None; 2]; self.ends.len()];
        for group in ends.chunk_by(|p, q| (p.0, p.1) == (q.0, q.1)) {
            let (c, reach) = (self.centers[group[0].0][0], self.fan_reach(group[0].0));
            for (x, &(_, _, natural, _, i, k)) in spread(group, c, reach).into_iter().zip(group) {
                let moved = (x - natural).abs() > 0.5;
                if group.len() > 1 || moved {
                    self.slots[i][k] = Some(x);
                }
                if moved {
                    cached[i] = None;
                }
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
        let poly = &self.outlines[v];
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

    /// Whether `p` keeps `gap` away from node `v`.
    fn clear_of(&self, v: usize, p: [f32; 2], gap: f32) -> bool {
        let (c, s) = (self.centers[v], self.size(v));
        if (p[0] - c[0]).abs() > s[0] / 2.0 + gap || (p[1] - c[1]).abs() > s[1] / 2.0 + gap {
            return true;
        }
        let poly = &self.outlines[v];
        !inside(poly, p) && (0..poly.len()).all(|i| seg_dist(p, poly[i], poly[(i + 1) % poly.len()]) > gap)
    }

    /// Whether the cubic from `a` to `b` (with endpoint slopes `m0`, `m1`) stays clear of every
    /// node but `ends`, other labels, and foreign clusters.
    fn clear_segment(&self, edge: usize, a: [f32; 2], b: [f32; 2], m0: f32, m1: f32, ends: (usize, usize)) -> bool {
        // Every point on a monotone Hermite / zero-slope cubic lies within the convex hull of its
        // control points, which is bounded by the segment's AABB.
        let q = [a[0].min(b[0]) - 1e-3, a[1].min(b[1]) - 1e-3, a[0].max(b[0]) + 1e-3, a[1].max(b[1]) + 1e-3];
        let mut nodes: Vec<usize> = Vec::new();
        self.node_grid.query(q, |v| {
            if v != ends.0 && v != ends.1 && overlaps(self.node_boxes[v], q) {
                nodes.push(v);
            }
        });
        if nodes.len() > 1 {
            nodes.sort_unstable();
            nodes.dedup();
        }
        let mut boxes: Vec<[f32; 4]> = Vec::new();
        self.label_grid.query(q, |idx| {
            let (j, r) = self.label_rects[idx];
            if j != edge && overlaps(r, q) && !boxes.contains(&r) {
                boxes.push(r);
            }
        });
        let (from, to) = self.ends[edge];
        let mut foreign: Vec<[f32; 4]> = Vec::new();
        self.cluster_grid.query(q, |idx| {
            let (c, r) = self.cluster_rects[idx];
            if overlaps(r, q) && !self.in_home(from, c) && !self.in_home(to, c) && !foreign.contains(&r) {
                foreign.push(r);
            }
        });
        if nodes.is_empty() && boxes.is_empty() && foreign.is_empty() {
            return true;
        }
        samples_ok(a, b, m0, m1, |p| {
            nodes.iter().all(|&v| self.clear_of(v, p, NODE_GAP))
                && boxes.iter().all(|r| p[0] < r[0] || p[0] > r[2] || p[1] < r[1] || p[1] > r[3])
                && foreign.iter().all(|r| p[0] < r[0] || p[0] > r[2] || p[1] < r[1] || p[1] > r[3])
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
        let mut pts = path.to_vec();
        pts[0] = start;
        pts[n - 1] = end;

        // Greedy: from each kept point, jump to the farthest point the curve reaches cleanly.
        let mut kept = vec![0];
        let mut k = 0;
        while k < n - 1 {
            let stop = (k + 1..n).find(|&j| j == n - 1 || keep(j)).unwrap_or(n - 1);
            let next = (k + 1..=stop).rev().find(|&j| j == k + 1 || self.clear(i, pts[k], pts[j], ends)).unwrap_or(k + 1);
            kept.push(next);
            k = next;
        }
        let mut out: Vec<[f32; 2]> = kept.iter().map(|&k| pts[k]).collect();
        let m = out.len();
        let near = |v: usize, toward: [f32; 2], s: f32, slotted: Option<f32>| {
            let (c, r) = (self.centers[v][0], self.port_reach(v));
            let (span, aim) = if r > 0.0 { (r, toward[0]) } else { (self.shape_reach(v), c) };
            let mut xs: Vec<f32> = (0..=8).map(|k| c - span + 2.0 * span * k as f32 / 8.0).chain([aim.clamp(c - span, c + span)]).collect();
            xs.sort_by(|a, b| (a - aim).abs().total_cmp(&(b - aim).abs()));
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

    /// Routes `a` → `b` along one rank-parallel lane `x`: either a straight extension from one
    /// port plus a single S-curve into the other, or balanced entry/exit S-curves into a level
    /// bypass channel at `path`'s detour depth.
    fn single_lane(&self, i: usize, path: &[[f32; 2]], a: [f32; 2], b: [f32; 2], s: f32) -> Option<Vec<[f32; 2]>> {
        let span = (b[1] - a[1]) * s;
        if span < 24.0 || path.len() < 3 {
            return None;
        }
        let ends = self.ends[i];
        // Head insets in `route` pull the curve's start/end inward by up to ~8 pt; checking both
        // the port and its inset keeps the final curve clear of corners too.
        let ok_ramp = |p: [f32; 2], dir: f32, q: [f32; 2]| self.clear(i, p, q, ends) && self.clear(i, [p[0], p[1] + dir * 6.0], q, ends);
        let ramp = |p: [f32; 2], x: f32, dir: f32, cap: f32| -> Option<f32> {
            let dx = (x - p[0]).abs();
            let (lo, hi) = ((0.75 * dx).max(20.0).min(cap), (2.8 * dx).max(52.0).min(cap));
            (hi >= lo - 1e-3).then_some(())?;
            let step = (0..12).rev().find(|&k| ok_ramp(p, dir, [x, p[1] + dir * (lo + (hi - lo) * k as f32 / 11.0)]))?;
            let d = lo + (hi - lo) * step as f32 / 11.0;
            let eased = (d * 0.92).max(lo);
            Some(if step < 11 && ok_ramp(p, dir, [x, p[1] + dir * eased]) { eased } else { d })
        };

        if (b[0] - a[0]).abs() >= 0.5 {
            let g0 = ramp(b, a[0], -s, span - 4.0).and_then(|d| {
                let p = [a[0], b[1] - s * d];
                self.clear(i, a, p, ends).then(|| (d, vec![a, p, b]))
            });
            let g1 = ramp(a, b[0], s, span - 4.0).and_then(|d| {
                let p = [b[0], a[1] + s * d];
                self.clear(i, p, b, ends).then(|| (d, vec![a, p, b]))
            });
            if let Some((_, best)) = [g0, g1].into_iter().flatten().max_by(|p, q| p.0.total_cmp(&q.0)) {
                return Some(best);
            }
        }

        let mut lanes: Vec<f32> = path[1..path.len() - 1].iter().map(|p| p[0]).collect();
        lanes.sort_by(|x, y| ((x - a[0]).abs() + (x - b[0]).abs()).total_cmp(&((y - a[0]).abs() + (y - b[0]).abs())));
        lanes.dedup_by(|x, y| (*x - *y).abs() < 1.0);
        for x in lanes {
            if (x - a[0]).abs() < 0.5 || (x - b[0]).abs() < 0.5 {
                continue;
            }
            let mut u_range = (f32::MAX, f32::MIN);
            for p in &path[1..path.len() - 1] {
                if (p[0] - x).abs() < 2.0 {
                    let u = ((p[1] - a[1]) * s).clamp(0.0, span);
                    u_range = (u_range.0.min(u), u_range.1.max(u));
                }
            }
            let mid_u = if u_range.0 <= u_range.1 { (u_range.0 + u_range.1) * 0.5 } else { span * 0.5 };
            let (Some(mut d1), Some(mut d2)) = (
                ramp(a, x, s, mid_u.max(24.0).min(span * 0.8)),
                ramp(b, x, -s, (span - mid_u).max(24.0).min(span * 0.8)),
            ) else {
                continue;
            };
            if d1 + d2 > span {
                let k = span / (d1 + d2);
                (d1, d2) = (d1 * k, d2 * k);
            }
            let (p1, p2) = ([x, a[1] + s * d1], [x, b[1] - s * d2]);
            if ok_ramp(a, s, p1) && ok_ramp(b, -s, p2) && self.clear(i, p1, p2, ends) {
                return Some(if (p2[1] - p1[1]).abs() < 1.0 { vec![a, p1, b] } else { vec![a, p1, p2, b] });
            }
        }
        None
    }

    /// One curve straight from node to node, as straight as the nodes allow: the ports'
    /// offsets come from the layout's bend points and the nodes' own reach, and the pair with
    /// the least sideways travel that stays clear wins.
    fn direct(&self, i: usize, path: &[[f32; 2]], s0: f32, s1: f32) -> Option<[[f32; 2]; 2]> {
        const TRIES: usize = 16;
        let (from, to) = self.ends[i];
        let (c0, c1) = (self.centers[from][0], self.centers[to][0]);
        let (r0, r1) = (self.port_reach(from), self.port_reach(to));
        let mut xs: Vec<f32> = path[1..path.len() - 1].iter().map(|p| p[0]).collect();
        xs.extend([c0, c1, c0 - r0, c0 + r0, c1 - r1, c1 + r1]);
        let mut xa: Vec<f32> = Vec::with_capacity(xs.len().min(16));
        let mut xb: Vec<f32> = Vec::with_capacity(xs.len().min(16));
        for &x in &xs {
            let a = x.clamp(c0 - r0, c0 + r0);
            if !xa.iter().any(|&v| v.to_bits() == a.to_bits()) {
                xa.push(a);
            }
            let b = x.clamp(c1 - r1, c1 + r1);
            if !xb.iter().any(|&v| v.to_bits() == b.to_bits()) {
                xb.push(b);
            }
        }
        let pairs: Vec<(f32, f32)> = xa.iter().flat_map(|&a| xb.iter().map(move |&b| (a, b))).collect();
        let cost = |&(a, b): &(f32, f32)| (a - b).abs() * 4.0 + (a - c0).abs() + (b - c1).abs();
        let best = |mut pairs: Vec<(f32, f32)>| {
            pairs.sort_by(|p, q| cost(p).total_cmp(&cost(q)));
            pairs.dedup_by(|p, q| (p.0 - q.0).abs() < 0.5 && (p.1 - q.1).abs() < 0.5);
            pairs.into_iter().take(TRIES).find_map(|(x0, x1)| {
                let (a, b) = (self.port_within(from, x0, s0), self.port_within(to, x1, -s1));
                self.clear(i, a, b, (from, to)).then_some([a, b])
            })
        };
        // Fanned ends first, at their slots; where those can't stay clear, the free choice.
        let slot = self.slot(i);
        let fanned = (slot != [None, None]).then(|| best(pairs.iter().map(|&(a, b)| (slot[0].unwrap_or(a), slot[1].unwrap_or(b))).collect())).flatten();
        fanned.or_else(|| best(pairs))
    }

    /// Whether edge `i`'s label, centred at `p`, keeps clear of every node and other label.
    fn label_fits(&self, i: usize, p: [f32; 2], size: [f32; 2]) -> bool {
        let (hw, hh) = (size[0] / 2.0 + LABEL_GAP, size[1] / 2.0 + LABEL_GAP);
        let corners = [[p[0] - hw, p[1] - hh], [p[0] + hw, p[1] - hh], [p[0] + hw, p[1] + hh], [p[0] - hw, p[1] + hh], p];
        let rect = [p[0] - hw, p[1] - hh, p[0] + hw, p[1] + hh];
        let mut nodes_ok = true;
        self.node_grid.query(rect, |v| {
            if !nodes_ok {
                return;
            }
            let (c, s) = (self.centers[v], self.size(v));
            let apart = (p[0] - c[0]).abs() > hw + s[0] / 2.0 || (p[1] - c[1]).abs() > hh + s[1] / 2.0;
            if !apart
                && !(corners.iter().all(|&q| !inside(&self.outlines[v], q))
                    && self.outlines[v].iter().all(|q| (q[0] - p[0]).abs() > hw || (q[1] - p[1]).abs() > hh))
            {
                nodes_ok = false;
            }
        });
        if !nodes_ok {
            return false;
        }
        let mut borders_ok = true;
        self.cluster_grid.query(rect, |idx| {
            let (c, _) = self.cluster_rects[idx];
            if borders_ok && straddles(rect, self.placed.clusters[c]) {
                borders_ok = false;
            }
        });
        if !borders_ok {
            return false;
        }
        let mut labels_ok = true;
        self.label_grid.query(rect, |idx| {
            let (j, r) = self.label_rects[idx];
            if labels_ok && j != i && !(p[0] + hw < r[0] || p[0] - hw > r[2] || p[1] + hh < r[1] || p[1] - hh > r[3]) {
                labels_ok = false;
            }
        });
        labels_ok
    }
}

fn compute_twins(ends: &[(usize, usize)]) -> Vec<bool> {
    let mut counts: HashMap<(usize, usize), usize> = HashMap::with_capacity(ends.len());
    for &(a, b) in ends {
        *counts.entry((a.min(b), a.max(b))).or_insert(0) += 1;
    }
    ends.iter().map(|&(a, b)| counts[&(a.min(b), a.max(b))] > 1).collect()
}

/// Controls and sample count for the cubic from `a` to `b` with endpoint slopes `m0`, `m1`;
/// `None` when aligned straight along the rank axis.
fn controls(a: [f32; 2], b: [f32; 2], m0: f32, m1: f32) -> Option<([f32; 2], [f32; 2], usize)> {
    let dy = b[1] - a[1];
    let (c1, c2) = if m0 == 0.0 && m1 == 0.0 {
        if (b[0] - a[0]).abs() < 0.25 {
            return None;
        }
        ([a[0], a[1] + dy * 0.5], [b[0], b[1] - dy * 0.5])
    } else {
        ([a[0] + m0 * dy / 3.0, a[1] + dy / 3.0], [b[0] - m1 * dy / 3.0, b[1] - dy / 3.0])
    };
    let len = dist(a, c1) + dist(c1, c2) + dist(c2, b);
    Some((c1, c2, (len / 3.0).ceil().clamp(8.0, 96.0) as usize))
}

/// Tests every 3-point sample along a cubic/Hermite segment from `a` to `b` (ending at `b`).
fn samples_ok(a: [f32; 2], b: [f32; 2], m0: f32, m1: f32, mut ok: impl FnMut([f32; 2]) -> bool) -> bool {
    let seg_ok = |w0: [f32; 2], w1: [f32; 2], ok: &mut dyn FnMut([f32; 2]) -> bool| -> bool {
        let steps = (dist(w0, w1) / 3.0).ceil().max(1.0) as usize;
        (0..steps).all(|k| ok(lerp(w0, w1, k as f32 / steps as f32)))
    };
    let Some((c1, c2, steps)) = controls(a, b, m0, m1) else {
        return seg_ok(a, b, &mut ok) && ok(b);
    };
    let mut prev = a;
    for s in 1..=steps {
        let cur = bezier(a, c1, c2, b, s as f32 / steps as f32);
        if !seg_ok(prev, cur, &mut ok) {
            return false;
        }
        prev = cur;
    }
    ok(b)
}

/// Monotone cubic Hermite (Fritsch–Carlson) slopes `dx/dy` at each anchor: zero at both ends
/// (leaving and arriving square along the rank axis) and at extrema/flats, and weighted harmonic
/// mean at monotonic pass-through bends so multi-segment curves sweep cleanly without shelves.
fn anchor_slopes(anchors: &[[f32; 2]]) -> Vec<f32> {
    let n = anchors.len();
    let mut slopes = vec![0.0; n];
    let seg = |w: &[[f32; 2]]| {
        let (dx, dy) = (w[1][0] - w[0][0], w[1][1] - w[0][1]);
        (dy, if dx.abs() < 0.25 || dy.abs() < 1e-4 { 0.0 } else { dx / dy })
    };
    for k in 1..n.saturating_sub(1) {
        let ((dy0, d0), (dy1, d1)) = (seg(&anchors[k - 1..=k]), seg(&anchors[k..=k + 1]));
        if dy0 * dy1 > 0.0 && d0 * d1 > 0.0 {
            let (h0, h1) = (dy0.abs(), dy1.abs());
            let (w1, w2) = (2.0 * h1 + h0, h1 + 2.0 * h0);
            slopes[k] = (w1 + w2) / (w1 / d0 + w2 / d1);
        }
    }
    slopes
}

fn curve_with_slopes(anchors: &[[f32; 2]], slopes: &[f32]) -> Vec<[f32; 2]> {
    let mut out = vec![anchors[0]];
    for k in 0..anchors.len().saturating_sub(1) {
        let (a, b) = (anchors[k], anchors[k + 1]);
        match controls(a, b, slopes[k], slopes[k + 1]) {
            None => out.push(b),
            Some((c1, c2, steps)) => out.extend((1..=steps).map(|s| bezier(a, c1, c2, b, s as f32 / steps as f32))),
        }
    }
    out
}

/// Port offsets for the ends on one side of a node, `(.., port x, other end's x, ..)` sorted by
/// port: runs closer than [`PORT_GAP`] spread about their middle, ordered by where their edges
/// come from, then everything is pushed apart left to right and kept within `c ± reach`.
fn spread(group: &[(usize, i8, f32, f32, usize, usize)], c: f32, reach: f32) -> Vec<f32> {
    let mut order: Vec<usize> = (0..group.len()).collect();
    let mut runs: Vec<std::ops::Range<usize>> = Vec::new();
    for k in 0..group.len() {
        match runs.last_mut() {
            Some(r) if group[k].2 - group[k - 1].2 < PORT_GAP => r.end = k + 1,
            _ => runs.push(k..k + 1),
        }
    }
    let mut xs = vec![0.0; group.len()];
    for r in &runs {
        order[r.clone()].sort_by(|&a, &b| group[a].3.total_cmp(&group[b].3).then(group[a].4.cmp(&group[b].4)));
        let mid = group[r.clone()].iter().map(|e| e.2).sum::<f32>() / r.len() as f32;
        for (n, k) in r.clone().enumerate() {
            xs[k] = mid + (n as f32 - (r.len() - 1) as f32 / 2.0) * PORT_GAP;
        }
    }
    for k in 1..xs.len() {
        xs[k] = xs[k].max(xs[k - 1] + PORT_GAP);
    }
    let (lo, hi) = (c - reach, c + reach);
    let span = xs[xs.len() - 1] - xs[0];
    if span > hi - lo {
        let n = (xs.len() - 1).max(1) as f32;
        xs.iter_mut().enumerate().for_each(|(k, x)| *x = lo + (hi - lo) * k as f32 / n);
    } else {
        let shift = (lo - xs[0]).max(0.0) + (hi - xs[xs.len() - 1]).min(0.0);
        xs.iter_mut().for_each(|x| *x += shift);
    }
    // Back in the group's order: `xs[k]` is the slot of `group[order[k]]`.
    let mut out = vec![0.0; group.len()];
    for (k, &g) in order.iter().enumerate() {
        out[g] = xs[k];
    }
    out
}

/// Where `pts` crosses the rank coordinate `y`.
fn along(pts: &[[f32; 2]], y: f32) -> Option<f32> {
    pts.windows(2).find_map(|w| {
        let (a, b) = (w[0], w[1]);
        if (a[1] - y) * (b[1] - y) > 0.0 || (a[1] - b[1]).abs() < 1e-5 {
            return None;
        }
        Some(a[0] + (b[0] - a[0]) * (y - a[1]) / (b[1] - a[1]))
    })
}

/// Whether rect `r` lies partly inside and partly outside rect `c` (both `[x0, y0, x1, y1]`).
fn straddles(r: [f32; 4], c: [f32; 4]) -> bool {
    let overlaps = r[0] < c[2] && r[2] > c[0] && r[1] < c[3] && r[3] > c[1];
    let within = r[0] >= c[0] && r[2] <= c[2] && r[1] >= c[1] && r[3] <= c[3];
    overlaps && !within
}


fn seg_dist(p: [f32; 2], a: [f32; 2], b: [f32; 2]) -> f32 {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let l = dx * dx + dy * dy;
    let t = if l < 1e-6 { 0.0 } else { (((p[0] - a[0]) * dx + (p[1] - a[1]) * dy) / l).clamp(0.0, 1.0) };
    dist(p, [a[0] + dx * t, a[1] + dy * t])
}

#[cfg(test)]
#[path = "route_tests.rs"]
mod tests;