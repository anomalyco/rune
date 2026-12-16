//! Scratch-pooled 4D-split containment BVH for exact minimum-`(span, flat)` depth-0 cohort slot
//! lookup with `O(log N)` leaf removal.

const LEAF_SENTINEL: u32 = u32::MAX;

/// Scratch entry for one placed cohort slot indexed in the containment BVH.
#[derive(Clone, Copy, Default)]
pub(in super::super) struct PlacedSlot {
    bounds: [i32; 4],
    span: i64,
    flat: u32,
    pub(super) page: u32,
    pub(super) slot: u32,
}

impl PlacedSlot {
    #[inline]
    pub(super) fn from_rect(rect: [i32; 4], span: i64, flat: u32, page: u32, slot: u32) -> Self {
        Self {
            bounds: [
                rect[0],
                rect[1],
                rect[0].saturating_add(rect[2]),
                rect[1].saturating_add(rect[3]),
            ],
            span,
            flat,
            page,
            slot,
        }
    }
}

/// Flat node in the scratch-pooled 4D-split containment BVH (`left == LEAF_SENTINEL` marks a leaf
/// pointing at `placed_slots[right as usize]`).
#[derive(Clone, Copy, Default)]
pub(in super::super) struct SlotBvhNode {
    bounds: [i32; 4],
    max_dx: i64,
    max_dy: i64,
    min_span: i64,
    min_flat: u32,
    parent: u32,
    left: u32,
    pub(super) right: u32,
}

#[inline]
fn combine_bvh(l: SlotBvhNode, r: SlotBvhNode, parent: u32, left: u32, right: u32) -> SlotBvhNode {
    let (min_span, min_flat) = if (l.min_span, l.min_flat) <= (r.min_span, r.min_flat) {
        (l.min_span, l.min_flat)
    } else {
        (r.min_span, r.min_flat)
    };
    SlotBvhNode {
        bounds: [
            l.bounds[0].min(r.bounds[0]),
            l.bounds[1].min(r.bounds[1]),
            l.bounds[2].max(r.bounds[2]),
            l.bounds[3].max(r.bounds[3]),
        ],
        max_dx: l.max_dx.max(r.max_dx),
        max_dy: l.max_dy.max(r.max_dy),
        min_span,
        min_flat,
        parent,
        left,
        right,
    }
}

fn build_slot_bvh(
    entries: &mut [PlacedSlot],
    base: usize,
    nodes: &mut Vec<SlotBvhNode>,
    parent: u32,
) -> u32 {
    let idx = nodes.len() as u32;
    if entries.len() == 1 {
        let e = entries[0];
        nodes.push(SlotBvhNode {
            bounds: e.bounds,
            max_dx: i64::from(e.bounds[2]) - i64::from(e.bounds[0]),
            max_dy: i64::from(e.bounds[3]) - i64::from(e.bounds[1]),
            min_span: e.span,
            min_flat: e.flat,
            parent,
            left: LEAF_SENTINEL,
            right: base as u32,
        });
        return idx;
    }
    let (mut axis, mut best_spread) = (0usize, 0u64);
    for a in 0..4 {
        let (mut lo, mut hi) = (i32::MAX, i32::MIN);
        for e in &*entries {
            lo = lo.min(e.bounds[a]);
            hi = hi.max(e.bounds[a]);
        }
        let spread = (i64::from(hi) - i64::from(lo)) as u64;
        if spread > best_spread {
            best_spread = spread;
            axis = a;
        }
    }
    let mid = entries.len() / 2;
    if best_spread > 0 {
        entries.select_nth_unstable_by_key(mid, |e| e.bounds[axis]);
    }
    nodes.push(SlotBvhNode::default());
    let (le, re) = entries.split_at_mut(mid);
    let left = build_slot_bvh(le, base, nodes, idx);
    let right = build_slot_bvh(re, base + mid, nodes, idx);
    nodes[idx as usize] =
        combine_bvh(nodes[left as usize], nodes[right as usize], parent, left, right);
    idx
}

