//! Break cycles, assign ranks, and split long edges into chains of dummy nodes.

use super::{Csr, GCluster, Graph, Kind, LNode, MAX_DUMMIES, MAX_MINLEN, Memo};

/// Flat CSR table of each cluster's outermost-to-innermost ancestor chain.
pub(super) struct FlatChains {
    offs: Vec<usize>,
    items: Vec<usize>,
}

impl FlatChains {
    /// Builds one contiguous ancestor-chain table matching `draw::ClusterChains` (including its
    /// `clusters.len() + 1` truncation guard for malformed cycles or stems into a cycle).
    pub(super) fn build(clusters: &[GCluster]) -> Self {
        let len = clusters.len();
        if len == 0 {
            return Self { offs: Vec::new(), items: Vec::new() };
        }
        // `0` = unvisited, `usize::MAX` = active on the current walk, `len + 1` = cycle or stem
        // into a cycle (matching a `chain.len() > clusters.len()` guard).
        let mut offs = vec![0usize; len + 1];
        let mut trail = Vec::new();
        for start in 0..len {
            if offs[start + 1] != 0 {
                continue;
            }
            trail.clear();
            let mut cur = Some(start);
            let base = loop {
                let Some(i) = cur else { break 0 };
                if offs[i + 1] != 0 {
                    break offs[i + 1];
                }
                offs[i + 1] = usize::MAX;
                trail.push(i);
                cur = clusters[i].parent;
            };
            if base == usize::MAX || base == len + 1 {
                for &i in &trail {
                    offs[i + 1] = len + 1;
                }
            } else {
                let mut d = base;
                for &i in trail.iter().rev() {
                    d += 1;
                    offs[i + 1] = d;
                }
            }
        }
        for i in 1..=len {
            offs[i] += offs[i - 1];
        }
        let mut items = Vec::with_capacity(offs[len]);
        for c in 0..len {
            let start = items.len();
            let depth = offs[c + 1] - offs[c];
            let mut cur = Some(c);
            for _ in 0..depth {
                let Some(i) = cur else { break };
                items.push(i);
                cur = clusters[i].parent;
            }
            items[start..].reverse();
        }
        Self { offs, items }
    }

    #[cfg(test)]
    fn from_slices(chains: &[Vec<usize>]) -> Self {
        if chains.is_empty() {
            return Self { offs: Vec::new(), items: Vec::new() };
        }
        let mut offs = Vec::with_capacity(chains.len() + 1);
        offs.push(0);
        let total: usize = chains.iter().map(Vec::len).sum();
        let mut items = Vec::with_capacity(total);
        for chain in chains {
            items.extend_from_slice(chain);
            offs.push(items.len());
        }
        Self { offs, items }
    }

    #[inline]
    fn len(&self) -> usize {
        self.offs.len().saturating_sub(1)
    }

    #[inline]
    pub(super) fn depth(&self, c: usize) -> usize {
        self.offs[c + 1] - self.offs[c]
    }

    #[inline]
    pub(super) fn get(&self, cluster: Option<usize>) -> &[usize] {
        cluster.map_or(&[], |c| &self.items[self.offs[c]..self.offs[c + 1]])
    }

    /// Whether `c` lies on `chain` (an outermost-to-innermost chain from this table).
    ///
    /// For acyclic clusters (`depth <= self.len()`), `c` can only sit at index `depth - 1`;
    /// malformed cycles (`depth == self.len() + 1`) fall back to scanning `chain`.
    #[inline]
    pub(super) fn contains(&self, chain: &[usize], c: usize) -> bool {
        let depth = self.depth(c);
        if depth > self.len() {
            return chain.contains(&c);
        }
        depth > 0 && chain.get(depth - 1) == Some(&c)
    }
}

pub(super) struct Ranked {
    pub(super) nodes: Vec<LNode>,
    pub(super) preds: Csr<usize>,
    pub(super) succs: Csr<usize>,
    pub(super) rank: Vec<usize>,
    pub(super) reversed: Vec<bool>,
    pub(super) edge_chain: Csr<usize>,
}

