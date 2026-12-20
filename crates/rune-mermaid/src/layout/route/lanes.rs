//! Clear single-curve and single-lane edge routes, and label placement checks, for [`Ctx`].

use super::curve::straddles;
use super::{Ctx, LABEL_GAP};
use crate::canvas::contains_polygon as inside;

/// Inline capacity for deduplicated port-`x` candidates in [`Ctx::direct`].
const INLINE_XS: usize = 16;
/// Inline capacity for `(ord, a, b)` candidate pairs in [`Ctx::direct`] (covers up to `8 × 8`).
const INLINE_PAIRS: usize = 64;

/// Stack-backed list for up to [`INLINE_XS`] unique `f32` candidates, spilling to a `Vec` only
/// when a long multi-rank edge produces more than `16` distinct clamped bend coordinates. Kept
/// local so `tools/mermaid-wasm` compiles `layout/` directly without depending on `rune-core`.
enum PortXs {
    Inline([f32; INLINE_XS], usize),
    Heap(Vec<f32>),
}

impl PortXs {
    fn push_unique(&mut self, value: f32) {
        let bits = value.to_bits();
        match self {
            Self::Inline(buf, len) => {
                if buf[..*len].iter().any(|&v| v.to_bits() == bits) {
                    return;
                }
                if *len < INLINE_XS {
                    buf[*len] = value;
                    *len += 1;
                } else {
                    let mut vec = Vec::with_capacity(INLINE_XS * 2);
                    vec.extend_from_slice(buf);
                    vec.push(value);
                    *self = Self::Heap(vec);
                }
            }
            Self::Heap(vec) => {
                if !vec.iter().any(|&v| v.to_bits() == bits) {
                    vec.push(value);
                }
            }
        }
    }

    fn as_slice(&self) -> &[f32] {
        match self {
            Self::Inline(buf, len) => &buf[..*len],
            Self::Heap(vec) => vec,
        }
    }
}