#[inline]
pub(super) fn rebuild_slot_bvh(entries: &mut [PlacedSlot], nodes: &mut Vec<SlotBvhNode>) {
    nodes.clear();
    if entries.is_empty() {
        return;
    }
    debug_assert!(entries.len() < (LEAF_SENTINEL / 2) as usize);
    nodes.reserve(entries.len() * 2 - 1);
    build_slot_bvh(entries, 0, nodes, LEAF_SENTINEL);
}

#[inline]
fn node_can_beat(n: SlotBvhNode, q: [i32; 4], qdx: i64, qdy: i64, best: (i64, u32)) -> bool {
    (n.min_span, n.min_flat) < best
        && n.bounds[0] <= q[0]
        && n.bounds[1] <= q[1]
        && n.bounds[2] >= q[2]
        && n.bounds[3] >= q[3]
        && n.max_dx >= qdx
        && n.max_dy >= qdy
}

/// Returns the leaf index of the live slot containing `rect` with minimum `(span, flat)`.
pub(super) fn query_slot_bvh(nodes: &[SlotBvhNode], rect: [i32; 4]) -> Option<u32> {
    if nodes.is_empty() {
        return None;
    }
    let q = [
        rect[0],
        rect[1],
        rect[0].saturating_add(rect[2]),
        rect[1].saturating_add(rect[3]),
    ];
    let (qdx, qdy) = (i64::from(q[2]) - i64::from(q[0]), i64::from(q[3]) - i64::from(q[1]));
    let mut best_key = (i64::MAX, u32::MAX);
    let mut best_leaf = None;
    let mut stack = [0u32; 64];
    let mut sp = 1usize;
    while sp > 0 {
        sp -= 1;
        let ni = stack[sp];
        let n = nodes[ni as usize];
        if !node_can_beat(n, q, qdx, qdy, best_key) {
            continue;
        }
        if n.left == LEAF_SENTINEL {
            best_key = (n.min_span, n.min_flat);
            best_leaf = Some(ni);
            continue;
        }
        let (ln, rn) = (nodes[n.left as usize], nodes[n.right as usize]);
        let (first, fn_n, second, sn_n) =
            if (ln.min_span, ln.min_flat) <= (rn.min_span, rn.min_flat) {
                (n.left, ln, n.right, rn)
            } else {
                (n.right, rn, n.left, ln)
            };
        if node_can_beat(sn_n, q, qdx, qdy, best_key) {
            stack[sp] = second;
            sp += 1;
        }
        if node_can_beat(fn_n, q, qdx, qdy, best_key) {
            stack[sp] = first;
            sp += 1;
        }
    }
    best_leaf
}

pub(super) fn remove_bvh_leaf(nodes: &mut [SlotBvhNode], leaf_idx: u32) {
    let mut cur = leaf_idx as usize;
    let mut parent = nodes[cur].parent;
    nodes[cur] = SlotBvhNode {
        bounds: [i32::MAX, i32::MAX, i32::MIN, i32::MIN],
        max_dx: i64::MIN,
        max_dy: i64::MIN,
        min_span: i64::MAX,
        min_flat: u32::MAX,
        parent,
        left: LEAF_SENTINEL,
        right: nodes[cur].right,
    };
    while parent != LEAF_SENTINEL {
        cur = parent as usize;
        let n = nodes[cur];
        let u =
            combine_bvh(nodes[n.left as usize], nodes[n.right as usize], n.parent, n.left, n.right);
        if u.bounds == n.bounds
            && u.max_dx == n.max_dx
            && u.max_dy == n.max_dy
            && u.min_span == n.min_span
            && u.min_flat == n.min_flat
        {
            break;
        }
        nodes[cur] = u;
        parent = n.parent;
    }
}