#[cfg(test)]
/// Keeps the existing `layered_tests` caller passing `&[]` compiling without widening this patch.
pub(super) fn build(g: &Graph, chains: &[Vec<usize>], held: Option<&Memo>) -> Option<Ranked> {
    let flat = FlatChains::from_slices(chains);
    build_with_chains(g, &flat, held)
}

pub(super) fn build_with_chains(g: &Graph, chains: &FlatChains, held: Option<&Memo>) -> Option<Ranked> {
    let n = g.sizes.len();
    // 1. Break cycles: edges back to a node on the DFS stack are reversed.
    let mut out: Csr<usize> = Csr::build(n, |w| {
        for (i, e) in g.edges.iter().enumerate() {
            if e.from != e.to {
                w.push(e.from, i);
            }
        }
    });
    let mut reversed = vec![false; g.edges.len()];
    let mut state = vec![0u8; n];
    let mut stack = Vec::new();
    for root in 0..n {
        if state[root] != 0 {
            continue;
        }
        stack.clear();
        stack.push((root, 0usize));
        state[root] = 1;
        while let Some((v, k)) = stack.last_mut() {
            let v = *v;
            if let Some(&e) = out[v].get(*k) {
                *k += 1;
                let w = g.edges[e].to;
                match state[w] {
                    0 => {
                        state[w] = 1;
                        stack.push((w, 0));
                    }
                    1 => reversed[e] = true,
                    _ => {}
                }
            } else {
                state[v] = 2;
                stack.pop();
            }
        }
    }
    let ends = |i: usize| {
        let e = &g.edges[i];
        if reversed[i] { (e.to, e.from) } else { (e.from, e.to) }
    };
    let live: Vec<usize> = (0..g.edges.len()).filter(|&i| g.edges[i].from != g.edges[i].to).collect();

    // 2. Ranks, doubled: every edge spans at least two, so its label has a rank to itself.
    let span = |i: usize| 2 * g.edges[i].minlen.clamp(1, MAX_MINLEN);
    out.rebuild(n, |w| {
        for &i in &live {
            w.push(ends(i).0, i);
        }
    });
    let succ = out;
    let pred: Csr<usize> = Csr::build(n, |w| {
        for &i in &live {
            w.push(ends(i).1, i);
        }
    });
    let mut indeg: Vec<usize> = (0..n).map(|v| pred[v].len()).collect();
    let mut in_topo = vec![false; n];
    let mut topo = Vec::with_capacity(n);
    let mut ready: Vec<usize> = (0..n).filter(|&v| indeg[v] == 0).rev().collect();
    while let Some(v) = ready.pop() {
        in_topo[v] = true;
        topo.push(v);
        for &i in succ[v].iter().rev() {
            let b = ends(i).1;
            indeg[b] -= 1;
            if indeg[b] == 0 {
                ready.push(b);
            }
        }
    }
    for (v, &seen) in in_topo.iter().enumerate() {
        if !seen {
            topo.push(v);
        }
    }
    let mut rank = vec![0usize; n];
    for &v in &topo {
        for &i in &pred[v] {
            rank[v] = rank[v].max(rank[ends(i).0] + span(i));
        }
    }
    // Pull sources down next to their first successor, so a late root doesn't trail a long edge.
    for &v in topo.iter().rev() {
        if pred[v].is_empty() && !succ[v].is_empty() {
            rank[v] = succ[v].iter().map(|&i| rank[ends(i).1] - span(i)).min().unwrap_or(rank[v]);
        }
    }
    lift_into_clusters(g, chains, &live, &ends, &pred, &topo, &span, &mut rank);
    if let Some(m) = held {
        for &v in &topo {
            let floor = rank[v].max(m.rank.get(v).copied().unwrap_or(0));
            rank[v] = pred[v].iter().map(|&i| rank[ends(i).0] + span(i)).fold(floor, usize::max);
        }
    }

    // 3. The layered graph: real nodes, then one dummy per rank an edge crosses.
    let dummies: usize = live
        .iter()
        .map(|&i| {
            let (a, b) = ends(i);
            rank[b].saturating_sub(rank[a] + 1)
        })
        .sum();
    if dummies > MAX_DUMMIES {
        return None;
    }
    let mut nodes = Vec::with_capacity(n + dummies);
    nodes.extend((0..n).map(|v| LNode {
        kind: Kind::Real(v),
        rank: rank[v],
        size: g.sizes[v],
        cluster: g.node_cluster[v],
    }));
    for &i in &live {
        let (a, b) = ends(i);
        let (ca, cb) = (chains.get(g.node_cluster[a]), chains.get(g.node_cluster[b]));
        let common = ca.iter().zip(cb).take_while(|(x, y)| x == y).count();
        let cluster = (common > 0).then(|| ca[common - 1]);
        let mid = rank[a] + (rank[b] - rank[a]) / 2;
        for r in rank[a] + 1..rank[b] {
            let label = g.edges[i].label.filter(|_| r == mid);
            nodes.push(LNode {
                kind: Kind::Dummy(i, label.is_some()),
                rank: r,
                size: label.unwrap_or([0.0, 0.0]),
                cluster,
            });
        }
    }
    let edge_chain = Csr::build(g.edges.len(), |w| {
        let mut next = n;
        for &i in &live {
            let (a, b) = ends(i);
            let count = rank[b].saturating_sub(rank[a] + 1);
            w.push(i, a);
            for id in next..next + count {
                w.push(i, id);
            }
            next += count;
            w.push(i, b);
        }
    });
    let total = nodes.len();
    let mut succs = succ;
    succs.rebuild(total, |w| {
        for &i in &live {
            for pair in edge_chain[i].windows(2) {
                w.push(pair[0], pair[1]);
            }
        }
    });
    let mut preds = pred;
    preds.rebuild(total, |w| {
        for &i in &live {
            for pair in edge_chain[i].windows(2) {
                w.push(pair[1], pair[0]);
            }
        }
    });
    Some(Ranked { nodes, preds, succs, rank, reversed, edge_chain })
}

