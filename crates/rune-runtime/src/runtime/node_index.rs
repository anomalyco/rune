#![forbid(unsafe_code)]
//! Flat node positions by id. Sequential ids resolve via a single slice load in `dense` without
//! hashing (`u32::MAX` marks empty slots). The dense table is capped relative to the live count so
//! a virtual list minting millions of ids with only a few dozen mounted spills high ids into
//! `sparse` instead of growing `dense` to the largest id ever issued.
//!
//! Disjoint partition invariant:
//! - Every key `k` with `usize::try_from(k) == Ok(idx)` and `idx < dense.len()` lives strictly in
//!   `dense[idx]` (never in `sparse`).
//! - Every other key (`k >= dense.len() as u64`) lives strictly in `sparse` (if present).
//! - `len` equals the exact count of `dense` slots `!= EMPTY` plus `sparse.len()`.

use super::types::reserve_quarter_octave;
use super::{HashMap, Node, NodeId};

#[doc(hidden)]
pub use crate::runtime::types::solve_meta::{
    SCAN_ASPECT_FIT, SCAN_AUTO_LINE_WIDGETS, SCAN_SECURE, SCAN_TRAILING, SCAN_VALID, ScanFlags,
    SolveMeta,
};

const EMPTY: u32 = u32::MAX;
const MIN_DENSE_CAP: usize = 256;
const MAX_DENSE_CAP: usize = (isize::MAX as usize) / size_of::<u32>();

#[derive(Default)]
#[doc(hidden)] pub struct NodeIndex {
    dense: Vec<u32>,
    sparse: HashMap<u64, u32>,
    len: usize,
    /// `Some(len)` only when `dense`/`sparse` hold the exact bijection for the committed
    /// `TreeState::nodes[..len]`, cleared on any `rebuild`, `insert`, or matching `remove` until
    /// re-synchronized by `finalize_apply`, `prune_exited`, or `rest`.
    synced_len: Option<usize>,
    scan: ScanFlags,
    solve: SolveMeta,
    #[cfg(any(test, feature = "test-helpers"))]
    rebuilds: u64,
}

impl NodeIndex {
    #[inline]
    fn dense_cap_for(live: usize) -> usize {
        live.saturating_mul(2).clamp(MIN_DENSE_CAP, MAX_DENSE_CAP)
    }

    #[inline]
    fn dense_cap(&self) -> usize {
        Self::dense_cap_for(self.len)
            .max(self.dense.capacity())
            .min(MAX_DENSE_CAP)
    }

