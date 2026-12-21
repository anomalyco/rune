//! Flat Morton-ordered binary AABB tree for dynamic `O(log M)` spatial queries inside
//! [`super::ring`].
//!
//! Items are dense ring-position indices `0..m` (never vertex IDs, because bridged rings repeat
//! vertex indices). Leaves live at `cap..cap + m` inside a 1-indexed power-of-two heap of length
//! `2 * cap`; unused padding leaves and removed items hold [`EMPTY_AABB`], which never overlaps
//! any query box (including [`FULL_AABB`]).

use std::cell::{Cell, RefCell, RefMut};
use std::collections::VecDeque;

use rune_core::rest_hooks::{register_thread_rest_hook, register_thread_trim_hook};
use rune_core::sort::small_sort_unstable_by;

use super::{ACTIVE_TRIM_CAP, MAX_RETAINED_CAP, trim_vec};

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
    order: Vec<(u64, u32)>,
}

impl FlatBvh {
    /// Creates an empty BVH with zero heap allocation; populate via [`Self::rebuild_into`].
    pub(super) const fn empty() -> Self {
        Self {
            cap: 0,
            boxes: Vec::new(),
            leaf_of: Vec::new(),
            leaf_to_item: Vec::new(),
            order: Vec::new(),
        }
    }

    /// Builds a bottom-up BVH over `item_boxes` (each `[min_x, max_x, min_y, max_y]`) ordered by
    /// 64-bit Morton Z-code of each box's center.
    #[cfg(test)]
    pub(super) fn new(item_boxes: &[[f64; 4]]) -> Self {
        let mut bvh = Self::empty();
        bvh.rebuild_into(item_boxes);
        bvh.order = Vec::new();
        bvh
    }

    /// Clears all nodes and resets the item capacity to zero while retaining backing allocations.
    pub(super) fn clear(&mut self) {
        self.cap = 0;
        self.boxes.clear();
        self.leaf_of.clear();
        self.leaf_to_item.clear();
        self.order.clear();
    }

