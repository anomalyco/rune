//! Within-layer ordering and crossing minimisation for [`super::layered`]: DFS seed order,
//! barycentre sweeps that keep subgraphs contiguous, consistent sibling cluster order across
//! layers, and order preservation while a diagram streams in.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use super::layered::{Csr, LGraph};
use super::steady::Memo;

const NO_CLUSTER: u32 = u32::MAX;
const FX_MUL: u64 = 0xf135_7aea_2e62_a9c5;

/// Fast non-cryptographic hasher for internal `(cluster_a, cluster_b)` index pairs in
/// `0..parents.len()`. Kept local so `tools/mermaid-wasm` can compile `layout/` directly without
/// depending on `rune-core`.
#[derive(Default)]
struct PairHasher(u64);

impl Hasher for PairHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = self.0.wrapping_add(u64::from(b)).wrapping_mul(FX_MUL);
        }
    }

    #[inline]
    fn write_u32(&mut self, i: u32) {
        self.0 = self.0.wrapping_add(u64::from(i)).wrapping_mul(FX_MUL);
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0.rotate_left(26)
    }
}

#[derive(Clone, Copy)]
struct Group {
    key: f32,
    ord: u32,
    cluster: u32,
    start: u32,
    len: u32,
}

#[derive(Clone, Copy)]
struct HeldGroup {
    ord: u32,
    cluster: u32,
    start: u32,
    len: u32,
}

/// Scratch buffers reused across every layer, sweep, and [`align_clusters`] call in one
/// [`order_layers`] pass so grouping and alignment avoid per-layer allocations and SipHash builds.
struct OrderScratch {
    items: Vec<(usize, f32)>,
    work: Vec<(usize, f32)>,
    item_group: Vec<u32>,
    groups: Vec<Group>,
    flat: Vec<u64>,
    cluster_slot: Vec<u32>,
    slots: Vec<u32>,
    held: Vec<HeldGroup>,
    lead: HashMap<(u32, u32), i32, BuildHasherDefault<PairHasher>>,
    mean: Vec<(f32, usize)>,
    present: Vec<bool>,
    seen_layer: Vec<usize>,
    behind: Vec<i32>,
    rank: Vec<f32>,
}

/// All layers packed contiguously into one `nodes` buffer sliced by `offs` (`ranks + 1`, or empty
/// when `ranks == 0`). Because each node's rank is fixed throughout ordering, every rank slice
/// keeps its length across sweeps.
pub(super) struct FlatLayers {
    pub(super) nodes: Vec<usize>,
    pub(super) offs: Vec<usize>,
}

impl FlatLayers {
    pub(super) fn len(&self) -> usize {
        self.offs.len().saturating_sub(1)
    }

    pub(super) fn iter(&self) -> impl ExactSizeIterator<Item = &[usize]> {
        self.offs.windows(2).map(|w| &self.nodes[w[0]..w[1]])
    }
}

impl std::ops::Index<usize> for FlatLayers {
    type Output = [usize];

    #[inline]
    fn index(&self, rank: usize) -> &Self::Output {
        &self.nodes[self.offs[rank]..self.offs[rank + 1]]
    }
}

impl std::ops::IndexMut<usize> for FlatLayers {
    #[inline]
    fn index_mut(&mut self, rank: usize) -> &mut Self::Output {
        &mut self.nodes[self.offs[rank]..self.offs[rank + 1]]
    }
}

