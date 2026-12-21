//! Pack each layer and pull its nodes toward their neighbours without breaking spacing or streaming floors.

use super::super::order::FlatLayers;
use super::{Graph, Kind, LGraph, LNode, Spacing};

/// Minimum centre-to-centre separations between consecutive nodes in each layer, packed
/// contiguously into one `data` buffer sliced by `offs` (`ranks + 1`, or empty when
/// `ranks == 0`).
pub(super) struct FlatSeps {
    data: Vec<f32>,
    offs: Vec<usize>,
}

impl FlatSeps {
    #[inline]
    pub(super) fn row(&self, r: usize) -> &[f32] {
        &self.data[self.offs[r]..self.offs[r + 1]]
    }

    #[inline]
    pub(super) fn iter(&self) -> impl ExactSizeIterator<Item = &[f32]> {
        self.offs.windows(2).map(|w| &self.data[w[0]..w[1]])
    }
}

pub(super) fn positions(
    g: &Graph,
    sp: &Spacing,
    graph: LGraph<'_>,
    layers: &FlatLayers,
    node_chains: &[&[usize]],
    pad: &[[f32; 4]],
    floor: impl Fn(usize) -> Option<f32>,
    solver: &mut Solver,
) -> (Vec<f32>, FlatSeps) {
    let ranks = layers.len();
    // 5. Positions along layers: pack, then pull each node toward its neighbours.
    let seps = if ranks == 0 {
        FlatSeps { data: Vec::new(), offs: Vec::new() }
    } else {
        let total: usize = layers.iter().map(|l| l.len().saturating_sub(1)).sum();
        let mut data = Vec::with_capacity(total);
        let mut offs = Vec::with_capacity(ranks + 1);
        offs.push(0);
        for layer in layers.iter() {
            for w in layer.windows(2) {
                let (a, b) = (&graph.nodes[w[0]], &graph.nodes[w[1]]);
                let real = |v: &LNode| matches!(v.kind, Kind::Real(_) | Kind::Dummy(_, true));
                let gap = if real(a) && real(b) { sp.node } else { sp.node / 2.0 };
                let (ca, cb) = (node_chains[w[0]], node_chains[w[1]]);
                let common = ca.iter().zip(cb).take_while(|(x, y)| x == y).count();
                let closing = (ca.len() - common) as f32 * sp.cluster;
                let opening: f32 = cb[common..].iter().map(|&c| sp.cluster + g.clusters[c].lead[0]).sum();
                let pad_a = pad.get(w[0]).map_or(0.0, |p| p[2]);
                let pad_b = pad.get(w[1]).map_or(0.0, |p| p[0]);
                data.push((a.size[0] + b.size[0]) / 2.0 + pad_a + pad_b + gap + closing + opening);
            }
            offs.push(data.len());
        }
        FlatSeps { data, offs }
    };
    let mut x = vec![0.0f32; graph.nodes.len()];
    for (layer, sep) in layers.iter().zip(seps.iter()) {
        let mut at = 0.0;
        for (i, &v) in layer.iter().enumerate() {
            if i > 0 {
                at += sep[i - 1];
            }
            x[v] = at;
        }
    }
    let weight = |v: &LNode| match v.kind {
        Kind::Real(_) => 1.0,
        Kind::Dummy(..) => 4.0,
    };
    for it in 0..24 {
        for step in 0..ranks {
            let r = if it % 2 == 0 { step } else { ranks - 1 - step };
            let layer = &layers[r];
            let targets = layer.iter().map(|&v| {
                let node = &graph.nodes[v];
                if let Some(at) = floor(v) {
                    return (at, HOLD, Some(at));
                }
                let preds = if it % 3 != 1 { &graph.preds[v] } else { &[] };
                let succs = if it % 3 != 0 { &graph.succs[v] } else { &[] };
                let count = preds.len() + succs.len();
                if count == 0 {
                    return (x[v], 0.1, None);
                }
                let sum: f32 = preds.iter().chain(succs).map(|&u| x[u]).sum();
                (sum / count as f32, weight(node) * count as f32, None)
            });
            let placed = solver.solve(targets, seps.row(r));
            for (&v, &p) in layer.iter().zip(placed) {
                x[v] = p;
            }
        }
    }
    (x, seps)
}

/// How hard a node streaming in holds its place along its rank against its neighbours' pull
/// (1 for each, 4 for a long edge's point).
const HOLD: f32 = 1000.0;

/// The weight that pins a node to its floor: past any pull or room it is solved with.
const PINNED: f32 = 1e9;

/// Scratch shared by every rank and sweep of one layout.
#[derive(Default)]
pub(super) struct Solver {
    targets: Vec<Target>,
    blocks: Vec<(f32, f32, usize)>,
    placed: Vec<f32>,
}

struct Target {
    aim: f32,
    weight: f32,
    gap: f32,
    floor: Option<f32>,
}

impl Solver {
    /// Closest weighted positions respecting separation and streaming floors.
    pub(super) fn solve(
        &mut self,
        targets: impl Iterator<Item = (f32, f32, Option<f32>)>,
        sep: &[f32],
    ) -> &[f32] {
        // A floor also lifts the floors after it by the room between them.
        self.targets.clear();
        let (mut gap, mut lift) = (0.0, f32::MIN);
        for (i, (aim, weight, floor)) in targets.enumerate() {
            if i > 0 {
                gap += sep[i - 1];
            }
            lift = lift.max(floor.map_or(f32::MIN, |f| f - gap));
            let floor = (lift > f32::MIN).then_some(lift + gap);
            self.targets.push(Target { aim, weight, gap, floor });
        }
        loop {
            self.isotonic();
            // Pin nodes that fell below their floors, then solve around them.
            let mut pinned = false;
            for (target, &x) in self.targets.iter_mut().zip(&self.placed) {
                if let Some(floor) = target.floor
                    && x < floor - 0.01
                    && target.weight < PINNED
                {
                    target.aim = floor;
                    target.weight = PINNED;
                    pinned = true;
                }
            }
            if !pinned {
                return &self.placed;
            }
        }
    }

    /// Pool adjacent violators on the positions less their cumulative gaps.
    fn isotonic(&mut self) {
        self.blocks.clear();
        for t in &self.targets {
            let mut b = (t.aim - t.gap, t.weight.max(1e-3), 1);
            while let Some(&prev) = self.blocks.last() {
                if prev.0 <= b.0 {
                    break;
                }
                self.blocks.pop();
                let total = prev.1 + b.1;
                b = ((prev.0 * prev.1 + b.0 * b.1) / total, total, prev.2 + b.2);
            }
            self.blocks.push(b);
        }
        self.placed.clear();
        for &(mean, _, count) in &self.blocks {
            for _ in 0..count {
                self.placed.push(mean + self.targets[self.placed.len()].gap);
            }
        }
    }
}