/// A subgraph starts where it's entered: a member nothing leads into ranks with the first member
/// an edge from outside reaches, not ahead of it, so a subgraph downstream of another sits after
/// it in its own band of ranks instead of straddling it (and the subgraphs shoved apart across
/// layers leave a void). Whatever follows a lifted node moves on with it.
#[allow(clippy::too_many_arguments, reason = "the ranking step's working state")]
fn lift_into_clusters(
    g: &Graph,
    chains: &FlatChains,
    live: &[usize],
    ends: &dyn Fn(usize) -> (usize, usize),
    pred: &Csr<usize>,
    topo: &[usize],
    span: &dyn Fn(usize) -> usize,
    rank: &mut [usize],
) {
    if g.clusters.is_empty() {
        return;
    }
    let mut entry = vec![usize::MAX; g.clusters.len()];
    for &i in live {
        let (a, b) = ends(i);
        let from = chains.get(g.node_cluster[a]);
        for &c in chains.get(g.node_cluster[b]).iter().filter(|&&c| !chains.contains(from, c)) {
            entry[c] = entry[c].min(rank[b]);
        }
    }
    let mut lifted = false;
    for v in (0..rank.len()).filter(|&v| pred[v].is_empty()) {
        let lo = chains.get(g.node_cluster[v]).iter().map(|&c| entry[c]).filter(|&e| e != usize::MAX).max();
        if let Some(lo) = lo.filter(|&lo| lo > rank[v]) {
            rank[v] = lo;
            lifted = true;
        }
    }
    if lifted {
        for &v in topo {
            for &i in &pred[v] {
                rank[v] = rank[v].max(rank[ends(i).0] + span(i));
            }
        }
    }
}