/// Orders `graph.nodes` within their `ranks` layers, keeping subgraphs contiguous and minimising
/// edge crossings, then holds previously placed nodes to their prior order when streaming (`held`).
pub(super) fn order_layers(
    graph: LGraph<'_>,
    n: usize,
    ranks: usize,
    node_chains: &[&[usize]],
    parents: &[Option<usize>],
    turned: bool,
    held: Option<&Memo>,
) -> FlatLayers {
    if ranks == 0 {
        return FlatLayers {
            nodes: Vec::new(),
            offs: Vec::new(),
        };
    }
    let mut offs = vec![0usize; ranks + 1];
    for node in graph.nodes {
        offs[node.rank + 1] += 1;
    }
    for r in 1..=ranks {
        offs[r] += offs[r - 1];
    }
    let mut buf = vec![0usize; graph.nodes.len()];
    let mut seen = vec![false; graph.nodes.len()];
    let mut stack = Vec::new();
    for root in 0..n {
        if seen[root] {
            continue;
        }
        stack.push(root);
        while let Some(v) = stack.pop() {
            if std::mem::replace(&mut seen[v], true) {
                continue;
            }
            let slot = &mut offs[graph.nodes[v].rank];
            buf[*slot] = v;
            *slot += 1;
            stack.extend(graph.succs[v].iter().rev().copied());
        }
    }
    for (v, &s) in seen.iter().enumerate() {
        if !s {
            let slot = &mut offs[graph.nodes[v].rank];
            buf[*slot] = v;
            *slot += 1;
        }
    }
    offs.copy_within(0..ranks, 1);
    offs[0] = 0;
    let max_layer = offs.windows(2).map(|w| w[1] - w[0]).max().unwrap_or(0);
    let mut layers = FlatLayers { nodes: buf, offs };
    let mut scratch = OrderScratch::new(max_layer, parents.len());
    for r in 0..ranks {
        scratch.grouped_by_index(&mut layers[r], node_chains, false);
    }
    align_clusters(&mut layers, node_chains, parents, &mut scratch);
    // One set of scratch buffers for every crossing count and sweep below.
    let mut pos = vec![0usize; graph.nodes.len()];
    let (mut edges, mut bit) = (Vec::new(), Vec::new());
    let mut best_x = crossings_with(&layers, graph.succs, &mut pos, &mut edges, &mut bit);
    if best_x > 0 {
        let mut best = layers.nodes.clone();
        let mut prev_cycle = layers.nodes.clone();
        // `crossings_with` above and at the end of every sweep refills `pos` for the current
        // `layers`. Each down/up sweep depends only on `layers.nodes`, so returning to
        // `prev_cycle` after a full `(down, up)` pair repeats only states already scored.
        for it in 0u8..16 {
            let down = it & 1 == 0;
            for step in 0..ranks.saturating_sub(1) {
                let r = if down { step + 1 } else { ranks - 2 - step };
                let layer = &mut layers[r];
                if layer.len() <= 1 {
                    continue;
                }
                scratch.items.clear();
                scratch.items.extend(layer.iter().enumerate().map(|(i, &v)| {
                    let nb = if down { &graph.preds[v] } else { &graph.succs[v] };
                    let key = if nb.is_empty() {
                        i as f32
                    } else {
                        nb.iter().map(|&u| pos[u] as f32).sum::<f32>() / nb.len() as f32
                    };
                    (v, key)
                }));
                scratch.sort_layer(layer, node_chains, false);
                for (i, &v) in layer.iter().enumerate() {
                    pos[v] = i;
                }
            }
            align_clusters(&mut layers, node_chains, parents, &mut scratch);
            let x = crossings_with(&layers, graph.succs, &mut pos, &mut edges, &mut bit);
            if x < best_x {
                best_x = x;
                best.copy_from_slice(&layers.nodes);
                if best_x == 0 {
                    break;
                }
            }
            if !down {
                if layers.nodes == prev_cycle {
                    break;
                }
                prev_cycle.copy_from_slice(&layers.nodes);
            }
        }
        layers.nodes = best;
    }
    // Turning rightward ranks down (or leftward ranks up) is a rotation,
    // not a transpose. A lane below the chain must end up on its left,
    // otherwise its label has to travel through the chain. Apply this
    // before restoring the positions held by a previous streaming build.
    if turned {
        for r in 0..ranks {
            layers[r].reverse();
        }
    }
    if let Some(m) = held {
        hold_order(&mut layers, m, n, node_chains, &mut scratch);
        align_clusters(&mut layers, node_chains, parents, &mut scratch);
    }
    layers
}

/// While a diagram streams in, the nodes laid out last time keep their order along each rank;
/// the rest keep the places the sweeps gave them.
fn hold_order(
    layers: &mut FlatLayers,
    m: &Memo,
    n: usize,
    chains: &[&[usize]],
    scratch: &mut OrderScratch,
) {
    let along = |v: usize| m.along.get(v).copied().flatten().filter(|_| v < n);
    let mut slots = Vec::new();
    let mut kept = Vec::new();
    for r in 0..layers.len() {
        let layer = &mut layers[r];
        slots.clear();
        slots.extend((0..layer.len()).filter(|&i| along(layer[i]).is_some()));
        kept.clear();
        kept.extend(slots.iter().enumerate().map(|(ord, &i)| (ord, layer[i])));
        crate::sort::small_sort_unstable_by(&mut kept, |a, b| {
            along(a.1)
                .unwrap_or(0.0)
                .total_cmp(&along(b.1).unwrap_or(0.0))
                .then_with(|| a.0.cmp(&b.0))
                .is_lt()
        });
        for (&i, &(_, v)) in slots.iter().zip(&kept) {
            layer[i] = v;
        }
        scratch.grouped_by_index(layer, chains, false);
    }
}

