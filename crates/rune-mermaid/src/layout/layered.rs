//! A small layered (Sugiyama) layout for flowcharts and state diagrams, top to bottom: cycles
//! broken by reversing DFS back edges, longest-path ranks on a doubled scale (so edge labels
//! get a rank of their own), long edges split by dummy nodes, barycentre ordering sweeps that
//! keep subgraphs contiguous, and positions from alternating weighted isotonic regressions
//! toward each node's neighbours. Other directions transpose or mirror the result.
//!
//! Sized for the diagrams agents write (tens of nodes): every step is at most quadratic in a
//! layer's edges.

mod along;
mod loops;
mod ranking;

use super::order::{order_layers, positions};
use super::steady::{self, Memo};
pub use loops::{LoopSide, LoopSlot};
pub(crate) use loops::{label_center, loop_span};
use ranking::{FlatChains, Ranked};

/// The most ranks one edge asks to span (`minlen`); longer links draw this long.
pub const MAX_MINLEN: usize = 8;

/// The most points long edges may add before a graph is left unlaid (see [`layout`]).
const MAX_DUMMIES: usize = 3000;

/// What to lay out. Sizes are in the layout's own axes: `[along a layer, across layers]`.
pub struct Graph {
    pub sizes: Vec<[f32; 2]>,
    pub edges: Vec<GEdge>,
    /// Each node's innermost cluster.
    pub node_cluster: Vec<Option<usize>>,
    pub clusters: Vec<GCluster>,
    /// Each node's name, which a build of a diagram streaming in knows it by (empty: by index).
    pub ids: Vec<String>,
    /// Whether the layout's cross-rank axis is vertical on screen (`LR`/`RL`), where single ports
    /// stay centred instead of sliding across the node face.
    pub across: bool,
    /// Whether flow runs opposite the layout's rank axis (`BT`/`RL`), so `edges` were reversed.
    pub flip: bool,
    /// A horizontal diagram rotated a quarter turn to fit its card.
    pub turned: bool,
}

pub struct GEdge {
    pub from: usize,
    pub to: usize,
    /// The label's size (same axes as nodes).
    pub label: Option<[f32; 2]>,
    /// Ranks the edge spans at least (`-->` 1, `--->` 2, …).
    pub minlen: usize,
    /// Whether the edge is hidden (`~~~` or a layout-only constraint).
    pub invisible: bool,
    /// `[from, to]`: whether that end terminates on a cluster border rather than the node itself.
    pub on_cluster: [bool; 2],
}

pub struct GCluster {
    pub parent: Option<usize>,
    /// Extra room at the cluster's leading edge along each axis (`[along, across]`), for its title.
    pub lead: [f32; 2],
    /// Minimum span along the horizontal screen axis (`[min_along, min_across]`) so titles fit.
    pub min_span: [f32; 2],
}

pub struct Spacing {
    pub node: f32,
    pub rank: f32,
    pub cluster: f32,
}

/// Where everything went, in layout axes, with the origin at the top-left of the content.
pub struct Placed {
    pub centers: Vec<[f32; 2]>,
    /// Per edge: the points from its source's centre to its target's centre (in edge
    /// direction), through dummy nodes.
    pub paths: Vec<Vec<[f32; 2]>>,
    pub labels: Vec<Option<[f32; 2]>>,
    /// Per edge: screen-space self-loop placement (empty when the graph has no visible self-loops;
    /// `None` for inter-node and invisible edges).
    pub loops: Vec<Option<LoopSlot>>,
    /// Per cluster: `[x0, y0, x1, y1]`.
    pub clusters: Vec<[f32; 4]>,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Real(usize),
    /// A point on edge `e`; `true` for the one carrying its label.
    Dummy(usize, bool),
}

pub(super) struct LNode {
    kind: Kind,
    pub(super) rank: usize,
    size: [f32; 2],
    cluster: Option<usize>,
}

