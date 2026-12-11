//! Pack each layer and pull its nodes toward their neighbours without breaking spacing or streaming floors.

use super::{Graph, Kind, LNode, Spacing};

pub(super) fn positions(
    g: &Graph,
    sp: &Spacing,
    nodes: &[LNode],
    layers: &[Vec<usize>],
    node_chains: &[&[usize]],
    floor: impl Fn(usize) -> Option<f32>,
) -> (Vec<f32>, Vec<Vec<f32>>) {
    let ranks = layers.len();
    // 5. Positions along layers: pack, then pull each node toward its neighbours.
    let seps: Vec<Vec<f32>> = layers
        .iter()
        .map(|layer| {
            layer
                .windows(2)
                .map(|w| {
                    let (a, b) = (&nodes[w[0]], &nodes[w[1]]);
                    let real = |v: &LNode| matches!(v.kind, Kind::Real(_) | Kind::Dummy(_, true));
                    let gap = if real(a) && real(b) { sp.node } else { sp.node / 2.0 };
                    let (ca, cb) = (node_chains[w[0]], node_chains[w[1]]);
                    let common = ca.iter().zip(cb).take_while(|(x, y)| x == y).count();
                    let closing = (ca.len() - common) as f32 * sp.cluster;
                    let opening: f32 = cb[common..].iter().map(|&c| sp.cluster + g.clusters[c].lead[0]).sum();
                    (a.size[0] + b.size[0]) / 2.0 + gap + closing + opening
                })
                .collect()
        })
        .collect();
    let mut x = vec![0.0f32; nodes.len()];
    for (layer, sep) in layers.iter().zip(&seps) {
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
        let (use_preds, use_succs) = match it % 3 {
            0 => (true, false),
            1 => (false, true),
            _ => (true, true),
        };
        let order: Vec<usize> = if it % 2 == 0 { (0..ranks).collect() } else { (0..ranks).rev().collect() };
        for r in order {
            let layer = &layers[r];
            let mut want = Vec::with_capacity(layer.len());
            let mut w = Vec::with_capacity(layer.len());
            for &v in layer {
                let node = &nodes[v];
                let mut nb: Vec<usize> = Vec::new();
                if use_preds {
                    nb.extend(&node.preds);
                }
                if use_succs {
                    nb.extend(&node.succs);
                }
                let (aim, pull) = match floor(v) {
                    Some(at) => (at, HOLD),
                    None if nb.is_empty() => (x[v], 0.1),
                    None => (nb.iter().map(|&u| x[u]).sum::<f32>() / nb.len() as f32, weight(node) * nb.len() as f32),
                };
                want.push(aim);
                w.push(pull);
            }
            let placed = isotonic_above(want, w, &seps[r], layer.iter().map(|&v| floor(v)));
            for (&v, p) in layer.iter().zip(placed) {
                x[v] = p;
            }
        }
    }
    (x, seps)
}

/// How hard a node streaming in holds its place along its rank against its neighbours' pull
/// (1 for each, 4 for a long edge's point).
const HOLD: f32 = 1000.0;

/// [`isotonic`], with places some nodes never go below: those that end up below theirs are
/// pinned there, the rest solved again around them.
pub(super) fn isotonic_above(mut want: Vec<f32>, mut w: Vec<f32>, sep: &[f32], floors: impl Iterator<Item = Option<f32>>) -> Vec<f32> {
    // A floor also lifts the floors after it by the room between them.
    let (mut gap, mut lift) = (0.0, f32::MIN);
    let floors: Vec<Option<f32>> = floors
        .enumerate()
        .map(|(i, f)| {
            if i > 0 {
                gap += sep[i - 1];
            }
            lift = lift.max(f.map_or(f32::MIN, |f| f - gap));
            (lift > f32::MIN).then_some(lift + gap)
        })
        .collect();
    loop {
        let placed = isotonic(&want, &w, sep);
        let mut pinned = false;
        for (i, f) in floors.iter().enumerate() {
            if let Some(f) = *f
                && placed[i] < f - 0.01
                && w[i] < PINNED
            {
                (want[i], w[i], pinned) = (f, PINNED, true);
            }
        }
        if !pinned {
            return placed;
        }
    }
}

/// The weight that pins a node to its floor: past any pull or room it is solved with.
const PINNED: f32 = 1e9;

/// The positions closest to `want` (weighted least squares) that keep each neighbour at least
/// `sep` apart, in order: pool-adjacent-violators on the positions less their cumulative gaps.
pub(super) fn isotonic(want: &[f32], w: &[f32], sep: &[f32]) -> Vec<f32> {
    let mut offset = Vec::with_capacity(want.len());
    let mut at = 0.0;
    for i in 0..want.len() {
        if i > 0 {
            at += sep[i - 1];
        }
        offset.push(at);
    }
    let mut blocks: Vec<(f32, f32, usize)> = Vec::new();
    for i in 0..want.len() {
        let mut b = (want[i] - offset[i], w[i].max(1e-3), 1);
        while let Some(&prev) = blocks.last() {
            if prev.0 <= b.0 {
                break;
            }
            blocks.pop();
            let total = prev.1 + b.1;
            b = ((prev.0 * prev.1 + b.0 * b.1) / total, total, prev.2 + b.2);
        }
        blocks.push(b);
    }
    let mut out = Vec::with_capacity(want.len());
    for (mean, _, count) in blocks {
        for _ in 0..count {
            let i = out.len();
            out.push(mean + offset[i]);
        }
    }
    out
}
