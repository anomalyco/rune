//! Shared node geometry, connector arrows and scene rendering on top of [`super::layered`] for
//! flowcharts, state diagrams and class diagrams.

use crate::compat::{Align, Color, TextStyle};

use super::connector::{self, label_box, title_box};
use super::grid::Grid;
use super::layered::{GCluster, GEdge, Graph, Spacing, layout};
use super::route::Ctx;
use crate::canvas::model::sanitize_font;
use crate::canvas::parts::{Kind, Part};
use crate::canvas::shape;
pub(crate) use crate::canvas::shape::{NodeShape, RECT_RADIUS, boundary, node_size, outline, outline_with_radius};
use crate::canvas::{Canvas, Measured, Scene, ellipse, measure_balanced, measure_wrap, over_color, room, rounded_rect};
use crate::chart::{bold, small};
use crate::{DiagramStyle, EdgeStyle, Hover, NodeStyle};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Dir {
    Down,
    Up,
    Right,
    Left,
}

impl Dir {
    pub(crate) fn parse(s: &str) -> Option<Self> {
        match s {
            "" | "TD" | "TB" => Some(Dir::Down),
            "BT" => Some(Dir::Up),
            "LR" => Some(Dir::Right),
            "RL" => Some(Dir::Left),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Line {
    Solid,
    Dotted,
    Thick,
    Invisible,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Head {
    None,
    Arrow,
    Circle,
    Cross,
    OpenTriangle,
    DiamondFilled,
    DiamondOpen,
    /// Entity-relationship cardinalities, drawn in crow's-foot notation.
    OnlyOne,
    ZeroOrOne,
    OneOrMore,
    ZeroOrMore,
    /// A circle with a cross: the container's end of a requirement's `contains`.
    Contains,
}

#[derive(Debug)]
pub(crate) struct Edge {
    pub from: usize,
    pub to: usize,
    pub label: Option<String>,
    pub line: Line,
    pub start: Head,
    pub end: Head,
    pub minlen: usize,
    pub style: EdgeStyle,
    /// `[start, end]`: the subgraph whose border that end stops on, when the source linked the
    /// subgraph itself. Its node (`from` or `to`) is a member that ranks it.
    pub on_cluster: [Option<usize>; 2],
}

/// How far a horizontal diagram may shrink to fit before it turns top-down instead.
const TURN_BELOW: f32 = 0.78;

/// The least room around a subgraph's title, at its sides and above it. The title sits at the
/// top left of its box.
pub(super) const TITLE_INSET: [f32; 2] = [12.0, 7.0];
/// Subgraph titles wider than this wrap; shorter ones keep one line and widen their box.
const TITLE_WRAP: f32 = 420.0;
/// Titled-cluster and segment counts at or below which [`CrossingsIndex`] scans linearly.
pub(super) const CROSSING_CLUSTER_THRESHOLD: usize = 3;
const CROSSING_SEG_THRESHOLD: usize = 32;

pub(crate) struct ClusterSpec {
    pub title: String,
    pub parent: Option<usize>,
    pub dir: Option<Dir>,
}

pub(crate) struct ClassBoxNode {
    pub(crate) stereo: Option<Measured>,
    pub(crate) name: Measured,
    pub(crate) fields: Vec<Measured>,
    pub(crate) methods: Vec<Measured>,
    pub(crate) size: [f32; 2],
    pub(crate) cluster: Option<usize>,
    pub(crate) style: NodeStyle,
}

pub(crate) struct EntityNode {
    pub(crate) name: Measured,
    pub(crate) rows: Vec<Vec<Measured>>,
    pub(crate) cols: Vec<f32>,
    pub(crate) size: [f32; 2],
    pub(crate) style: NodeStyle,
}

pub(crate) struct CardNode {
    pub(crate) shape: NodeShape,
    pub(crate) lines: Vec<(Measured, TextStyle)>,
    pub(crate) size: [f32; 2],
    pub(crate) cluster: Option<usize>,
    pub(crate) colors: [Color; 3],
    pub(crate) person: bool,
}

pub(crate) enum DrawNode {
    Shape {
        shape: NodeShape,
        label: Measured,
        size: [f32; 2],
        cluster: Option<usize>,
        style: NodeStyle,
    },
    Start {
        cluster: Option<usize>,
    },
    End {
        cluster: Option<usize>,
    },
    Bar {
        cluster: Option<usize>,
    },
    ClassBox(Box<ClassBoxNode>),
    /// An entity: its name over a table of attributes, one row each, in columns `cols` wide.
    Entity(Box<EntityNode>),
    /// Lines of text, each in its own font, down a filled shape in `[fill, border, text]` (C4
    /// elements), under a person glyph when `person`.
    Card(Box<CardNode>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<DrawNode>() <= 176);

impl DrawNode {
    pub(super) fn size(&self) -> [f32; 2] {
        match self {
            DrawNode::Shape { size, .. } => *size,
            DrawNode::ClassBox(node) => node.size,
            DrawNode::Entity(node) => node.size,
            DrawNode::Card(node) => node.size,
            DrawNode::Start { .. } => [18.0, 18.0],
            DrawNode::End { .. } => [22.0, 22.0],
            DrawNode::Bar { .. } => [64.0, 8.0],
        }
    }

    pub(super) fn shape(&self) -> NodeShape {
        match self {
            DrawNode::Shape { shape, .. } => *shape,
            DrawNode::Card(node) => node.shape,
            DrawNode::Start { .. } | DrawNode::End { .. } => NodeShape::Circle,
            DrawNode::Bar { .. } | DrawNode::ClassBox(_) | DrawNode::Entity(_) => NodeShape::Rect,
        }
    }

    pub(super) fn cluster(&self) -> Option<usize> {
        match self {
            DrawNode::Shape { cluster, .. }
            | DrawNode::Start { cluster }
            | DrawNode::End { cluster }
            | DrawNode::Bar { cluster } => *cluster,
            DrawNode::ClassBox(node) => node.cluster,
            DrawNode::Card(node) => node.cluster,
            DrawNode::Entity(_) => None,
        }
    }
}

pub(crate) fn draw_layered(
    dir: Dir,
    nodes: &[DrawNode],
    edges: &[Edge],
    clusters: &[ClusterSpec],
    spacing: &Spacing,
    paint: &DiagramStyle,
    hover: Option<(Hover, Color)>,
) -> Option<Scene> {
    let canvas = layered_canvas(dir, nodes, &[], edges, clusters, spacing, paint, hover)?;
    canvas.finish_fit(paint)
}

/// [`draw_layered`] at full size, before [`Canvas::finish`], with each node's name in `ids`
/// (empty: known by index) for a diagram streaming in to hold each node to where it was.
#[allow(clippy::too_many_arguments, reason = "one layered diagram's whole drawing")]
pub(crate) fn layered_canvas(
    dir: Dir,
    nodes: &[DrawNode],
    ids: &[String],
    edges: &[Edge],
    clusters: &[ClusterSpec],
    spacing: &Spacing,
    paint: &DiagramStyle,
    hover: Option<(Hover, Color)>,
) -> Option<Canvas> {
    layered_canvas_with_rect_radius(dir, nodes, ids, edges, clusters, spacing, paint, hover, RECT_RADIUS)
}

#[allow(clippy::too_many_arguments, reason = "one layered diagram's whole drawing")]
pub(crate) fn layered_canvas_with_rect_radius(
    dir: Dir,
    nodes: &[DrawNode],
    ids: &[String],
    edges: &[Edge],
    clusters: &[ClusterSpec],
    spacing: &Spacing,
    paint: &DiagramStyle,
    hover: Option<(Hover, Color)>,
    rect_radius: f32,
) -> Option<Canvas> {
    let edge_font = small(paint);
    let title_font = bold(edge_font);
    let labels: Vec<Option<Measured>> = edges.iter().map(|e| e.label.as_ref().map(|l| measure_balanced(l, edge_font))).collect();
    let titles: Vec<Measured> = clusters.iter().map(|c| measure_wrap(&c.title, title_font, TITLE_WRAP)).collect();
    let parts = Parts { nodes, ids, edges, clusters, labels: &labels, titles: &titles, edge_font, title_font, spacing, paint, hover, rect_radius };
    let mut canvas = draw_in(dir, &parts, false)?;
    // The turn: a horizontal diagram that would shrink below `TURN_BELOW` of its size to fit
    // the card is drawn top-down instead, when that comes out narrower.
    // A diagram streaming in that has turned stays turned.
    let stay = super::steady::turned();
    if (stay || canvas.width() > room(paint) / TURN_BELOW) && matches!(dir, Dir::Right | Dir::Left) {
        let down = draw_in(if dir == Dir::Right { Dir::Down } else { Dir::Up }, &parts, true)?;
        if stay || down.width() < canvas.width() {
            canvas = down;
            canvas.turned = true;
        }
    }
    super::steady::set_turned(canvas.turned);
    Some(canvas)
}

pub(super) struct Parts<'a> {
    pub(super) nodes: &'a [DrawNode],
    pub(super) ids: &'a [String],
    pub(super) edges: &'a [Edge],
    pub(super) clusters: &'a [ClusterSpec],
    pub(super) labels: &'a [Option<Measured>],
    pub(super) titles: &'a [Measured],
    pub(super) edge_font: TextStyle,
    pub(super) title_font: TextStyle,
    pub(super) spacing: &'a Spacing,
    pub(super) paint: &'a DiagramStyle,
    pub(super) hover: Option<(Hover, Color)>,
    pub(super) rect_radius: f32,
}

fn draw_in(dir: Dir, p: &Parts, turned: bool) -> Option<Canvas> {
    if p.clusters.iter().any(|c| c.dir.is_some())
        && let Some(res) = super::nested::try_draw(dir, p, turned)
    {
        return res;
    }
    let Parts { nodes, ids, edges, clusters, labels, titles, edge_font, title_font, spacing, paint, hover, rect_radius } = *p;
    let across = matches!(dir, Dir::Right | Dir::Left);
    let ax = |s: [f32; 2]| if across { [s[1], s[0]] } else { s };
    let flip = matches!(dir, Dir::Up | Dir::Left);
    let graph = Graph {
        sizes: nodes.iter().map(|n| ax(n.size())).collect(),
        edges: edges
            .iter()
            .zip(labels)
            .map(|(e, l)| {
                let (from, to) = if flip { (e.to, e.from) } else { (e.from, e.to) };
                let on_cluster = if flip {
                    [e.on_cluster[1].is_some(), e.on_cluster[0].is_some()]
                } else {
                    [e.on_cluster[0].is_some(), e.on_cluster[1].is_some()]
                };
                GEdge { from, to, label: l.as_ref().map(|m| ax(label_box(m))), minlen: e.minlen, invisible: e.line == Line::Invisible, on_cluster }
            })
            .collect(),
        node_cluster: nodes.iter().map(DrawNode::cluster).collect(),
        clusters: clusters
            .iter()
            .zip(titles)
            .map(|(s, t)| {
                // The title's height and inset, so the gap under it matches the padding on every other side.
                let lead = if t.text.is_empty() { 0.0 } else { t.size[1] + TITLE_INSET[1] };
                let min_w = if t.text.is_empty() { 0.0 } else { t.size[0] + 2.0 * TITLE_INSET[0] };
                GCluster {
                    parent: s.parent,
                    lead: if across { [lead, 0.0] } else { [0.0, lead] },
                    min_span: if across { [0.0, min_w] } else { [min_w, 0.0] },
                }
            })
            .collect(),
        ids: ids.to_vec(),
        across,
        flip,
        turned,
    };
    let placed = layout(&graph, spacing)?;
    let pt = |p: [f32; 2]| if across { [p[1], p[0]] } else { p };
    let mut c = Canvas { hover, ..Canvas::default() };

    let chains = ClusterChains::build(clusters);
    let cluster_border = crate::canvas::group_border(paint);
    let mut title_boxes = Vec::with_capacity(clusters.len());
    let mut order: Vec<usize> = (0..clusters.len()).collect();
    crate::sort::small_sort_unstable_by(&mut order, |&a, &b| {
        chains.depth(a).cmp(&chains.depth(b)).then_with(|| a.cmp(&b)).is_lt()
    });
    let titled = order
        .iter()
        .filter(|&&i| placed.clusters[i] != [0.0; 4] && !titles[i].text.is_empty())
        .take(CROSSING_CLUSTER_THRESHOLD + 1)
        .count();
    let mut crossing_index = CrossingsIndex::new(&placed.paths, across, titled > CROSSING_CLUSTER_THRESHOLD);
    let mut xs = Vec::new();
    for i in order {
        let b = placed.clusters[i];
        if b == [0.0; 4] {
            continue;
        }
        let (p0, p1) = (pt([b[0], b[1]]), pt([b[2], b[3]]));
        c.part(Some(Part::Index(Kind::Frame, i)));
        c.shape(rounded_rect(p0[0], p0[1], p1[0], p1[1], 6.0), paint.cluster_fill, cluster_border, 1.0);
        if !titles[i].text.is_empty() {
            // Titles sit at the top left, as a panel's header does, or past the edges through it.
            let band = p0[1] + TITLE_INSET[1] + titles[i].size[1] / 2.0;
            crossing_index.query(band, p0[0], p1[0], &mut xs);
            let at = [title_x(p0[0], p1[0], titles[i].size[0], &xs), p0[1] + TITLE_INSET[1]];
            c.label_at(&titles[i], at, title_font, paint.text.alpha(paint.text.a * 0.74), Align::Start);
            title_boxes.push(title_box(&titles[i], at));
        }
    }

    let centers: Vec<[f32; 2]> = placed.centers.iter().map(|&p| pt(p)).collect();
    let sizes: Vec<[f32; 2]> = nodes.iter().map(DrawNode::size).collect();
    let ends = edges.iter().map(|e| (e.from, e.to)).collect();
    let boxes = labels.iter().map(|l| l.as_ref().map(|m| ax(label_box(m)))).collect();
    let on_cluster: Vec<[Option<usize>; 2]> = edges.iter().map(|e| e.on_cluster).collect();
    let ctx = Ctx::new(&placed, &sizes, nodes.iter().map(DrawNode::shape).collect(), boxes, across, ends, rect_radius)
        .titles(title_boxes.iter().copied())
        .cluster_ends(&on_cluster)
        .homes(&graph.node_cluster, &chains)
        .fanned(flip);
    // A label pill takes the colour of the innermost subgraph holding both its ends.
    let backs: Vec<Color> = edges
        .iter()
        .map(|e| {
            let common = chains.common_depth(clusters, nodes[e.from].cluster(), nodes[e.to].cluster());
            (0..common).fold(paint.surface, |bg, _| over_color(paint.cluster_fill, bg))
        })
        .collect();
    connector::edges(&mut c, &ctx, edges, labels, &backs, &title_boxes, flip, edge_font, paint);

    for (i, n) in nodes.iter().enumerate() {
        c.region(i, outline_with_radius(n.shape(), centers[i], n.size(), rect_radius));
        c.part(Some(Part::Index(Kind::Node, i)));
        draw_node(&mut c, n, centers[i], paint, rect_radius);
    }
    c.part(None);
    Some(c)
}

/// Flat CSR table of each cluster's outermost-to-innermost ancestor chain plus its depth.
pub(crate) struct ClusterChains {
    offsets: Vec<usize>,
    items: Vec<usize>,
    depths: Vec<usize>,
}

impl ClusterChains {
    pub(super) fn build(clusters: &[ClusterSpec]) -> Self {
        let len = clusters.len();
        if len == 0 {
            return Self { offsets: Vec::new(), items: Vec::new(), depths: Vec::new() };
        }
        // `0` = unvisited, `usize::MAX` = active on the current walk (cycle), `len + 1` = cycle
        // or stem into a cycle (matching a `chain.len() > clusters.len()` guard).
        let mut depths = vec![0usize; len];
        let mut trail = Vec::new();
        for start in 0..len {
            if depths[start] != 0 {
                continue;
            }
            trail.clear();
            let mut cur = Some(start);
            let base = loop {
                let Some(i) = cur else { break 0 };
                if depths[i] != 0 {
                    break depths[i];
                }
                depths[i] = usize::MAX;
                trail.push(i);
                cur = clusters[i].parent;
            };
            if base == usize::MAX || base == len + 1 {
                for &i in &trail {
                    depths[i] = len + 1;
                }
            } else {
                let mut d = base;
                for &i in trail.iter().rev() {
                    d += 1;
                    depths[i] = d;
                }
            }
        }
        let mut offsets = Vec::with_capacity(len + 1);
        offsets.push(0);
        let mut total = 0usize;
        for &d in &depths {
            total += d;
            offsets.push(total);
        }
        let mut items = Vec::with_capacity(total);
        for (c, &d) in depths.iter().enumerate() {
            let start = items.len();
            let mut cur = Some(c);
            for _ in 0..d {
                let Some(i) = cur else { break };
                items.push(i);
                cur = clusters[i].parent;
            }
            items[start..].reverse();
        }
        Self { offsets, items, depths }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.depths.is_empty()
    }

    pub(crate) fn of(&self, c: usize) -> &[usize] {
        &self.items[self.offsets[c]..self.offsets[c + 1]]
    }

    pub(super) fn depth(&self, c: usize) -> usize {
        self.depths[c]
    }

    /// Number of shared outermost ancestors between clusters `a` and `b`.
    pub(super) fn common_depth(&self, clusters: &[ClusterSpec], a: Option<usize>, b: Option<usize>) -> usize {
        let (Some(mut a), Some(mut b)) = (a, b) else { return 0 };
        if a == b {
            return self.depths[a];
        }
        let (sa, sb) = (self.of(a), self.of(b));
        if sa.is_empty() || sb.is_empty() || sa[0] != sb[0] {
            return 0;
        }
        let cycle = clusters.len() + 1;
        if self.depths[a] == cycle || self.depths[b] == cycle {
            return sa.iter().zip(sb).take_while(|(x, y)| x == y).count();
        }
        let (mut da, mut db) = (self.depths[a], self.depths[b]);
        while da > db {
            let Some(p) = clusters[a].parent else { return 0 };
            a = p;
            da -= 1;
        }
        while db > da {
            let Some(p) = clusters[b].parent else { return 0 };
            b = p;
            db -= 1;
        }
        while a != b {
            let (Some(pa), Some(pb)) = (clusters[a].parent, clusters[b].parent) else { return 0 };
            a = pa;
            b = pb;
            da -= 1;
        }
        da
    }
}

/// Spatial index over non-horizontal edge-path segments in screen axes, returning the exact same
/// `f32::total_cmp`-sorted crossings as [`crossings`] for each cluster title band.
pub(super) struct CrossingsIndex<'a> {
    paths: &'a [Vec<[f32; 2]>],
    across: bool,
    segs: Vec<[f32; 4]>,
    grid: Option<Grid>,
    seen: Vec<u32>,
    stamp: u32,
}

impl<'a> CrossingsIndex<'a> {
    fn linear(paths: &'a [Vec<[f32; 2]>], across: bool) -> Self {
        Self { paths, across, segs: Vec::new(), grid: None, seen: Vec::new(), stamp: 0 }
    }

    pub(super) fn new(paths: &'a [Vec<[f32; 2]>], across: bool, enable: bool) -> Self {
        if !enable {
            return Self::linear(paths, across);
        }
        let raw: usize = paths.iter().map(|p| p.len().saturating_sub(1)).sum();
        if raw <= CROSSING_SEG_THRESHOLD {
            return Self::linear(paths, across);
        }
        let (x_ax, y_ax) = if across { (1, 0) } else { (0, 1) };
        let mut segs = Vec::with_capacity(raw);
        for path in paths {
            for w in path.windows(2) {
                let (ax, ay, bx, by) = (w[0][x_ax], w[0][y_ax], w[1][x_ax], w[1][y_ax]);
                if (ay - by).abs() > 1e-3 {
                    if !ax.is_finite() || !ay.is_finite() || !bx.is_finite() || !by.is_finite() {
                        return Self::linear(paths, across);
                    }
                    segs.push([ax, ay, bx, by]);
                }
            }
        }
        if segs.len() <= CROSSING_SEG_THRESHOLD {
            return Self::linear(paths, across);
        }
        let Some(grid) = Grid::try_new_indexed(segs.len(), |idx| seg_bounds(segs[idx])) else {
            return Self::linear(paths, across);
        };
        let seen = vec![0; segs.len()];
        Self { paths, across, segs, grid: Some(grid), seen, stamp: 0 }
    }

    pub(super) fn query(&mut self, y: f32, x0: f32, x1: f32, xs: &mut Vec<f32>) {
        let valid = y.is_finite() && x0.is_finite() && x1.is_finite() && x0 <= x1;
        if valid && let Some(grid) = &self.grid {
            let q = [x0, y, x1, y];
            let span = grid.query_span(q);
            xs.clear();
            if span.entries == 0 {
                return;
            }
            if span.rows.saturating_add(span.entries) < self.segs.len() {
                self.stamp = self.stamp.wrapping_add(1);
                if self.stamp == 0 {
                    self.seen.fill(0);
                    self.stamp = 1;
                }
                let stamp = self.stamp;
                let segs = &self.segs;
                let seen = &mut self.seen;
                grid.query(q, |idx| {
                    if seen[idx] == stamp {
                        return;
                    }
                    seen[idx] = stamp;
                    if let Some(x) = crossing_x(segs[idx], y, x0, x1) {
                        xs.push(x);
                    }
                });
            } else {
                for &seg in &self.segs {
                    if let Some(x) = crossing_x(seg, y, x0, x1) {
                        xs.push(x);
                    }
                }
            }
            crate::sort::small_sort_unstable_by(xs, |a, b| a.total_cmp(b).is_lt());
            return;
        }
        crossings(self.paths, self.across, y, x0, x1, xs);
    }
}

/// Padded `[x0, y0, x1, y1]` envelope covering `seg`'s endpoints plus `f32` interpolation rounding
/// in [`crossing_x`] and subnormal `(ay - y) * (by - y)` underflow to zero.
#[inline]
fn seg_bounds(seg: [f32; 4]) -> [f32; 4] {
    let [ax, ay, bx, by] = seg;
    let pad_x = ax.abs().max(bx.abs()) * (8.0 * f32::EPSILON) + 1.0e-3;
    [ax.min(bx) - pad_x, ay.min(by) - 1.0e-3, ax.max(bx) + pad_x, ay.max(by) + 1.0e-3]
}

#[inline]
fn crossing_x(seg: [f32; 4], y: f32, x0: f32, x1: f32) -> Option<f32> {
    let [ax, ay, bx, by] = seg;
    if (ay - y) * (by - y) <= 0.0 && (ay - by).abs() > 1e-3 {
        let x = ax + (bx - ax) * (y - ay) / (by - ay);
        if (x0..=x1).contains(&x) {
            return Some(x);
        }
    }
    None
}

/// Where edges' layout paths (swapped to screen axes when `across`) cross `y` between `x0` and `x1`, left to right.
fn crossings(paths: &[Vec<[f32; 2]>], across: bool, y: f32, x0: f32, x1: f32, xs: &mut Vec<f32>) {
    xs.clear();
    let (x_ax, y_ax) = if across { (1, 0) } else { (0, 1) };
    for path in paths {
        for w in path.windows(2) {
            if let Some(x) = crossing_x([w[0][x_ax], w[0][y_ax], w[1][x_ax], w[1][y_ax]], y, x0, x1) {
                xs.push(x);
            }
        }
    }
    crate::sort::small_sort_unstable_by(xs, |a, b| a.total_cmp(b).is_lt());
}

/// Where a title `w` wide starts in a box from `x0` to `x1`: at the left inset, or else just past
/// an edge crossing its band, so no edge runs through it (left of the edges when nothing else fits).
pub(crate) fn title_x(x0: f32, x1: f32, w: f32, edges: &[f32]) -> f32 {
    const AIR: f32 = 10.0;
    let (lo, hi) = (x0 + TITLE_INSET[0], x1 - TITLE_INSET[0] - w);
    let free = |x: f32| edges.iter().all(|&e| e < x - AIR || e > x + w + AIR);
    std::iter::once(lo).chain(edges.iter().map(|&e| e + AIR + 1.0)).chain([hi]).filter(|&x| x >= lo - 0.5 && x <= hi + 0.5).find(|&x| free(x)).unwrap_or(lo)
}

pub(super) fn draw_node(c: &mut Canvas, node: &DrawNode, ctr: [f32; 2], paint: &DiagramStyle, rect_radius: f32) {
    match node {
        DrawNode::Start { .. } => c.fill(ellipse(ctr, 8.0, 8.0), paint.line),
        DrawNode::End { .. } => {
            c.shape(ellipse(ctr, 10.0, 10.0), paint.node_fill, paint.line, 1.5);
            c.fill(ellipse(ctr, 5.5, 5.5), paint.line);
        }
        DrawNode::Bar { .. } => {
            let s = node.size();
            c.fill(rounded_rect(ctr[0] - s[0] / 2.0, ctr[1] - s[1] / 2.0, ctr[0] + s[0] / 2.0, ctr[1] + s[1] / 2.0, 2.0), paint.line);
        }
        DrawNode::Shape { shape, label, size, style, .. } => {
            let (fill, border, text_color) = style.resolve(paint);
            let start = c.ops.len();
            shape::draw_with_radius(c, *shape, label, ctr, *size, [fill, border, text_color], paint, rect_radius);
            // `stroke-width` sets the outline, which every shape draws 1 pt wide.
            if let Some(w) = style.width {
                for op in &mut c.ops[start..] {
                    if let crate::canvas::Op::Stroke { width, .. } = op {
                        *width *= w;
                    }
                }
            }
        }
        DrawNode::ClassBox(node) => {
            let ClassBoxNode { stereo, name, fields, methods, size, style, .. } = &**node;
            let (fill, border, text_color) = style.resolve(paint);
            let (x0, y0, x1, y1) = (ctr[0] - size[0] / 2.0, ctr[1] - size[1] / 2.0, ctr[0] + size[0] / 2.0, ctr[1] + size[1] / 2.0);
            c.shape(rounded_rect(x0, y0, x1, y1, 4.0), fill, border, 1.0);
            let (head_font, mem_font, stereo_font) = class_fonts(paint);
            let mut y = y0 + 8.0;
            if let Some(st) = stereo {
                c.label(st, [ctr[0], y + st.size[1] / 2.0], stereo_font, paint.muted, Align::Center);
                y += st.size[1] + 2.0;
            }
            c.label(name, [ctr[0], y + name.size[1] / 2.0], head_font, text_color, Align::Center);
            y += name.size[1] + 8.0;
            for section in [fields, methods] {
                if section.is_empty() {
                    continue;
                }
                c.stroke(vec![[x0, y], [x1, y]], false, 1.0, border);
                y += 6.0;
                for item in section {
                    c.label_at(item, [x0 + 12.0, y], mem_font, text_color, Align::Start);
                    y += item.size[1] + 3.0;
                }
                y += 3.0;
            }
        }
        DrawNode::Card(node) => {
            let CardNode { shape, lines, size, colors, person, .. } = &**node;
            shape::draw(c, *shape, &Measured::default(), ctr, *size, *colors, paint);
            let cap = if *shape == NodeShape::Cylinder { shape::rim(size[0]) } else { 0.0 };
            let glyph = if *person { PERSON } else { 0.0 };
            let total = glyph + lines.iter().map(|l| l.0.size[1] + 3.0).sum::<f32>() - 3.0;
            let mut y = ctr[1] - total / 2.0 + cap / 2.0;
            if *person {
                c.fill(ellipse([ctr[0], y + 6.0], 6.0, 6.0), colors[2]);
                c.fill(crate::canvas::arc([ctr[0], y + 23.0], 11.0, 8.5, 180.0, 360.0, 16), colors[2]);
                y += glyph;
            }
            for (m, font) in lines {
                c.label(m, [ctr[0], y + m.size[1] / 2.0], *font, colors[2], Align::Center);
                y += m.size[1] + 3.0;
            }
        }
        DrawNode::Entity(node) => {
            let EntityNode { name, rows, cols, size, style } = &**node;
            let (fill, border, text_color) = style.resolve(paint);
            let (x0, y0, x1, y1) = (ctr[0] - size[0] / 2.0, ctr[1] - size[1] / 2.0, ctr[0] + size[0] / 2.0, ctr[1] + size[1] / 2.0);
            let head_font = bold(paint.font);
            let row_font = small(paint);
            let head_h = name.size[1] + ENTITY_PAD[1] * 2.0;
            c.shape(rounded_rect(x0, y0, x1, y1, 4.0), fill, border, 1.0);
            c.label(name, [ctr[0], y0 + head_h / 2.0], head_font, text_color, Align::Center);
            let mut y = y0 + head_h;
            let stripe = text_color.alpha(0.035);
            for (r, row) in rows.iter().enumerate() {
                let h = entity_row_h(row);
                if r % 2 == 1 {
                    c.fill(vec![[x0 + 0.5, y], [x1 - 0.5, y], [x1 - 0.5, y + h], [x0 + 0.5, y + h]], stripe);
                }
                c.stroke(vec![[x0, y], [x1, y]], false, if r == 0 { 1.0 } else { 0.5 }, if r == 0 { border } else { border.alpha(0.5) });
                let mut x = x0;
                for (i, (cell, w)) in row.iter().zip(cols).enumerate() {
                    // Keys are muted; comments, last, are muted and may run the rest of the width.
                    let color = if i >= 2 { paint.muted } else { text_color };
                    c.label_at(cell, [x + ENTITY_PAD[0], y + (h - cell.size[1]) / 2.0], row_font, color, Align::Start);
                    x += w;
                }
                y += h;
            }
        }
    }
}

/// The room a [`DrawNode::Card`]'s person glyph takes above its text.
pub(crate) const PERSON: f32 = 30.0;

fn class_fonts(paint: &DiagramStyle) -> (TextStyle, TextStyle, TextStyle) {
    let base = sanitize_font(paint.font);
    let stereo = TextStyle {
        size: (base.size - 2.0).max(0.5),
        line_height: if base.line_height > 0.0 {
            (base.line_height - 4.0).max(0.5)
        } else {
            0.0
        },
        italic: true,
        ..base
    };
    (bold(base), small(paint), stereo)
}

/// A box of a stereotype, a name and two sections of rows (class members, requirement fields).
pub(crate) fn class_box(stereo: Option<&str>, name: &str, fields: &[String], methods: &[String], cluster: Option<usize>, style: NodeStyle, paint: &DiagramStyle) -> DrawNode {
    let (head_font, mem_font, stereo_font) = class_fonts(paint);
    let stereo = stereo.map(|s| measure_wrap(&["«", s, "»"].concat(), stereo_font, 240.0));
    let name = measure_wrap(name, head_font, 240.0);
    let fields: Vec<Measured> = fields.iter().map(|f| measure_wrap(f, mem_font, 240.0)).collect();
    let methods: Vec<Measured> = methods.iter().map(|m| measure_wrap(m, mem_font, 240.0)).collect();
    let mut w = name.size[0].max(stereo.as_ref().map_or(0.0, |s| s.size[0]));
    for m in fields.iter().chain(&methods) {
        w = w.max(m.size[0]);
    }
    let w = (w + 26.0).max(84.0);
    let mut h = 16.0 + name.size[1] + stereo.as_ref().map_or(0.0, |s| s.size[1] + 2.0);
    for sec in [&fields, &methods] {
        if !sec.is_empty() {
            h += 9.0 + sec.iter().map(|m| m.size[1] + 3.0).sum::<f32>();
        }
    }
    DrawNode::ClassBox(Box::new(ClassBoxNode { stereo, name, fields, methods, size: [w, h.max(38.0)], cluster, style }))
}

/// An entity's padding inside each cell: `[across, down]`.
pub(crate) const ENTITY_PAD: [f32; 2] = [10.0, 5.0];

pub(crate) fn entity_row_h(row: &[Measured]) -> f32 {
    row.iter().map(|m| m.size[1]).fold(0.0, f32::max) + ENTITY_PAD[1] * 2.0
}

#[cfg(test)]
#[path = "draw_tests.rs"]
mod tests;