/// Borrowed view of the ranked layered graph shared by ordering and coordinate assignment.
#[derive(Clone, Copy)]
pub(super) struct LGraph<'a> {
    pub(super) nodes: &'a [LNode],
    pub(super) preds: &'a Csr<usize>,
    pub(super) succs: &'a Csr<usize>,
}

/// `None` when long edges would need more than [`MAX_DUMMIES`] points: such a chart is too
/// tangled to read at markdown width, and every later step grows with that count.
pub fn layout(g: &Graph, sp: &Spacing) -> Option<Placed> {
    layout_keyed(g, sp, None)
}

/// [`layout`], keeping streaming memory under `key` when `Some` so isolated subgraphs retain
/// their own positions independently of their parent and sibling groups.
pub(crate) fn layout_keyed(g: &Graph, sp: &Spacing, key: Option<&str>) -> Option<Placed> {
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    if crate::compat::text::has_missing_measures() {
        return None;
    }
    match key {
        Some(k) => steady::layout_keyed(k, &g.ids, |held| place(g, sp, held)),
        None => steady::layout(&g.ids, |held| place(g, sp, held)),
    }
}

/// [`layout`], holding to `held` while a diagram streams in (see [`steady`]).
fn place(g: &Graph, sp: &Spacing, held: Option<&Memo>) -> Option<(Placed, Memo)> {
    let n = g.sizes.len();
    let chains = FlatChains::build(&g.clusters);
    let Ranked {
        nodes,
        preds,
        succs,
        rank,
        reversed,
        edge_chain,
    } = ranking::build_with_chains(g, &chains, held)?;
    let graph = LGraph {
        nodes: &nodes,
        preds: &preds,
        succs: &succs,
    };
    let ranks = nodes.iter().map(|v| v.rank).max().map_or(0, |r| r + 1);

    // 4. Order within layers: DFS for a start, then barycentre sweeps; keep the fewest crossings.
    let node_chains: Vec<&[usize]> = nodes.iter().map(|v| chains.get(v.cluster)).collect();
    let parents: Vec<Option<usize>> = g.clusters.iter().map(|c| c.parent).collect();
    let layers = order_layers(graph, n, ranks, &node_chains, &parents, g.turned, held);
    let (loops, pad) = loops::assign(g, &nodes, &reversed, &layers, &node_chains);
    let pad_of = |v: usize| pad.get(v).copied().unwrap_or([0.0; 4]);

    // Streaming nodes keep their previous position as a floor during both placement and collision resolution.
    let floor = |v: usize| {
        held.filter(|_| v < n)
            .and_then(|m| m.along.get(v).copied().flatten())
    };
    let mut solver = along::Solver::default();
    let (mut x, seps) = along::positions(g, sp, graph, &layers, &node_chains, &pad, floor, &mut solver);

    // 6. Layer depths, with room at each cluster's top and bottom.
    let mut first = vec![usize::MAX; g.clusters.len()];
    let mut last = vec![0usize; g.clusters.len()];
    for (v, node) in nodes.iter().enumerate().take(n) {
        for &c in node_chains[v] {
            first[c] = first[c].min(node.rank);
            last[c] = last[c].max(node.rank);
        }
    }
    let mut half_up = vec![0.0f32; ranks];
    let mut half_dn = vec![0.0f32; ranks];
    for (r, layer) in layers.iter().enumerate() {
        for &v in layer {
            let p = pad_of(v);
            let h = nodes[v].size[1] / 2.0;
            half_up[r] = half_up[r].max(h + p[1]);
            half_dn[r] = half_dn[r].max(h + p[3]);
        }
    }
    // Per-rank `(opening_margin, closing_count)`, accumulated in ascending cluster order so the
    // `f32` sum matches a per-rank scan bit-for-bit.
    let rank_margins = if g.clusters.is_empty() {
        Vec::new()
    } else {
        let mut margins = vec![(-0.0_f32, 0usize); ranks];
        for (c, cluster) in g.clusters.iter().enumerate() {
            let start = first[c];
            if start < ranks {
                margins[start].0 += sp.cluster + cluster.lead[1];
                if let Some(slot) = margins.get_mut(last[c]) {
                    slot.1 += 1;
                }
            }
        }
        margins
    };
    let mut y = vec![0.0f32; ranks];
    let mut at = 0.0;
    for r in 0..ranks {
        let open = rank_margins.get(r).map_or(-0.0_f32, |m| m.0);
        if r > 0 {
            let close = rank_margins.get(r - 1).map_or(0, |m| m.1) as f32 * sp.cluster;
            at += half_dn[r - 1] + sp.rank / 2.0 + close;
        }
        at += open;
        if r > 0 || open > 0.0 {
            at += half_up[r];
        } else {
            at = half_up[0];
        }
        y[r] = at;
    }
    // Upright bends: a rank gap that an edge crosses far sideways grows (by at most another rank
    // gap) until the edge's S, from the near side of one end to the near side of the other, runs
    // twice as far along the ranks as across them, so it leaves nodes and subgraph borders
    // steeply instead of squeezed.
    let drawn = |v: usize| matches!(nodes[v].kind, Kind::Real(_) | Kind::Dummy(_, true));
    // How far a port can slide toward the other end: across top/bottom faces in vertical layouts,
    // none on left/right faces where single ports stay vertically centred.
    let slide = |v: usize| {
        if !g.across && matches!(nodes[v].kind, Kind::Real(_)) {
            nodes[v].size[0] / 4.0
        } else {
            0.0
        }
    };
    let base = y.clone();
    let mut grown = 0.0;
    for r in 1..ranks {
        let mut need = 0.0f32;
        for &v in layers[r].iter().filter(|&&v| drawn(v)) {
            for &u in preds[v].iter().filter(|&&u| drawn(u)) {
                let dx = (x[u] - x[v]).abs() - slide(u) - slide(v);
                let dy =
                    (base[r] - nodes[v].size[1] / 2.0) - (base[r - 1] + nodes[u].size[1] / 2.0);
                need = need.max(2.0 * dx - dy);
            }
        }
        grown += need.clamp(0.0, sp.rank);
        y[r] += grown;
    }
    if let Some(m) = held {
        let fresh = y.clone();
        for r in 1..ranks {
            let was = m
                .depth
                .get(r)
                .zip(m.depth.get(r - 1))
                .map_or(0.0, |(b, a)| b - a);
            y[r] = y[r - 1] + (fresh[r] - fresh[r - 1]).max(was);
        }
    }

    // 7. Cluster boxes from their members (nested ones included).
    let mut depth_order: Vec<usize> = (0..g.clusters.len()).collect();
    crate::sort::small_sort_unstable_by(&mut depth_order, |&a, &b| chains.depth(b) < chains.depth(a));
    let fill_boxes = |rects: &[[f32; 4]], boxes: &mut [[f32; 4]]| {
        boxes.fill([f32::MAX, f32::MAX, f32::MIN, f32::MIN]);
        for (node, r) in nodes.iter().zip(rects) {
            if let (Kind::Real(_) | Kind::Dummy(_, true), Some(c)) = (node.kind, node.cluster) {
                let b = &mut boxes[c];
                *b = [
                    b[0].min(r[0]),
                    b[1].min(r[1]),
                    b[2].max(r[2]),
                    b[3].max(r[3]),
                ];
            }
        }
        for &c in &depth_order {
            let b = boxes[c];
            if b[0] > b[2] {
                continue;
            }
            let lead = g.clusters[c].lead;
            let min_span = g.clusters[c].min_span;
            let mut padded = [
                b[0] - sp.cluster - lead[0],
                b[1] - sp.cluster - lead[1],
                b[2] + sp.cluster,
                b[3] + sp.cluster,
            ];
            for axis in [0, 1] {
                let cur = padded[axis + 2] - padded[axis];
                if cur < min_span[axis] {
                    let extra = (min_span[axis] - cur) / 2.0;
                    padded[axis] -= extra;
                    padded[axis + 2] += extra;
                }
            }
            boxes[c] = padded;
            if let Some(p) = g.clusters[c].parent {
                let pb = &mut boxes[p];
                *pb = [
                    pb[0].min(padded[0]),
                    pb[1].min(padded[1]),
                    pb[2].max(padded[2]),
                    pb[3].max(padded[3]),
                ];
            }
        }
    };

    // 8. Push overlapping sibling clusters and loose nodes apart across layers.
    let (boxes, node_rects) = if !g.clusters.is_empty() {
        let members: Csr<usize> = Csr::build(g.clusters.len(), |w| {
            for (v, ch) in node_chains.iter().enumerate() {
                for &c in *ch {
                    w.push(c, v);
                }
            }
        });
        let pos = positions(&layers, nodes.len());
        #[derive(Clone, Copy)]
        enum Item {
            Cluster(usize),
            Node(usize),
        }
        let item_nodes = |it: Item| match it {
            Item::Cluster(c) => &members[c],
            Item::Node(v) => std::slice::from_ref(&layers[nodes[v].rank][pos[v]]),
        };
        // Each cluster's first member on each rank it spans, packed into one dense table: cluster
        // `c` spans ranks `lo..lo + len` at `first_on_rank[start..start + len]` (`usize::MAX`:
        // no member on that rank). One allocation, and a lookup is an index, not a hash probe.
        let mut rank_spans: Vec<(usize, usize, usize)> = Vec::with_capacity(members.len());
        let mut first_on_rank: Vec<usize> = Vec::new();
        for c in 0..members.len() {
            let m = &members[c];
            let start = first_on_rank.len();
            let Some((lo, hi)) =
                m.iter()
                    .map(|&v| nodes[v].rank)
                    .fold(None, |span, r| match span {
                        None => Some((r, r)),
                        Some((lo, hi)) => Some((r.min(lo), r.max(hi))),
                    })
            else {
                rank_spans.push((0, start, 0));
                continue;
            };
            first_on_rank.resize(start + (hi - lo + 1), usize::MAX);
            for &v in m {
                let slot = &mut first_on_rank[start + nodes[v].rank - lo];
                if *slot == usize::MAX {
                    *slot = v;
                }
            }
            rank_spans.push((lo, start, hi - lo + 1));
        }
        let on_rank = |it: Item, r: usize| match it {
            Item::Cluster(c) => {
                let (lo, start, len) = rank_spans[c];
                r.checked_sub(lo)
                    .filter(|&d| d < len)
                    .map(|d| first_on_rank[start + d])
                    .filter(|&v| v != usize::MAX)
            }
            Item::Node(v) => (nodes[v].rank == r).then_some(v),
        };
        let left_of = |a: Item, b: Item, ba: [f32; 4], bb: [f32; 4]| {
            for &u in item_nodes(a) {
                if let Some(w) = on_rank(b, nodes[u].rank) {
                    return pos[u] < pos[w];
                }
            }
            ba[0] + ba[2] <= bb[0] + bb[2]
        };
        // Sibling nodes grouped by parent cluster (0 = top-level, c + 1 = inside cluster c).
        let bucket = |p: Option<usize>| p.map_or(0, |c| c + 1);
        let parent_buckets = g.clusters.len() + 1;
        let nodes_by_parent: Csr<usize> = Csr::build(parent_buckets, |w| {
            for v in 0..n {
                w.push(bucket(g.node_cluster[v]), v);
            }
        });
        // Precomputed node bounds in layout axes; only x edges `[0]` and `[2]` refresh when a
        // pass moves nodes (y ranks, sizes, and self-loop pads stay fixed).
        let mut node_rects: Vec<[f32; 4]> = nodes
            .iter()
            .zip(&x)
            .enumerate()
            .map(|(v, (node, &cx))| {
                let cy = y[node.rank];
                let p = pad_of(v);
                [
                    cx - node.size[0] / 2.0 - p[0],
                    cy - node.size[1] / 2.0 - p[1],
                    cx + node.size[0] / 2.0 + p[2],
                    cy + node.size[1] / 2.0 + p[3],
                ]
            })
            .collect();
        // Flat CSR of `(node, edge)` dummy nodes per rank in exact `layers[r]` order so box
        // deflection skips real nodes without scanning full layers.
        let dummies_by_rank: Csr<(usize, usize)> = if nodes.len() > n && layers.len() > 0 {
            let mut offsets = Vec::with_capacity(layers.len() + 1);
            let mut entries = Vec::with_capacity(nodes.len() - n);
            offsets.push(0);
            for layer in layers.iter() {
                for &v in layer {
                    if v < n {
                        continue;
                    }
                    let Kind::Dummy(e, _) = nodes[v].kind else {
                        continue;
                    };
                    entries.push((v, e));
                }
                offsets.push(entries.len());
            }
            Csr { offsets, entries }
        } else {
            Csr::new()
        };
        let mut boxes = vec![[0.0f32; 4]; g.clusters.len()];
        fill_boxes(&node_rects, &mut boxes);
        let mut clusters_by_parent: Csr<(usize, [f32; 4])> = Csr::new();
        let mut shift = vec![0.0f32; nodes.len()];
        for _ in 0..12 {
            clusters_by_parent.rebuild(parent_buckets, |w| {
                for c in 0..g.clusters.len() {
                    if boxes[c][0] <= boxes[c][2] {
                        w.push(bucket(g.clusters[c].parent), (c, boxes[c]));
                    }
                }
            });
            shift.fill(0.0);
            let mut moved = false;
            let mut push_pair = |a: Item, ba: [f32; 4], b: Item, bb: [f32; 4]| {
                if ba[1] >= bb[3] || bb[1] >= ba[3] {
                    return;
                }
                let ((l, bl), (r, br)) = if left_of(a, b, ba, bb) {
                    ((a, ba), (b, bb))
                } else {
                    ((b, bb), (a, ba))
                };
                let d = bl[2] + sp.node / 2.0 - br[0];
                if d > 0.5 {
                    // Streaming in, nodes only move on along their ranks, so the right one makes the room.
                    let (back, on) = if held.is_some() {
                        (0.0, d)
                    } else {
                        (d / 2.0, d / 2.0)
                    };
                    item_nodes(l).iter().for_each(|&v| shift[v] -= back);
                    item_nodes(r).iter().for_each(|&v| shift[v] += on);
                    moved = true;
                }
            };
            for p in 0..clusters_by_parent.len() {
                let siblings = &clusters_by_parent[p];
                if siblings.is_empty() {
                    continue;
                }
                for i in 0..siblings.len() {
                    let (ca, ba) = siblings[i];
                    for &(cb, bb) in &siblings[i + 1..] {
                        push_pair(Item::Cluster(ca), ba, Item::Cluster(cb), bb);
                    }
                    for &v in &nodes_by_parent[p] {
                        push_pair(Item::Cluster(ca), ba, Item::Node(v), node_rects[v]);
                    }
                }
            }
            // A long edge passing a subgraph it isn't in goes around its box, as dagre's border
            // nodes make it: its points on the subgraph's ranks, and one rank either side so the
            // curve doesn't cut a corner, move out past the box's nearer side.
            if !dummies_by_rank.entries.is_empty() {
                for (c, b) in boxes.iter().enumerate().filter(|(_, b)| b[0] <= b[2]) {
                    let r_lo = first[c].saturating_sub(1);
                    let r_end = last[c].saturating_add(2).min(dummies_by_rank.len());
                    let (lo, hi) = (b[0] - sp.node / 2.0, b[2] + sp.node / 2.0);
                    let mid = (b[0] + b[2]) / 2.0;
                    for r in r_lo..r_end {
                        let dummies = &dummies_by_rank[r];
                        if dummies.is_empty() {
                            continue;
                        }
                        let anchor = on_rank(Item::Cluster(c), r).map(|w| pos[w]);
                        for &(v, e) in dummies {
                            if x[v] <= lo || x[v] >= hi {
                                continue;
                            }
                            let edge = &g.edges[e];
                            if [edge.from, edge.to]
                                .iter()
                                .any(|&u| chains.contains(node_chains[u], c))
                            {
                                continue;
                            }
                            let left = match anchor {
                                Some(w) => pos[v] < w,
                                None => x[v] < mid,
                            };
                            shift[v] += if left { lo - x[v] } else { hi - x[v] };
                            moved = true;
                        }
                    }
                }
            }
            if !moved {
                break;
            }
            for (xv, s) in x.iter_mut().zip(&shift) {
                *xv += s;
            }
            for (layer, sep) in layers.iter().zip(seps.iter()) {
                let targets = layer.iter().map(|&v| (x[v], 1.0, floor(v)));
                let placed = solver.solve(targets, sep);
                for (&v, &p) in layer.iter().zip(placed) {
                    x[v] = p;
                }
            }
            for (v, ((r, node), &cx)) in node_rects.iter_mut().zip(&nodes).zip(&x).enumerate() {
                let half_w = node.size[0] / 2.0;
                let p = pad_of(v);
                r[0] = cx - half_w - p[0];
                r[2] = cx + half_w + p[2];
            }
            fill_boxes(&node_rects, &mut boxes);
        }
        (boxes, node_rects)
    } else {
        (Vec::new(), Vec::new())
    };

    // 9. Normalise to the origin.
    let mut lo = [f32::MAX, f32::MAX];
    if !node_rects.is_empty() {
        for r in &node_rects {
            lo = [lo[0].min(r[0]), lo[1].min(r[1])];
        }
    } else {
        for (v, node) in nodes.iter().enumerate() {
            let p = pad_of(v);
            lo = [
                lo[0].min(x[v] - node.size[0] / 2.0 - p[0]),
                lo[1].min(y[node.rank] - node.size[1] / 2.0 - p[1]),
            ];
        }
    }
    for b in boxes.iter().filter(|b| b[0] <= b[2]) {
        lo = [lo[0].min(b[0]), lo[1].min(b[1])];
    }
    if lo[0] == f32::MAX {
        lo = [0.0, 0.0];
    }
    if held.is_some() {
        // Streaming in, the last layout's axes stay put, and the drawing keeps its corner (see
        // [`steady::origin`]).
        lo = [0.0, 0.0];
    }
    let at = |v: usize| [x[v] - lo[0], y[nodes[v].rank] - lo[1]];
    let centers = (0..n).map(at).collect();
    let mut paths = Vec::with_capacity(g.edges.len());
    let mut labels = Vec::with_capacity(g.edges.len());
    for (i, e) in g.edges.iter().enumerate() {
        if e.from == e.to {
            paths.push(vec![at(e.from)]);
            let swap = |p: [f32; 2]| if g.across { [p[1], p[0]] } else { p };
            labels.push(loops.get(i).copied().flatten().zip(e.label).map(|(slot, b)| {
                swap(label_center(swap(at(e.from)), swap(g.sizes[e.from]), slot, swap(b)))
            }));
            continue;
        }
        let mut pts: Vec<[f32; 2]> = edge_chain[i].iter().map(|&v| at(v)).collect();
        labels.push(
            edge_chain[i]
                .iter()
                .find(|&&v| matches!(nodes[v].kind, Kind::Dummy(_, true)))
                .map(|&v| at(v)),
        );
        if reversed[i] {
            pts.reverse();
        }
        paths.push(pts);
    }
    let clusters = boxes
        .iter()
        .map(|b| {
            if b[0] <= b[2] {
                [b[0] - lo[0], b[1] - lo[1], b[2] - lo[0], b[3] - lo[1]]
            } else {
                [0.0; 4]
            }
        })
        .collect();
    let memo = Memo {
        rank,
        along: (0..n).map(|v| Some(x[v] - lo[0])).collect(),
        depth: y.iter().map(|d| d - lo[1]).collect(),
        ..Memo::default()
    };
    Some((
        Placed {
            centers,
            paths,
            labels,
            loops,
            clusters,
        },
        memo,
    ))
}

