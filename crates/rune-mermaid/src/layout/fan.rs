//! Port fan-out ordering for layered edge endpoints sharing a node face.

use super::route::PORT_GAP;

/// One edge endpoint on a node face: its node, face sign (`-1` or `1`), natural port `x` from the
/// pre-fan route, departure `[x, |dy|]` to the first anchor off that port, edge index, and end
/// selector (`0` start, `1` end).
pub(super) type FanEnd = (usize, i8, f32, [f32; 2], usize, usize);

/// First anchor away from `port` that departs across the rank axis by at least `0.5` pt (or the
/// farthest anchor when the edge runs straight along the rank axis), as `[x, |dy|]`.
pub(super) fn departure(anchors: &[[f32; 2]], from_start: bool) -> [f32; 2] {
    let n = anchors.len();
    let (p, far, q) = if from_start {
        let p = anchors[0];
        let q = anchors[1..].iter().copied().find(|q| (q[0] - p[0]).abs() >= 0.5);
        (p, anchors[n - 1], q)
    } else {
        let p = anchors[n - 1];
        let q = anchors[..n - 1].iter().rev().copied().find(|q| (q[0] - p[0]).abs() >= 0.5);
        (p, anchors[0], q)
    };
    let target = q.unwrap_or(far);
    [target[0], (target[1] - p[1]).abs().max(1e-3)]
}

/// Port offsets for the ends on one side of a node, sorted by natural port `x`: runs closer than
/// [`PORT_GAP`] spread about their middle, ordered by departure slope `(target_x - mid) / |dy|`
/// so short and long edges leaving the same face do not cross, then pushed apart left to right
/// and clamped within `c ± reach`.
pub(super) fn spread(group: &[FanEnd], c: f32, reach: f32) -> Vec<f32> {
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
        let mid = group[r.clone()].iter().map(|e| e.2).sum::<f32>() / r.len() as f32;
        let slope = |e: &FanEnd| (e.3[0] - mid) / e.3[1];
        crate::sort::small_sort_unstable_by(&mut order[r.clone()], |&a, &b| {
            slope(&group[a])
                .total_cmp(&slope(&group[b]))
                .then(group[a].2.total_cmp(&group[b].2))
                .then(group[a].4.cmp(&group[b].4))
                .is_lt()
        });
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