impl Ctx<'_> {
    /// Routes `a` → `b` along one rank-parallel lane `x`: either a straight extension from one
    /// port plus a single S-curve into the other, or balanced entry/exit S-curves into a level
    /// bypass channel at `path`'s detour depth.
    pub(super) fn single_lane(&self, i: usize, path: &[[f32; 2]], a: [f32; 2], b: [f32; 2], s: f32) -> Option<Vec<[f32; 2]>> {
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
            let step = (0..12).rfind(|&k| ok_ramp(p, dir, [x, p[1] + dir * (lo + (hi - lo) * k as f32 / 11.0)]))?;
            let d = lo + (hi - lo) * step as f32 / 11.0;
            let eased = (d * 0.92).max(lo);
            Some(if step < 11 && ok_ramp(p, dir, [x, p[1] + dir * eased]) { eased } else { d })
        };

        if (b[0] - a[0]).abs() >= 0.5 {
            let g0 = ramp(b, a[0], -s, span - 4.0).and_then(|d| {
                let p = [a[0], b[1] - s * d];
                self.clear(i, a, p, ends).then_some((d, [a, p, b]))
            });
            let g1 = ramp(a, b[0], s, span - 4.0).and_then(|d| {
                let p = [b[0], a[1] + s * d];
                self.clear(i, p, b, ends).then_some((d, [a, p, b]))
            });
            if let Some((_, best)) = [g0, g1].into_iter().flatten().max_by(|p, q| p.0.total_cmp(&q.0)) {
                return Some(best.to_vec());
            }
        }

        let mut lanes: Vec<(usize, f32)> = path[1..path.len() - 1].iter().enumerate().map(|(ord, p)| (ord, p[0])).collect();
        crate::sort::small_sort_unstable_by(&mut lanes, |x, y| ((x.1 - a[0]).abs() + (x.1 - b[0]).abs()).total_cmp(&((y.1 - a[0]).abs() + (y.1 - b[0]).abs())).then_with(|| x.0.cmp(&y.0)).is_lt());
        lanes.dedup_by(|x, y| (x.1 - y.1).abs() < 1.0);
        for (_, x) in lanes {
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
    pub(super) fn direct(&self, i: usize, path: &[[f32; 2]], s0: f32, s1: f32) -> Option<[[f32; 2]; 2]> {
        const TRIES: usize = 16;
        let (from, to) = self.ends[i];
        let (c0, c1) = (self.centers[from][0], self.centers[to][0]);
        let (r0, r1) = (self.port_reach(from), self.port_reach(to));
        let mut xa = PortXs::Inline([0.0; INLINE_XS], 0);
        let mut xb = PortXs::Inline([0.0; INLINE_XS], 0);
        for x in path[1..path.len() - 1].iter().map(|p| p[0]).chain([c0, c1, c0 - r0, c0 + r0, c1 - r1, c1 + r1]) {
            xa.push_unique(x.clamp(c0 - r0, c0 + r0));
            xb.push_unique(x.clamp(c1 - r1, c1 + r1));
        }
        let (xa, xb) = (xa.as_slice(), xb.as_slice());
        let total = xa.len() * xb.len();
        let mut pair_buf = [(0usize, 0.0f32, 0.0f32); INLINE_PAIRS];
        let mut pair_heap = Vec::new();
        let pairs: &mut [(usize, f32, f32)] = if total <= INLINE_PAIRS {
            &mut pair_buf[..total]
        } else {
            pair_heap.resize(total, (0, 0.0, 0.0));
            &mut pair_heap
        };
        let mut ord = 0;
        for &a in xa {
            for &b in xb {
                pairs[ord] = (ord, a, b);
                ord += 1;
            }
        }
        // Keep fanned ends on their assigned slots; if a direct S-curve can't clear there, return
        // `None` so `anchors` falls through to lane/bend routing instead of snapping onto center.
        let slot = self.slot(i);
        if slot != [None, None] {
            for pair in pairs.iter_mut() {
                (pair.1, pair.2) = (slot[0].unwrap_or(pair.1), slot[1].unwrap_or(pair.2));
            }
        }
        let cost = |&(_, a, b): &(usize, f32, f32)| (a - b).abs() * 4.0 + (a - c0).abs() + (b - c1).abs();
        crate::sort::small_sort_unstable_by(pairs, |p, q| cost(p).total_cmp(&cost(q)).then_with(|| p.0.cmp(&q.0)).is_lt());
        let mut last: Option<(f32, f32)> = None;
        let mut tried = 0;
        for &(_, x0, x1) in pairs.iter() {
            if last.is_some_and(|(lx, ly)| (x0 - lx).abs() < 0.5 && (x1 - ly).abs() < 0.5) {
                continue;
            }
            last = Some((x0, x1));
            let (a, b) = (self.port_within(from, x0, s0), self.port_within(to, x1, -s1));
            if self.clear(i, a, b, (from, to)) {
                return Some([a, b]);
            }
            tried += 1;
            if tried == TRIES {
                break;
            }
        }
        None
    }

    /// Whether edge `i`'s label, centred at `p`, keeps clear of every node and other label.
    pub(super) fn label_fits(&self, i: usize, p: [f32; 2], size: [f32; 2]) -> bool {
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
        // Routes are chosen independently against the *packed* labels. If
        // both labels slide onto straighter lines they can spend the same
        // gap twice. Reserve the other half for the label coming towards us.
        let packed = self.placed.labels[i].unwrap_or(p);
        let reach = size[0] / 2.0 + (p[0] - packed[0]).abs().max(LABEL_GAP);
        let swept = [p[0] - reach, rect[1], p[0] + reach, rect[3]];
        let mut labels_ok = true;
        self.label_grid.query(swept, |idx| {
            let (j, r) = self.label_rects[idx];
            let reserved = if j == usize::MAX { rect } else { swept };
            if j != i && super::overlaps(reserved, r) {
                labels_ok = false;
            }
        });
        labels_ok
    }
}