fn fill_positions(layers: &FlatLayers, pos: &mut [usize]) {
    pos.fill(0);
    for layer in layers.iter() {
        for (i, &v) in layer.iter().enumerate() {
            pos[v] = i;
        }
    }
}

/// Each node's index within its layer.
pub(super) fn positions(layers: &FlatLayers, len: usize) -> Vec<usize> {
    let mut pos = vec![0; len];
    fill_positions(layers, &mut pos);
    pos
}

impl OrderScratch {
    fn new(max_layer: usize, clusters: usize) -> Self {
        debug_assert!(max_layer < NO_CLUSTER as usize);
        debug_assert!(clusters < NO_CLUSTER as usize);
        let cap = if max_layer > 1 { max_layer } else { 0 };
        let cluster_cap = if clusters > 0 { cap } else { 0 };
        Self {
            items: Vec::with_capacity(cap),
            work: Vec::with_capacity(cluster_cap),
            item_group: Vec::with_capacity(cluster_cap),
            groups: Vec::with_capacity(cluster_cap),
            flat: Vec::new(),
            cluster_slot: vec![NO_CLUSTER; clusters],
            slots: Vec::new(),
            held: Vec::new(),
            lead: HashMap::default(),
            mean: Vec::new(),
            present: Vec::new(),
            seen_layer: Vec::new(),
            behind: Vec::new(),
            rank: Vec::new(),
        }
    }

    fn grouped_by_index(&mut self, layer: &mut [usize], chains: &[&[usize]], use_rank: bool) {
        if layer.len() <= 1 || (!use_rank && self.cluster_slot.is_empty()) {
            return;
        }
        self.items.clear();
        self.items.extend(layer.iter().enumerate().map(|(i, &v)| (v, i as f32)));
        self.sort_layer(layer, chains, use_rank);
    }

    /// Sorts `layer` in place by the `(node, key)` pairs in `self.items`, keeping each cluster's
    /// members together at their members' mean key, recursively. When `use_rank` is true, the
    /// clusters among each group's items then trade places into `self.rank` order while loose
    /// nodes keep theirs.
    fn sort_layer(&mut self, layer: &mut [usize], chains: &[&[usize]], use_rank: bool) {
        let len = layer.len();
        debug_assert_eq!(self.items.len(), len);
        if len <= 1 {
            return;
        }
        if self.cluster_slot.is_empty() {
            debug_assert!(len <= u32::MAX as usize);
            let items = &self.items[..len];
            if items.is_sorted_by_key(|&(_, key)| crate::sort::f32_sort_key(key)) {
                for (dst, &(v, _)) in layer.iter_mut().zip(items) {
                    *dst = v;
                }
                return;
            }
            let mut inline = [0u64; 32];
            let keys = if len <= inline.len() {
                &mut inline[..len]
            } else {
                self.flat.resize(len, 0);
                &mut self.flat[..len]
            };
            for (i, (slot, &(_, key))) in keys.iter_mut().zip(items).enumerate() {
                *slot = (u64::from(crate::sort::f32_sort_key(key)) << 32) | (i as u64);
            }
            crate::sort::sort_u64(keys);
            for (dst, &packed) in layer.iter_mut().zip(keys.iter()) {
                *dst = items[(packed & 0xFFFF_FFFF) as usize].0;
            }
            return;
        }
        self.work.resize(len, (0, 0.0));
        self.item_group.resize(len, 0);
        self.groups.clear();
        self.sort_grouped_range(0, len, 0, chains, use_rank);
        for (dst, &(v, _)) in layer.iter_mut().zip(&self.items[..len]) {
            *dst = v;
        }
    }