/// Two-array compressed sparse row (CSR) table storing `len()` buckets in exact insertion order
/// across one `offsets` array (`len() + 1` when non-empty) and one flat `entries` array.
pub(crate) struct Csr<T> {
    offsets: Vec<usize>,
    entries: Vec<T>,
}

/// Two-pass writer passed to [`Csr::build`] and [`Csr::rebuild`]: counts bucket lengths on the
/// first pass and scatters entries directly into their final slots on the second.
pub(crate) struct CsrBuilder<T> {
    offsets: Vec<usize>,
    entries: Vec<T>,
}

impl<T> Csr<T> {
    pub(crate) const fn new() -> Self {
        Self {
            offsets: Vec::new(),
            entries: Vec::new(),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl<T: Copy + Default> Csr<T> {
    /// Builds a CSR table with `buckets` rows. `visit` is invoked once to count per-bucket
    /// lengths and, when at least one entry is emitted, a second time to fill the flat buffer;
    /// both passes must push the same `(bucket, value)` sequence.
    pub(crate) fn build(buckets: usize, visit: impl FnMut(&mut CsrBuilder<T>)) -> Self {
        let mut csr = Self::new();
        csr.rebuild(buckets, visit);
        csr
    }

    /// Replaces `self` with `buckets` rows while reusing the existing `offsets` and `entries`
    /// allocations. `visit` is called once to count and a second time when any entry is emitted;
    /// both passes must push the same `(bucket, value)` sequence.
    pub(crate) fn rebuild(&mut self, buckets: usize, mut visit: impl FnMut(&mut CsrBuilder<T>)) {
        self.offsets.clear();
        self.entries.clear();
        if buckets == 0 {
            return;
        }
        self.offsets.resize(buckets + 1, 0);
        let mut builder = CsrBuilder {
            offsets: std::mem::take(&mut self.offsets),
            entries: std::mem::take(&mut self.entries),
        };
        visit(&mut builder);
        for i in 1..=buckets {
            builder.offsets[i] += builder.offsets[i - 1];
        }
        let total = builder.offsets[buckets];
        if total > 0 {
            builder.entries.resize(total, T::default());
            visit(&mut builder);
            builder.offsets.copy_within(0..buckets, 1);
            builder.offsets[0] = 0;
        }
        self.offsets = builder.offsets;
        self.entries = builder.entries;
    }
}

impl<T> std::ops::Index<usize> for Csr<T> {
    type Output = [T];

    #[inline]
    fn index(&self, bucket: usize) -> &Self::Output {
        &self.entries[self.offsets[bucket]..self.offsets[bucket + 1]]
    }
}

impl<T: Copy> CsrBuilder<T> {
    #[inline]
    pub(crate) fn push(&mut self, bucket: usize, value: T) {
        if self.entries.is_empty() {
            self.offsets[bucket + 1] += 1;
        } else {
            let slot = &mut self.offsets[bucket];
            self.entries[*slot] = value;
            *slot += 1;
        }
    }
}

#[cfg(test)]
#[path = "layered_tests.rs"]
mod tests;
