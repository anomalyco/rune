//! Flat Morton-ordered binary AABB tree for dynamic `O(log M)` spatial queries inside
//! [`super::ring`].
//!
//! Items are dense ring-position indices `0..m` (never vertex IDs, because bridged rings repeat
//! vertex indices). Leaves live at `cap..cap + m` inside a 1-indexed power-of-two heap of length
//! `2 * cap`; unused padding leaves and removed items hold [`EMPTY_AABB`], which never overlaps
//! any query box (including [`FULL_AABB`]).

use rune_core::sort::small_sort_unstable_by;

const EMPTY_AABB: [f64; 4] = [f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY];
/// Unbounded fallback query box (`[-inf, +inf] x [-inf, +inf]`) used when rounding padding
/// overflows or an ear is nearly degenerate.
pub(super) const FULL_AABB: [f64; 4] =
    [f64::NEG_INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::INFINITY];

const EMPTY_ITEM: u32 = u32::MAX;

/// Flat power-of-two binary BVH supporting `O(log M)` refit/removal and zero-allocation
/// first-hit queries.
pub(super) struct FlatBvh {
    cap: usize,
    boxes: Vec<[f64; 4]>,
    leaf_of: Vec<u32>,
    leaf_to_item: Vec<u32>,
}

impl FlatBvh {
    /// Builds a bottom-up BVH over `item_boxes` (each `[min_x, max_x, min_y, max_y]`) ordered by
    /// 64-bit Morton Z-code of each box's center.
    pub(super) fn new(item_boxes: &[[f64; 4]]) -> Self {
        let m = item_boxes.len();
        assert!(m <= (1 << 30), "FlatBvh item count exceeds u32 heap capacity");
        let cap = m.next_power_of_two().max(1);
        let mut boxes = vec![EMPTY_AABB; cap * 2];
        let mut leaf_to_item = vec![EMPTY_ITEM; cap];
        if m == 0 {
            return Self { cap, boxes, leaf_of: Vec::new(), leaf_to_item };
        }

        let (mut min_x, mut max_x) = (f64::INFINITY, f64::NEG_INFINITY);
        let (mut min_y, mut max_y) = (f64::INFINITY, f64::NEG_INFINITY);
        for &bb in item_boxes {
            if bb[0] <= bb[1] && bb[2] <= bb[3] {
                let cx = bb[0] + 0.5 * (bb[1] - bb[0]);
                let cy = bb[2] + 0.5 * (bb[3] - bb[2]);
                min_x = min_x.min(cx);
                max_x = max_x.max(cx);
                min_y = min_y.min(cy);
                max_y = max_y.max(cy);
            }
        }
        let (span_x, span_y) = (max_x - min_x, max_y - min_y);

        let mut order: Vec<(u64, u32)> = item_boxes
            .iter()
            .enumerate()
            .map(|(i, &bb)| {
                let code = if bb[0] <= bb[1] && bb[2] <= bb[3] {
                    let nx = quantize_morton(bb[0] + 0.5 * (bb[1] - bb[0]), min_x, span_x);
                    let ny = quantize_morton(bb[2] + 0.5 * (bb[3] - bb[2]), min_y, span_y);
                    spread_u32(nx) | (spread_u32(ny) << 1)
                } else {
                    0
                };
                (code, i as u32)
            })
            .collect();
        small_sort_unstable_by(&mut order, |a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).is_lt());

        let mut leaf_of = vec![0u32; m];
        for (slot, &(_, item)) in order.iter().enumerate() {
            let leaf = cap + slot;
            boxes[leaf] = item_boxes[item as usize];
            leaf_of[item as usize] = leaf as u32;
            leaf_to_item[slot] = item;
        }
        for p in (1..cap).rev() {
            boxes[p] = union(boxes[p * 2], boxes[p * 2 + 1]);
        }
        Self { cap, boxes, leaf_of, leaf_to_item }
    }

    /// Updates `item`'s bounding box and refits ancestor nodes upward until unchanged.
    #[inline]
    pub(super) fn set_box(&mut self, item: usize, bb: [f64; 4]) {
        let mut p = self.leaf_of[item] as usize;
        if self.boxes[p] == bb {
            return;
        }
        self.boxes[p] = bb;
        while p > 1 {
            p >>= 1;
            let u = union(self.boxes[p * 2], self.boxes[p * 2 + 1]);
            if self.boxes[p] == u {
                break;
            }
            self.boxes[p] = u;
        }
    }

    /// Removes `item` by clearing its leaf to [`EMPTY_AABB`] and refitting ancestors.
    #[inline]
    pub(super) fn remove(&mut self, item: usize) {
        self.set_box(item, EMPTY_AABB);
    }

    /// Returns the first live item overlapping `query` for which `pred` returns `true`, using a
    /// fixed 64-entry DFS stack (tree height is at most 30).
    pub(super) fn find_first(
        &self,
        query: [f64; 4],
        mut pred: impl FnMut(usize) -> bool,
    ) -> Option<usize> {
        if !overlaps(self.boxes[1], query) {
            return None;
        }
        let mut stack = [0u32; 64];
        let mut sp = 1usize;
        stack[0] = 1;
        let cap = self.cap;
        while sp > 0 {
            sp -= 1;
            let node = stack[sp] as usize;
            if node >= cap {
                let item = self.leaf_to_item[node - cap];
                if item != EMPTY_ITEM && pred(item as usize) {
                    return Some(item as usize);
                }
            } else {
                let left = node * 2;
                let right = left + 1;
                if overlaps(self.boxes[right], query) {
                    stack[sp] = right as u32;
                    sp += 1;
                }
                if overlaps(self.boxes[left], query) {
                    stack[sp] = left as u32;
                    sp += 1;
                }
            }
        }
        None
    }
}

#[inline]
fn overlaps(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] <= a[1]
        && b[0] <= b[1]
        && a[2] <= a[3]
        && b[2] <= b[3]
        && a[0] <= b[1]
        && b[0] <= a[1]
        && a[2] <= b[3]
        && b[2] <= a[3]
}

#[inline]
fn union(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [a[0].min(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].max(b[3])]
}

#[inline]
fn quantize_morton(v: f64, lo: f64, span: f64) -> u32 {
    if span <= 0.0 || !span.is_finite() {
        return 0;
    }
    let t = ((v - lo) / span).clamp(0.0, 1.0);
    if t.is_finite() { (t * f64::from(u32::MAX)) as u32 } else { 0 }
}

#[inline]
fn spread_u32(v: u32) -> u64 {
    let mut x = u64::from(v);
    x = (x | (x << 16)) & 0x0000_FFFF_0000_FFFF;
    x = (x | (x << 8)) & 0x00FF_00FF_00FF_00FF;
    x = (x | (x << 4)) & 0x0F0F_0F0F_0F0F_0F0F;
    x = (x | (x << 2)) & 0x3333_3333_3333_3333;
    (x | (x << 1)) & 0x5555_5555_5555_5555
}