    fn sort_grouped_range(
        &mut self,
        start: usize,
        end: usize,
        depth: usize,
        chains: &[&[usize]],
        use_rank: bool,
    ) {
        if end - start <= 1 {
            return;
        }
        let g_base = self.groups.len();
        for i in start..end {
            let v = self.items[i].0;
            let local = if let Some(&c) = chains[v].get(depth) {
                let slot = self.cluster_slot[c];
                if slot == NO_CLUSTER {
                    let idx = (self.groups.len() - g_base) as u32;
                    self.cluster_slot[c] = idx;
                    self.groups.push(Group {
                        key: 0.0,
                        ord: idx,
                        cluster: c as u32,
                        start: 0,
                        len: 1,
                    });
                    idx
                } else {
                    self.groups[g_base + slot as usize].len += 1;
                    slot
                }
            } else {
                let idx = (self.groups.len() - g_base) as u32;
                self.groups.push(Group {
                    key: 0.0,
                    ord: idx,
                    cluster: NO_CLUSTER,
                    start: 0,
                    len: 1,
                });
                idx
            };
            self.item_group[i] = local;
        }
        let g_end = self.groups.len();
        // Reset touched cluster slots before recursing so nested levels (even in a cyclic chain)
        // observe an empty table, and convert member counts into contiguous slice offsets.
        let mut cursor = start as u32;
        for g in &mut self.groups[g_base..g_end] {
            if g.cluster != NO_CLUSTER {
                self.cluster_slot[g.cluster as usize] = NO_CLUSTER;
            }
            g.start = cursor;
            cursor += g.len;
            g.len = 0;
        }
        for i in start..end {
            let it = self.items[i];
            let g = &mut self.groups[g_base + self.item_group[i] as usize];
            self.work[(g.start + g.len) as usize] = it;
            g.len += 1;
            g.key += it.1;
        }
        self.items[start..end].copy_from_slice(&self.work[start..end]);
        for gi in g_base..g_end {
            let g = self.groups[gi];
            self.groups[gi].key = g.key / g.len as f32;
            if g.cluster != NO_CLUSTER && g.len > 1 {
                let gs = g.start as usize;
                self.sort_grouped_range(gs, gs + g.len as usize, depth + 1, chains, use_rank);
            }
        }
        crate::sort::small_sort_unstable_by(&mut self.groups[g_base..g_end], |a, b| {
            a.key.total_cmp(&b.key).then_with(|| a.ord.cmp(&b.ord)).is_lt()
        });
        if use_rank {
            self.slots.clear();
            self.held.clear();
            for i in g_base..g_end {
                let g = self.groups[i];
                if g.cluster != NO_CLUSTER {
                    let ord = self.slots.len() as u32;
                    self.slots.push(i as u32);
                    self.held.push(HeldGroup {
                        ord,
                        cluster: g.cluster,
                        start: g.start,
                        len: g.len,
                    });
                }
            }
            if self.held.len() > 1 {
                let rank = &self.rank;
                crate::sort::small_sort_unstable_by(&mut self.held, |a, b| {
                    rank[a.cluster as usize]
                        .total_cmp(&rank[b.cluster as usize])
                        .then_with(|| a.ord.cmp(&b.ord))
                        .is_lt()
                });
                for (&slot, &h) in self.slots.iter().zip(&self.held) {
                    let g = &mut self.groups[slot as usize];
                    g.cluster = h.cluster;
                    g.start = h.start;
                    g.len = h.len;
                }
            }
        }
        let mut out = start;
        for g in &self.groups[g_base..g_end] {
            let gs = g.start as usize;
            let gl = g.len as usize;
            self.work[out..out + gl].copy_from_slice(&self.items[gs..gs + gl]);
            out += gl;
        }
        self.items[start..end].copy_from_slice(&self.work[start..end]);
        self.groups.truncate(g_base);
    }
}