    #[doc(hidden)] pub fn rebuild(&mut self, nodes: usize) {
        self.dense.clear();
        self.sparse.clear();
        if nodes > 0 {
            let need = nodes.saturating_add(1).min(MAX_DENSE_CAP);
            reserve_quarter_octave(&mut self.dense, need);
        }
        self.len = 0;
        self.synced_len = None;
        self.scan.clear_committed();
        self.clear_solve_meta();
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.rebuilds = self.rebuilds.wrapping_add(1);
        }
    }

    #[doc(hidden)] pub fn insert(&mut self, id: NodeId, i: usize) {
        let _ = self.insert_prev(id, i);
    }

    /// Inserts `(id, i)` and returns the previous slot bound to `id`, if any.
    #[doc(hidden)] pub fn insert_prev(&mut self, id: NodeId, i: usize) -> Option<usize> {
        assert!(i < EMPTY as usize, "node slot index {i} exceeds u32::MAX - 1");
        let val = i as u32;
        self.synced_len = None;
        let k = id.0;
        if let Ok(idx) = usize::try_from(k) {
            let dense_len = self.dense.len();
            if idx < dense_len {
                let slot = &mut self.dense[idx];
                let prev = *slot;
                *slot = val;
                if prev == EMPTY {
                    self.len += 1;
                    return None;
                }
                return Some(prev as usize);
            }
            let cap = self.dense_cap();
            if idx < cap {
                if self.sparse.is_empty() {
                    if idx == dense_len {
                        reserve_quarter_octave(&mut self.dense, 1);
                        self.dense.push(val);
                    } else {
                        reserve_quarter_octave(&mut self.dense, (idx + 1) - dense_len);
                        self.dense.resize(idx + 1, EMPTY);
                        self.dense[idx] = val;
                    }
                    self.len += 1;
                    return None;
                }
                if self.grow_dense_promoting_sparse(idx + 1, cap) {
                    let slot = &mut self.dense[idx];
                    let prev = *slot;
                    *slot = val;
                    if prev == EMPTY {
                        self.len += 1;
                        return None;
                    }
                    return Some(prev as usize);
                }
            }
        }
        let prev = self.sparse.insert(k, val);
        if prev.is_none() {
            self.len += 1;
        }
        prev.map(|slot| slot as usize)
    }

    /// Grows `dense` geometrically to cover at least `min_len` (within `cap`) and promotes every
    /// covered `sparse` entry in one pass so `dense` and `sparse` remain strictly disjoint.
    /// Returns `false` (leaving the key in `sparse`) when `cap` cannot cover a doubling step.
    #[cold]
    #[inline(never)]
    fn grow_dense_promoting_sparse(&mut self, min_len: usize, cap: usize) -> bool {
        let doubled = self.dense.len().saturating_mul(2).max(MIN_DENSE_CAP);
        let target = min_len.max(doubled).min(cap);
        if target < doubled {
            return false;
        }
        let extra = target - self.dense.len();
        reserve_quarter_octave(&mut self.dense, extra);
        self.dense.resize(target, EMPTY);
        let dense = &mut self.dense;
        self.sparse.retain(|&sk, &mut sv| {
            if let Ok(si) = usize::try_from(sk)
                && si < target
            {
                debug_assert_eq!(dense[si], EMPTY);
                dense[si] = sv;
                false
            } else {
                true
            }
        });
        true
    }

    /// Removes `id` from `dense` or `sparse`, returning its previous index if present.
    /// Leaves `synced_len` intact when `id` is absent.
    #[doc(hidden)] pub fn remove(&mut self, id: &NodeId) -> Option<usize> {
        let k = id.0;
        if let Ok(idx) = usize::try_from(k)
            && let Some(slot) = self.dense.get_mut(idx)
        {
            let prev = *slot;
            if prev == EMPTY {
                return None;
            }
            *slot = EMPTY;
            self.len -= 1;
            self.synced_len = None;
            return Some(prev as usize);
        }
        if self.sparse.is_empty() {
            return None;
        }
        let prev = self.sparse.remove(&k)?;
        self.len -= 1;
        self.synced_len = None;
        Some(prev as usize)
    }

    /// Marks this index as synchronized with the newly committed `TreeState::nodes` of length
    /// `len`, promoting any staged `solve_inner` scan summary flags.
    #[inline]
    #[doc(hidden)] pub fn mark_synced(&mut self, len: usize) {
        let synced = self.len == len;
        self.synced_len = synced.then_some(len);
        self.scan.promote_pending(synced);
    }

    /// Marks this index as synchronized with `TreeState::nodes` of length `len` without promoting
    /// staged `solve_inner` scan summary flags, clearing `committed_scan_flags` so the next solve
    /// rescans.
    #[inline]
    #[doc(hidden)] pub fn mark_synced_unscanned(&mut self, len: usize) {
        self.scan.clear_pending();
        self.mark_synced(len);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn is_synced_len(&self, len: usize) -> bool {
        self.synced_len == Some(len) && self.len == len
    }

    #[inline(always)]
    #[doc(hidden)] pub fn committed_scan_flags_if_synced(&self, len: usize) -> Option<u8> {
        if self.is_synced_len(len) {
            self.scan.committed_if_valid()
        } else {
            None
        }
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_pending_scan_flags(&mut self, flags: u8) {
        self.scan.set_pending(flags);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn mark_committed_secure(&mut self) {
        self.scan.mark_committed_secure();
    }

    #[inline(always)]
    #[doc(hidden)] pub fn set_last_solve_meta(
        &mut self,
        taffy_visits: usize,
        bumped_reused_epoch: bool,
    ) {
        self.solve.set_last_solve(taffy_visits, bumped_reused_epoch);
    }

    #[inline(always)]
    #[doc(hidden)] pub fn last_solve_taffy_visits(&self) -> Option<usize> {
        self.solve.last_taffy_visits()
    }

    #[inline(always)]
    #[doc(hidden)] pub fn last_solve_bumped_reused_epoch(&self) -> bool {
        self.solve.last_bumped_reused_epoch()
    }

    /// Invalidates per-solve Taffy visit and virtual-grid identity tokens so post-commit
    /// solves (such as `live_size`) never reuse a prior commit's `measure_grid_children` skip.
    #[inline(always)]
    #[doc(hidden)] pub fn clear_solve_meta(&mut self) {
        self.solve.clear();
    }

    #[inline(always)]
    #[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn clear_same_grid(&mut self) {
        self.solve.clear_same_grid();
    }

    #[inline(always)]
    #[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn record_same_grid(&mut self, id: Option<NodeId>) {
        self.solve.record_same_grid(id);
    }

    #[inline(always)]
    #[cfg_attr(not(any(feature = "virtual-list", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn is_same_grid(&self, id: NodeId) -> bool {
        self.solve.is_same_grid(id)
    }

    /// Remaps stored slot indices simultaneously using a dense lookup table
    /// (`remap[old_slot] = new_slot`, with `u32::MAX` marking dead/removed slots).
    ///
    /// Entries mapping to `u32::MAX` or falling past `remap.len()` are evicted, and `synced_len`
    /// is cleared when `remap` is non-empty. Performs zero heap allocations.
    #[doc(hidden)] pub fn remap_slots_table(&mut self, remap: &[u32]) {
        if remap.is_empty() {
            return;
        }
        self.synced_len = None;
        if self.len == 0 {
            return;
        }
        if self.len > self.sparse.len() {
            for entry in &mut self.dense {
                let old = *entry;
                if old == EMPTY {
                    continue;
                }
                if let Some(&new_s) = remap.get(old as usize)
                    && new_s != EMPTY
                {
                    *entry = new_s;
                } else {
                    *entry = EMPTY;
                    self.len -= 1;
                }
            }
        }
        if !self.sparse.is_empty() {
            let mut removed = 0usize;
            self.sparse.retain(|_, idx| {
                if let Some(&new_s) = remap.get(*idx as usize)
                    && new_s != EMPTY
                {
                    *idx = new_s;
                    true
                } else {
                    removed += 1;
                    false
                }
            });
            self.len -= removed;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn get(&self, id: &NodeId) -> Option<usize> {
        let k = id.0;
        if let Ok(idx) = usize::try_from(k)
            && let Some(&slot) = self.dense.get(idx)
        {
            return (slot != EMPTY).then_some(slot as usize);
        }
        if self.sparse.is_empty() {
            return None;
        }
        self.sparse.get(&k).map(|&slot| slot as usize)
    }

    #[inline]
    #[doc(hidden)] pub fn contains_key(&self, id: &NodeId) -> bool { self.get(id).is_some() }
    #[inline]
    #[doc(hidden)] pub fn len(&self) -> usize { self.len }
    #[inline]
    #[doc(hidden)] pub fn is_empty(&self) -> bool { self.len == 0 }
    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn rebuilds(&self) -> u64 { self.rebuilds }

    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        self.dense
            .capacity()
            .saturating_mul(size_of::<u32>())
            .saturating_add(
                self.sparse
                    .capacity()
                    .saturating_mul(size_of::<(u64, u32)>().saturating_add(1)),
            )
    }

    #[doc(hidden)] pub fn rest_alive(&mut self, _slots: &[Node], _alive: &[u64], live_count: usize) {
        if self.len == self.sparse.len() {
            self.dense.clear();
        } else {
            let dense_cap = Self::dense_cap_for(live_count);
            if self.dense.len() > dense_cap {
                for (offset, &slot) in self.dense[dense_cap..].iter().enumerate() {
                    if slot != EMPTY {
                        let prev = self.sparse.insert((dense_cap + offset) as u64, slot);
                        debug_assert!(prev.is_none());
                    }
                }
                self.dense.truncate(dense_cap);
            }
            let new_len = self.dense.iter().rposition(|&s| s != EMPTY).map_or(0, |last| last + 1);
            self.dense.truncate(new_len);
        }
        let dense_floor = self.dense.len().saturating_mul(2).max(64);
        if self.dense.capacity() > dense_floor {
            self.dense.shrink_to(self.dense.len().max(64));
        }
        let sparse_target = self.sparse.len().saturating_mul(2).max(16);
        if self.sparse.capacity() > crate::runtime::hash_usable_cap(sparse_target) {
            self.sparse.shrink_to(sparse_target);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_invariants(idx: &NodeIndex) {
        let dense_live = idx.dense.iter().filter(|&&s| s != EMPTY).count();
        assert_eq!(idx.len(), dense_live + idx.sparse.len());
        assert_eq!(idx.is_empty(), idx.len() == 0);
        for &k in idx.sparse.keys() {
            if let Ok(i) = usize::try_from(k) {
                assert!(i >= idx.dense.len(), "sparse key {k} overlaps dense.len() {}", idx.dense.len());
            }
        }
    }

    #[test]
    fn inline_size_matches_previous_slot_map_layout() {
        assert_eq!(size_of::<Vec<u32>>(), size_of::<Vec<(NodeId, usize)>>());
        assert_eq!(size_of::<HashMap<u64, u32>>(), size_of::<HashMap<NodeId, usize>>());
    }

    #[test]
    fn sequential_dense_and_zero_id_keep_sparse_unallocated() {
        let mut idx = NodeIndex::default();
        assert!(idx.is_empty());
        assert_eq!(idx.retained_bytes(), 0);
        assert_eq!(idx.remove(&NodeId(0)), None);
        assert_eq!(idx.remove(&NodeId(1)), None);
        assert_eq!(idx.get(&NodeId(0)), None);

        assert_eq!(idx.insert_prev(NodeId(0), 7), None);
        assert_eq!(idx.get(&NodeId(0)), Some(7));
        assert_eq!(idx.insert_prev(NodeId(0), 9), Some(7));
        assert_eq!(idx.get(&NodeId(0)), Some(9));
        assert_eq!(idx.remove(&NodeId(0)), Some(9));
        assert_eq!(idx.get(&NodeId(0)), None);
        assert!(idx.is_empty());

        for i in 0..1024usize {
            assert_eq!(idx.insert_prev(NodeId((i + 1) as u64), i), None);
        }
        assert_eq!(idx.len(), 1024);
        assert_eq!(idx.sparse.capacity(), 0);
        assert!(idx.dense.capacity() >= 1025);
        assert_eq!(idx.retained_bytes(), idx.dense.capacity() * size_of::<u32>());
        for i in 0..1024usize {
            assert_eq!(idx.get(&NodeId((i + 1) as u64)), Some(i));
        }
        assert_invariants(&idx);
    }

    #[test]
    fn high_ids_spill_to_sparse_without_expanding_dense() {
        let mut idx = NodeIndex::default();
        let huge = u64::MAX - 1;
        let high = 1_000_000_000u64;
        assert_eq!(idx.insert_prev(NodeId(huge), 11), None);
        assert_eq!(idx.insert_prev(NodeId(high), 22), None);
        assert_eq!(idx.insert_prev(NodeId(300), 33), None);
        assert_eq!(idx.dense.capacity(), 0);
        assert_eq!(idx.sparse.len(), 3);
        assert_eq!(idx.len(), 3);
        assert_eq!(idx.get(&NodeId(huge)), Some(11));
        assert_eq!(idx.get(&NodeId(high)), Some(22));
        assert_eq!(idx.get(&NodeId(300)), Some(33));
        assert_eq!(idx.insert_prev(NodeId(high), 44), Some(22));
        assert_eq!(idx.len(), 3);
        assert_eq!(idx.get(&NodeId(high)), Some(44));
        assert_eq!(idx.retained_bytes(), idx.sparse.capacity() * (size_of::<(u64, u32)>() + 1));

        // Removing absent keys preserves synced_len; removing a present sparse key clears it.
        idx.set_pending_scan_flags(SCAN_TRAILING);
        idx.mark_synced(3);
        assert_eq!(idx.remove(&NodeId(1)), None);
        assert_eq!(idx.remove(&NodeId(999_999)), None);
        assert!(idx.is_synced_len(3));
        assert_eq!(idx.committed_scan_flags_if_synced(3), Some(SCAN_VALID | SCAN_TRAILING));
        assert_eq!(idx.remove(&NodeId(high)), Some(44));
        assert!(!idx.is_synced_len(3));
        assert_eq!(idx.len(), 2);
        assert_invariants(&idx);
    }

    #[test]
    fn growing_dense_promotes_sparse_and_preserves_disjointness() {
        let mut idx = NodeIndex::default();
        // Seed `sparse` with an id just above `MIN_DENSE_CAP` and a permanent outlier.
        assert_eq!(idx.insert_prev(NodeId(300), 77), None);
        assert_eq!(idx.insert_prev(NodeId(10_000_000), 88), None);
        assert_eq!(idx.sparse.len(), 2);

        // Insert `1..=255`: triggers geometric dense growth to 256, leaving 300 in sparse.
        for i in 1..=255usize {
            assert_eq!(idx.insert_prev(NodeId(i as u64), i), None);
        }
        assert_eq!(idx.len(), 257);
        assert!(idx.sparse.contains_key(&300));
        assert_invariants(&idx);

        // Now `len = 257`, so `dense_cap >= 514`: updating `300` promotes it from `sparse`
        // into `dense[300]` without duplicating `len`, and removing it does not resurrect `77`.
        assert_eq!(idx.insert_prev(NodeId(300), 99), Some(77));
        assert_eq!(idx.len(), 257);
        assert!(!idx.sparse.contains_key(&300));
        assert_eq!(idx.sparse.len(), 1);
        assert_eq!(idx.get(&NodeId(300)), Some(99));
        assert_invariants(&idx);

        assert_eq!(idx.remove(&NodeId(300)), Some(99));
        assert_eq!(idx.get(&NodeId(300)), None);
        assert_eq!(idx.len(), 256);
        assert_invariants(&idx);

        // Seed another sparse entry at `600`, then trigger growth past `600` via a sibling key.
        assert_eq!(idx.insert_prev(NodeId(600), 55), None);
        assert!(idx.sparse.contains_key(&600));
        for i in 256..=512usize {
            if i != 300 {
                idx.insert(NodeId(i as u64), i);
            }
        }
        assert_eq!(idx.insert_prev(NodeId(513), 513), None);
        assert!(!idx.sparse.contains_key(&600));
        assert_eq!(idx.get(&NodeId(600)), Some(55));
        assert_eq!(idx.get(&NodeId(10_000_000)), Some(88));
        assert_invariants(&idx);
    }

    #[test]
    fn rebuild_retains_capacity_and_tracks_rebuilds() {
        let mut idx = NodeIndex::default();
        assert_eq!(idx.rebuilds(), 0);
        idx.rebuild(500);
        assert_eq!(idx.rebuilds(), 1);
        let cap = idx.dense.capacity();
        assert!(cap >= 501);
        // Reverse insertion stays in `dense` because `rebuild` reserved `dense` capacity.
        for i in (0..500usize).rev() {
            idx.insert(NodeId((i + 1) as u64), i);
        }
        assert_eq!(idx.sparse.capacity(), 0);
        assert_eq!(idx.dense.capacity(), cap);

        idx.set_pending_scan_flags(SCAN_TRAILING);
        idx.mark_synced(500);
        idx.rebuild(0);
        assert_eq!(idx.rebuilds(), 2);
        assert!(idx.is_empty());
        assert!(!idx.is_synced_len(0));
        assert_eq!(idx.committed_scan_flags_if_synced(0), None);
        assert_eq!(idx.dense.capacity(), cap);
        assert_invariants(&idx);
    }

    #[test]
    fn mark_synced_unscanned_sets_len_and_drops_scan_flags() {
        let mut idx = NodeIndex::default();
        idx.rebuild(2);
        idx.insert(NodeId(1), 0);
        idx.insert(NodeId(2), 1);
        idx.set_pending_scan_flags(SCAN_TRAILING);
        idx.mark_synced_unscanned(2);
        assert!(idx.is_synced_len(2));
        assert_eq!(idx.committed_scan_flags_if_synced(2), None);

        // Staged flags must be cleared so a later `mark_synced` cannot promote them.
        idx.mark_synced(2);
        assert_eq!(idx.committed_scan_flags_if_synced(2), None);

        // Mismatched length clears synchronization instead of claiming parity.
        idx.mark_synced_unscanned(3);
        assert!(!idx.is_synced_len(3));
        assert!(!idx.is_synced_len(2));
    }

    #[test]
    fn remap_slots_table_updates_dense_and_sparse_and_evicts_dead() {
        let mut idx = NodeIndex::default();
        idx.rebuild(4);
        idx.insert(NodeId(1), 0);
        idx.insert(NodeId(2), 5);
        idx.insert(NodeId(500), 1);
        idx.insert(NodeId(900), 2);
        idx.mark_synced(4);
        assert_eq!(idx.sparse.len(), 2);

        // Empty table is a no-op and preserves `synced_len`.
        idx.remap_slots_table(&[]);
        assert!(idx.is_synced_len(4));
        assert_eq!(idx.len(), 4);

        // Swap 0 <-> 2, evict 1 via `u32::MAX`, and evict 5 via out-of-bounds.
        idx.remap_slots_table(&[2, u32::MAX, 0]);
        assert!(!idx.is_synced_len(4));
        assert_eq!(idx.len(), 2);
        assert_eq!(idx.get(&NodeId(1)), Some(2));
        assert_eq!(idx.get(&NodeId(500)), None);
        assert_eq!(idx.get(&NodeId(900)), Some(0));
        assert_eq!(idx.get(&NodeId(2)), None);
        assert_invariants(&idx);
    }

    #[test]
    fn rest_alive_demotes_tail_shrinks_and_is_idempotent() {
        let mut idx = NodeIndex::default();
        for i in 1..=2000usize {
            idx.insert(NodeId(i as u64), i - 1);
        }
        assert_eq!(idx.sparse.capacity(), 0);
        let peak_bytes = idx.retained_bytes();
        // Remove 1..=1999, leaving only id 2000 in the dense tail.
        for i in 1..2000usize {
            assert_eq!(idx.remove(&NodeId(i as u64)), Some(i - 1));
        }
        idx.mark_synced(1);
        idx.rest_alive(&[], &[], 1);
        assert_eq!(idx.len(), 1);
        assert!(idx.is_synced_len(1));
        assert_eq!(idx.get(&NodeId(2000)), Some(1999));
        assert!(idx.dense.is_empty());
        assert!(idx.dense.capacity() <= 64);
        assert!(idx.sparse.contains_key(&2000));
        assert!(idx.retained_bytes() < peak_bytes);
        assert_invariants(&idx);

        // Repeated rest does not change backing pointers or capacities.
        let dense_ptr = idx.dense.as_ptr();
        let dense_cap = idx.dense.capacity();
        let sparse_cap = idx.sparse.capacity();
        idx.rest_alive(&[], &[], 1);
        assert_eq!(idx.dense.as_ptr(), dense_ptr);
        assert_eq!(idx.dense.capacity(), dense_cap);
        assert_eq!(idx.sparse.capacity(), sparse_cap);
    }
}