    /// Clears the BVH and releases any backing allocation exceeding `max_cap` items.
    pub(super) fn trim_to(&mut self, max_cap: usize) {
        let max_pow2 = if max_cap == 0 {
            0
        } else {
            max_cap.checked_next_power_of_two().unwrap_or(usize::MAX)
        };
        self.cap = 0;
        trim_vec(&mut self.boxes, max_pow2.saturating_mul(2));
        trim_vec(&mut self.leaf_of, max_cap);
        trim_vec(&mut self.leaf_to_item, max_pow2);
        trim_vec(&mut self.order, max_cap);
    }

    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        self.boxes.capacity() * size_of::<[f64; 4]>()
            + (self.leaf_of.capacity() + self.leaf_to_item.capacity()) * size_of::<u32>()
            + self.order.capacity() * size_of::<(u64, u32)>()
    }

    /// Rebuilds this BVH in place over `item_boxes` (each `[min_x, max_x, min_y, max_y]`),
    /// reusing its internal buffers and ordering leaves by 64-bit Morton Z-code of each center.
    pub(super) fn rebuild_into(&mut self, item_boxes: &[[f64; 4]]) {
        self.clear();
        let m = item_boxes.len();
        assert!(m <= (1 << 30), "FlatBvh item count exceeds u32 heap capacity");
        let cap = m.next_power_of_two().max(1);
        self.cap = cap;
        self.boxes.resize(cap * 2, EMPTY_AABB);
        self.leaf_to_item.resize(cap, EMPTY_ITEM);
        if m == 0 {
            return;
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

        self.order.extend(item_boxes.iter().enumerate().map(|(i, &bb)| {
            let code = if bb[0] <= bb[1] && bb[2] <= bb[3] {
                let nx = quantize_morton(bb[0] + 0.5 * (bb[1] - bb[0]), min_x, span_x);
                let ny = quantize_morton(bb[2] + 0.5 * (bb[3] - bb[2]), min_y, span_y);
                spread_u32(nx) | (spread_u32(ny) << 1)
            } else {
                0
            };
            (code, i as u32)
        }));
        small_sort_unstable_by(&mut self.order, |a, b| {
            a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)).is_lt()
        });

        self.leaf_of.resize(m, 0);
        for (slot, &(_, item)) in self.order.iter().enumerate() {
            let leaf = cap + slot;
            self.boxes[leaf] = item_boxes[item as usize];
            self.leaf_of[item as usize] = leaf as u32;
            self.leaf_to_item[slot] = item;
        }
        self.order.clear();
        for p in (1..cap).rev() {
            self.boxes[p] = union(self.boxes[p * 2], self.boxes[p * 2 + 1]);
        }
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
        if self.cap == 0 || !overlaps(self.boxes[1], query) {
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

/// Pooled scratch buffers backing BVH-accelerated ear clipping in [`super::ring`].
///
/// Stored in its own sibling TLS `RefCell` disjoint from `TRIANGULATE_SCRATCH` so
/// `triangulate_compound` never causes re-entrant `try_borrow_mut` fallback allocations.
pub(super) struct EarRingScratch {
    pub(super) prev: Vec<u32>,
    pub(super) next: Vec<u32>,
    pub(super) vert_boxes: Vec<[f64; 4]>,
    pub(super) edge_boxes: Vec<[f64; 4]>,
    pub(super) alive: Vec<bool>,
    pub(super) in_queue: Vec<bool>,
    pub(super) watch_epoch: Vec<u32>,
    pub(super) watcher_head: Vec<u32>,
    pub(super) watcher_tail: Vec<u32>,
    pub(super) watcher_nodes: Vec<(u32, u32, u32)>,
    pub(super) ear_queue: VecDeque<u32>,
    pub(super) vert_bvh: FlatBvh,
    pub(super) edge_bvh: FlatBvh,
}

impl EarRingScratch {
    pub(super) const fn new() -> Self {
        Self {
            prev: Vec::new(),
            next: Vec::new(),
            vert_boxes: Vec::new(),
            edge_boxes: Vec::new(),
            alive: Vec::new(),
            in_queue: Vec::new(),
            watch_epoch: Vec::new(),
            watcher_head: Vec::new(),
            watcher_tail: Vec::new(),
            watcher_nodes: Vec::new(),
            ear_queue: VecDeque::new(),
            vert_bvh: FlatBvh::empty(),
            edge_bvh: FlatBvh::empty(),
        }
    }

    pub(super) fn clear(&mut self) {
        self.prev.clear();
        self.next.clear();
        self.vert_boxes.clear();
        self.edge_boxes.clear();
        self.alive.clear();
        self.in_queue.clear();
        self.watch_epoch.clear();
        self.watcher_head.clear();
        self.watcher_tail.clear();
        self.watcher_nodes.clear();
        self.ear_queue.clear();
        self.vert_bvh.clear();
        self.edge_bvh.clear();
    }

    pub(super) fn trim_to(&mut self, max_cap: usize) {
        let max_watchers = max_cap.saturating_mul(2);
        trim_vec(&mut self.prev, max_cap);
        trim_vec(&mut self.next, max_cap);
        trim_vec(&mut self.vert_boxes, max_cap);
        trim_vec(&mut self.edge_boxes, max_cap);
        trim_vec(&mut self.alive, max_cap);
        trim_vec(&mut self.in_queue, max_cap);
        trim_vec(&mut self.watch_epoch, max_cap);
        trim_vec(&mut self.watcher_head, max_cap);
        trim_vec(&mut self.watcher_tail, max_cap);
        trim_vec(&mut self.watcher_nodes, max_watchers);
        self.ear_queue.clear();
        if self.ear_queue.capacity() > max_cap {
            self.ear_queue = VecDeque::new();
        }
        self.vert_bvh.trim_to(max_cap);
        self.edge_bvh.trim_to(max_cap);
    }

    pub(super) fn clear_all(&mut self) {
        *self = Self::new();
    }

    #[cfg(test)]
    fn heap_bytes(&self) -> usize {
        use std::mem::size_of;
        (self.prev.capacity()
            + self.next.capacity()
            + self.watch_epoch.capacity()
            + self.watcher_head.capacity()
            + self.watcher_tail.capacity()
            + self.ear_queue.capacity())
            * size_of::<u32>()
            + (self.vert_boxes.capacity() + self.edge_boxes.capacity()) * size_of::<[f64; 4]>()
            + (self.alive.capacity() + self.in_queue.capacity()) * size_of::<bool>()
            + self.watcher_nodes.capacity() * size_of::<(u32, u32, u32)>()
            + self.vert_bvh.heap_bytes()
            + self.edge_bvh.heap_bytes()
    }
}

rune_core::tls::thread_local! {
    static EAR_RING_SCRATCH: RefCell<EarRingScratch> =
        const { RefCell::new(EarRingScratch::new()) };
    static EAR_RING_HOOKS_REGISTERED: Cell<bool> = const { Cell::new(false) };
}

pub(crate) fn clear_ear_ring_scratch() {
    EAR_RING_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                scratch.clear_all();
            }
        })
        .ok();
}

pub(crate) fn trim_ear_ring_scratch_active() {
    EAR_RING_SCRATCH
        .try_with(|cell| {
            if let Ok(mut scratch) = cell.try_borrow_mut() {
                scratch.trim_to(ACTIVE_TRIM_CAP);
            }
        })
        .ok();
}

#[cfg(test)]
pub(crate) fn ear_ring_scratch_bytes() -> usize {
    EAR_RING_SCRATCH
        .try_with(|cell| cell.try_borrow().map_or(0, |s| s.heap_bytes()))
        .unwrap_or(0)
}

pub(super) fn with_ear_ring_scratch<R>(f: impl FnOnce(&mut EarRingScratch) -> R) -> R {
    struct ScratchGuard<'a>(RefMut<'a, EarRingScratch>);
    impl Drop for ScratchGuard<'_> {
        fn drop(&mut self) {
            self.0.trim_to(MAX_RETAINED_CAP);
        }
    }
    if !EAR_RING_HOOKS_REGISTERED.try_with(|c| c.replace(true)).unwrap_or(true) {
        register_thread_rest_hook(clear_ear_ring_scratch);
        register_thread_trim_hook(trim_ear_ring_scratch_active);
    }
    let mut f = Some(f);
    if let Ok(res) = EAR_RING_SCRATCH.try_with(|cell| {
        let run = f.take().expect("ear-ring scratch closure consumed once");
        match cell.try_borrow_mut() {
            Ok(guard) => {
                let mut scoped = ScratchGuard(guard);
                scoped.0.clear();
                run(&mut scoped.0)
            }
            Err(_) => run(&mut EarRingScratch::new()),
        }
    }) {
        return res;
    }
    f.expect("ear-ring scratch closure consumed once")(&mut EarRingScratch::new())
}