/// Puts sibling clusters in one order on every layer, the one most layers already agree on.
/// Sweeps order each layer alone, so two subgraphs could swap from one layer to the next and
/// their boxes, each spanning all its layers, would overlap whatever positions follow.
fn align_clusters(
    layers: &mut FlatLayers,
    chains: &[&[usize]],
    parents: &[Option<usize>],
    scratch: &mut OrderScratch,
) {
    let k = parents.len();
    if k < 2 {
        return;
    }
    // Sparse lead[(a, b)] for a < b: layers where a precedes b minus those where b precedes a.
    scratch.lead.clear();
    scratch.mean.clear();
    scratch.mean.resize(k, (0.0, 0));
    scratch.present.resize(k, false);
    scratch.seen_layer.clear();
    scratch.seen_layer.reserve(k);
    for layer in layers.iter() {
        let denom = layer.len().max(1) as f32;
        for (i, &v) in layer.iter().enumerate() {
            for &c in chains[v] {
                if !scratch.present[c] {
                    scratch.present[c] = true;
                    scratch.seen_layer.push(c);
                }
                scratch.mean[c].0 += i as f32 / denom;
                scratch.mean[c].1 += 1;
            }
        }
        for (idx, &a) in scratch.seen_layer.iter().enumerate() {
            let pa = parents[a];
            for &b in &scratch.seen_layer[idx + 1..] {
                if parents[b] == pa {
                    let (key, delta) = if a < b {
                        ((a as u32, b as u32), 1)
                    } else {
                        ((b as u32, a as u32), -1)
                    };
                    *scratch.lead.entry(key).or_insert(0) += delta;
                }
            }
        }
        for &c in &scratch.seen_layer {
            scratch.present[c] = false;
        }
        scratch.seen_layer.clear();
    }
    scratch.behind.clear();
    scratch.behind.resize(k, 0);
    for (&(a, b), &v) in &scratch.lead {
        if v > 0 {
            scratch.behind[a as usize] -= 1;
            scratch.behind[b as usize] += 1;
        } else if v < 0 {
            scratch.behind[a as usize] += 1;
            scratch.behind[b as usize] -= 1;
        }
    }
    // Siblings that come after more of the others sort later; where layers tie, mean place decides.
    let behind = &scratch.behind;
    let mean = &scratch.mean;
    scratch.rank.clear();
    scratch.rank.extend((0..k).map(|c| {
        behind[c] as f32 + 0.5 * mean[c].0 / mean[c].1.max(1) as f32
    }));
    for r in 0..layers.len() {
        scratch.grouped_by_index(&mut layers[r], chains, true);
    }
}

#[cfg(test)]
pub(super) fn crossings(layers: &FlatLayers, succs: &Csr<usize>) -> usize {
    let mut pos = vec![0usize; succs.len()];
    crossings_with(layers, succs, &mut pos, &mut Vec::new(), &mut Vec::new())
}

/// [`crossings`] into caller scratch: `pos` (one slot per node, unconditionally refilled with
/// each node's place in `layers` before scanning, relied on by [`order_layers`]), `edges` (packed
/// as `(pos[u] << 32) | pos[v]`), and `bit`, so the sweeps' repeated counts reuse three buffers
/// instead of allocating them on every call.
fn crossings_with(
    layers: &FlatLayers,
    succs: &Csr<usize>,
    pos: &mut [usize],
    edges: &mut Vec<u64>,
    bit: &mut Vec<usize>,
) -> usize {
    debug_assert!(pos.len() <= u32::MAX as usize);
    fill_positions(layers, pos);
    let mut total = 0;
    for layer in layers.iter() {
        edges.clear();
        for &v in layer {
            let pv = (pos[v] as u64) << 32;
            for &w in &succs[v] {
                edges.push(pv | (pos[w] as u64));
            }
        }
        if edges.len() <= 32 {
            for (i, &a) in edges.iter().enumerate() {
                let (au, av) = (a >> 32, a & 0xFFFF_FFFF);
                for &b in &edges[i + 1..] {
                    let (bu, bv) = (b >> 32, b & 0xFFFF_FFFF);
                    if (au < bu && av > bv) || (au > bu && av < bv) {
                        total += 1;
                    }
                }
            }
            continue;
        }
        // Barth-Junger-Mutzel inversion count over packed `(u, v)` sorted ascending: edges with
        // the same `u` appear in non-decreasing `v` order, so they never count as crossing.
        crate::sort::sort_u64(edges);
        let m = edges
            .iter()
            .map(|&e| (e & 0xFFFF_FFFF) as usize)
            .max()
            .unwrap_or(0)
            + 1;
        bit.clear();
        bit.resize(m + 1, 0);
        for (seen, &e) in edges.iter().enumerate() {
            let y = (e & 0xFFFF_FFFF) as usize;
            let mut le = 0usize;
            let mut idx = y + 1;
            while idx > 0 {
                le += bit[idx];
                idx &= idx - 1;
            }
            total += seen - le;
            let mut idx = y + 1;
            while idx <= m {
                bit[idx] += 1;
                idx += idx.isolate_lowest_one();
            }
        }
    }
    total
}
