//! Bounded resident-texture LRU tracking, per-device visibility-pin protection, and stale eviction
//! for [`super::ImageUploadWorker`].
//!
//! These LRU eviction paths never nest `worker.state` and [`GpuResidentSlot`]'s internal mutex:
//! candidate selection
//! releases `worker.state` before calling [`GpuResidentSlot::is_pinned_for_device`] or
//! [`GpuResidentSlot::evict_device_if_unpinned`], and any candidate that gets pinned concurrently
//! is restored to the LRU with deduplicated byte accounting.

use std::collections::VecDeque;
use std::sync::{Arc, Weak};

use rune_core::FxHashSet;
use rune_image::{GpuImageUploader, GpuResidentSlot};

use super::{ImageUploadWorker, WORKER_REGISTRY, WorkerState};

const TOUCHED_SCRATCH_MAX_CAP: usize = 256;

pub(super) struct ResidentRecord {
    pub(super) slot: Weak<GpuResidentSlot>,
    // Cached `Weak::as_ptr(&slot).addr()`. `slot` keeps the `ArcInner` control block allocated
    // until dropped, so no distinct live `Arc` can reuse this address while the record exists.
    pub(super) slot_ptr: usize,
    pub(super) bytes: u64,
    pub(super) last_used: rune_core::time::Instant,
}

impl ResidentRecord {
    #[inline]
    pub(super) fn new(
        slot: Weak<GpuResidentSlot>,
        bytes: u64,
        last_used: rune_core::time::Instant,
    ) -> Self {
        let slot_ptr = Weak::as_ptr(&slot).addr();
        Self { slot, slot_ptr, bytes, last_used }
    }
}

#[inline]
fn remove_at(lru: &mut VecDeque<ResidentRecord>, idx: usize) -> Option<ResidentRecord> {
    if idx == 0 {
        lru.pop_front()
    } else {
        lru.remove(idx)
    }
}

fn reap_dead_locked(st: &mut WorkerState) -> bool {
    let mut reaped_bytes = 0u64;
    let mut removed = false;
    st.lru.retain(|rec| {
        if rec.slot.strong_count() == 0 {
            reaped_bytes = reaped_bytes.saturating_add(rec.bytes);
            removed = true;
            false
        } else {
            true
        }
    });
    if removed {
        st.resident_bytes = st.resident_bytes.saturating_sub(reaped_bytes);
        st.lru_front_gen = st.lru_front_gen.wrapping_add(1);
        if st.lru.len() <= 1 {
            st.lru_sorted = true;
        }
    }
    removed
}

fn touch_matching_ptrs_locked(
    st: &mut WorkerState,
    now: rune_core::time::Instant,
    mut matches_ptr: impl FnMut(usize) -> bool,
) {
    let len = st.lru.len();
    if len == 0 {
        return;
    }
    let mut touched = std::mem::take(&mut st.touched_scratch);
    touched.clear();
    for _ in 0..len {
        let Some(mut rec) = st.lru.pop_front() else {
            break;
        };
        if matches_ptr(rec.slot_ptr) && rec.slot.strong_count() > 0 {
            rec.last_used = now;
            touched.push(rec);
        } else {
            st.lru.push_back(rec);
        }
    }
    if !touched.is_empty() {
        if st.lru.is_empty() {
            st.lru_sorted = true;
        } else if st.lru.back().is_some_and(|back| now < back.last_used) {
            st.lru_sorted = false;
        }
        st.lru_front_gen = st.lru_front_gen.wrapping_add(1);
        for rec in touched.drain(..) {
            st.lru.push_back(rec);
        }
    }
    if touched.capacity() > TOUCHED_SCRATCH_MAX_CAP {
        touched.shrink_to(TOUCHED_SCRATCH_MAX_CAP);
    }
    st.touched_scratch = touched;
}

fn restore_record_locked(st: &mut WorkerState, rec: ResidentRecord) {
    if rec.slot.strong_count() == 0 {
        return;
    }
    if let Some(pos) = st.lru.iter().position(|r| r.slot_ptr == rec.slot_ptr) {
        if rec.last_used > st.lru[pos].last_used {
            st.lru[pos].last_used = rec.last_used;
            if st
                .lru
                .get(pos + 1)
                .is_some_and(|next| rec.last_used > next.last_used)
            {
                st.lru_sorted = false;
            }
        }
        return;
    }
    st.resident_bytes = st.resident_bytes.saturating_add(rec.bytes);
    if st.lru_sorted {
        if st.lru.back().is_none_or(|b| b.last_used <= rec.last_used) {
            st.lru.push_back(rec);
            return;
        }
        st.lru_front_gen = st.lru_front_gen.wrapping_add(1);
        if st.lru.front().is_some_and(|f| f.last_used > rec.last_used) {
            st.lru.push_front(rec);
            return;
        }
        let pos = st.lru.partition_point(|r| r.last_used <= rec.last_used);
        st.lru.insert(pos, rec);
        return;
    }
    st.lru_front_gen = st.lru_front_gen.wrapping_add(1);
    let pos = st
        .lru
        .iter()
        .position(|r| r.last_used > rec.last_used)
        .unwrap_or(st.lru.len());
    st.lru.insert(pos, rec);
}

fn record_resident_locked(
    st: &mut WorkerState,
    slot: Weak<GpuResidentSlot>,
    bytes: u64,
    now: rune_core::time::Instant,
) {
    reap_dead_locked(st);
    let rec = ResidentRecord::new(slot, bytes, now);
    if let Some(pos) = st.lru.iter().position(|r| r.slot_ptr == rec.slot_ptr)
        && let Some(old) = remove_at(&mut st.lru, pos)
    {
        st.resident_bytes = st.resident_bytes.saturating_sub(old.bytes);
        st.lru_front_gen = st.lru_front_gen.wrapping_add(1);
    }
    if st.lru.back().is_some_and(|back| now < back.last_used) {
        st.lru_sorted = false;
    } else if st.lru.is_empty() {
        st.lru_sorted = true;
    }
    st.lru.push_back(rec);
    st.resident_bytes = st.resident_bytes.saturating_add(bytes);
}

/// Retains `Arc<GpuResidentSlot>` handles for skipped candidates to prevent ABA pointer reuse
/// across repeated eviction passes, switching to a hash set once more than 16 slots are skipped.
#[derive(Default)]
pub(super) struct SkipSet {
    arcs: Vec<Arc<GpuResidentSlot>>,
    ptrs: Option<FxHashSet<usize>>,
}

impl SkipSet {
    fn push(&mut self, slot: Arc<GpuResidentSlot>) {
        let ptr = Arc::as_ptr(&slot).addr();
        if let Some(ptrs) = self.ptrs.as_mut() {
            if ptrs.insert(ptr) {
                self.arcs.push(slot);
            }
            return;
        }
        if self.arcs.iter().any(|s| Arc::as_ptr(s).addr() == ptr) {
            return;
        }
        self.arcs.push(slot);
        if self.arcs.len() > 16 {
            self.ptrs = Some(self.arcs.iter().map(|s| Arc::as_ptr(s).addr()).collect());
        }
    }

    pub(super) fn contains_ptr(&self, ptr: usize) -> bool {
        match &self.ptrs {
            Some(ptrs) => ptrs.contains(&ptr),
            None => self.arcs.iter().any(|s| Arc::as_ptr(s).addr() == ptr),
        }
    }

    fn retain_where(&mut self, mut keep: impl FnMut(&Arc<GpuResidentSlot>) -> bool) -> usize {
        let before = self.arcs.len();
        self.arcs.retain(|s| {
            if keep(s) {
                true
            } else {
                if let Some(ptrs) = self.ptrs.as_mut() {
                    ptrs.remove(&Arc::as_ptr(s).addr());
                }
                false
            }
        });
        before - self.arcs.len()
    }
}

pub(super) fn evict_slots_unconditional(device_key: u64, evicted: Vec<Arc<GpuResidentSlot>>) {
    for slot in evicted {
        slot.evict_device(device_key);
    }
}

/// Outcome of popping the next over-budget LRU candidate under `worker.state`.
pub(super) enum PopCandidate {
    Ready(ResidentRecord, Arc<GpuResidentSlot>),
    Exhausted,
    UnderBudget,
}

/// Reaps dead `Weak` entries, then pops the single least-recently-used live candidate (oldest
/// `last_used`, oldest queue position on ties) not matching `keep_slot` or `skipped` while the
/// worker exceeds `max_entries` or `max_bytes`, advancing `scan_cursor` monotonically across
/// skipped entries.
///
/// Only resets `scan_cursor` to `0` (and bumps `lru_front_gen`) when reaping actually removes a
/// dead entry or when an unsorted deque is sorted. Any dead `Weak` encountered at `scan_cursor`
/// after reaping is also reaped inline. Does not lock any `GpuResidentSlot`; callers must release
/// `worker.state` and pass any returned candidate to [`ImageUploadWorker::commit_eviction_candidate`].
pub(super) fn pop_next_over_budget_locked(
    st: &mut WorkerState,
    keep_slot: Option<&Weak<GpuResidentSlot>>,
    skipped: &SkipSet,
    scan_cursor: &mut usize,
) -> PopCandidate {
    if reap_dead_locked(st) {
        *scan_cursor = 0;
    }
    if st.lru.len() <= st.max_entries && st.resident_bytes <= st.max_bytes {
        return PopCandidate::UnderBudget;
    }
    if !st.lru_sorted {
        st.lru.make_contiguous().sort_by_key(|r| r.last_used);
        st.lru_sorted = true;
        st.lru_front_gen = st.lru_front_gen.wrapping_add(1);
        *scan_cursor = 0;
    } else {
        if *scan_cursor > st.lru.len() {
            *scan_cursor = 0;
        }
        debug_assert!(
            st.lru
                .iter()
                .zip(st.lru.iter().skip(1))
                .all(|(a, b)| a.last_used <= b.last_used),
            "lru_sorted out of sync with deque ordering"
        );
    }
    let keep_ptr = keep_slot.map(|k| Weak::as_ptr(k).addr());
    while st.lru.len() > st.max_entries || st.resident_bytes > st.max_bytes {
        let Some(rec) = st.lru.get(*scan_cursor) else {
            return PopCandidate::Exhausted;
        };
        let slot_ptr = rec.slot_ptr;
        if rec.slot.strong_count() == 0 {
            if let Some(dead) = remove_at(&mut st.lru, *scan_cursor) {
                st.resident_bytes = st.resident_bytes.saturating_sub(dead.bytes);
                st.lru_front_gen = st.lru_front_gen.wrapping_add(1);
            }
            continue;
        }
        if keep_ptr == Some(slot_ptr) || skipped.contains_ptr(slot_ptr) {
            *scan_cursor += 1;
            continue;
        }
        let Some(arc) = rec.slot.upgrade() else {
            if let Some(dead) = remove_at(&mut st.lru, *scan_cursor) {
                st.resident_bytes = st.resident_bytes.saturating_sub(dead.bytes);
                st.lru_front_gen = st.lru_front_gen.wrapping_add(1);
            }
            continue;
        };
        let Some(rec) = remove_at(&mut st.lru, *scan_cursor) else {
            continue;
        };
        st.resident_bytes = st.resident_bytes.saturating_sub(rec.bytes);
        st.lru_front_gen = st.lru_front_gen.wrapping_add(1);
        return PopCandidate::Ready(rec, arc);
    }
    PopCandidate::UnderBudget
}

fn drain_stale_locked(
    st: &mut WorkerState,
    keep_slot_ptrs: &rune_core::HashSet<usize>,
    now: rune_core::time::Instant,
    min_age: std::time::Duration,
) -> Vec<(ResidentRecord, Arc<GpuResidentSlot>)> {
    let mut out = Vec::new();
    let len = st.lru.len();
    let mut removed_bytes = 0u64;
    let mut removed_any = false;
    let mut prev_last_used: Option<rune_core::time::Instant> = None;
    let mut still_sorted = true;
    for _ in 0..len {
        let Some(mut rec) = st.lru.pop_front() else {
            break;
        };
        if rec.slot.strong_count() == 0 {
            removed_bytes = removed_bytes.saturating_add(rec.bytes);
            removed_any = true;
            continue;
        }
        let keep = if keep_slot_ptrs.contains(&rec.slot_ptr) {
            rec.last_used = now;
            true
        } else {
            now.saturating_duration_since(rec.last_used) < min_age
        };
        if keep {
            if prev_last_used.is_some_and(|prev| rec.last_used < prev) {
                still_sorted = false;
            }
            prev_last_used = Some(rec.last_used);
            st.lru.push_back(rec);
            continue;
        }
        removed_bytes = removed_bytes.saturating_add(rec.bytes);
        removed_any = true;
        if let Some(s) = rec.slot.upgrade() {
            out.push((rec, s));
        }
    }
    if removed_any {
        st.resident_bytes = st.resident_bytes.saturating_sub(removed_bytes);
        st.lru_front_gen = st.lru_front_gen.wrapping_add(1);
    }
    st.lru_sorted = still_sorted;
    out
}

#[cold]
#[inline(never)]
pub(super) fn touch_active_for_device_cold(
    device_key: u64,
    active_slot_ptrs: &rune_core::HashSet<usize>,
    now: rune_core::time::Instant,
) {
    let worker = WORKER_REGISTRY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find_map(|(_, w)| w.upgrade().filter(|u| u.device_key == device_key));
    let Some(worker) = worker else { return };
    let mut st = worker.state.lock().unwrap_or_else(|e| e.into_inner());
    touch_matching_ptrs_locked(&mut st, now, |ptr| active_slot_ptrs.contains(&ptr));
}

/// Evicts off-thread standalone GPU textures on `device_key` not pinned on `device_key` and not
/// present in `keep_slot_ptrs` whose device-wide `last_used` timestamp is at least `min_age` old.
#[cold]
#[inline(never)]
pub(super) fn evict_stale_for_device_cold(
    device_key: u64,
    keep_slot_ptrs: &rune_core::HashSet<usize>,
    now: rune_core::time::Instant,
    min_age: std::time::Duration,
) -> bool {
    let worker = WORKER_REGISTRY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find_map(|(_, w)| w.upgrade().filter(|u| u.device_key == device_key));
    let Some(worker) = worker else { return false };
    worker.drain_staging_pool();
    let candidates = {
        let mut st = worker.state.lock().unwrap_or_else(|e| e.into_inner());
        drain_stale_locked(&mut st, keep_slot_ptrs, now, min_age)
    };
    let mut dropped = false;
    let mut restore_recs: Vec<ResidentRecord> = Vec::new();
    let mut restore_arcs: Vec<Arc<GpuResidentSlot>> = Vec::new();
    for (mut rec, arc) in candidates {
        if arc.evict_device_if_unpinned(device_key) {
            dropped = true;
        } else {
            rec.last_used = now;
            restore_recs.push(rec);
            restore_arcs.push(arc);
        }
    }
    if !restore_recs.is_empty() {
        let drop_dead = {
            let mut st = worker.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed || !worker.is_live() {
                true
            } else {
                for rec in restore_recs {
                    restore_record_locked(&mut st, rec);
                }
                false
            }
        };
        if drop_dead {
            evict_slots_unconditional(device_key, restore_arcs);
        } else {
            drop(restore_arcs);
            // An `on_slots_unpinned` racing while candidates were temporarily popped may have seen
            // a depressed `resident_bytes` and skipped trimming; re-check budget after restoring.
            worker.evict_over_budget(None);
        }
    }
    dropped
}

impl ImageUploadWorker {
    /// Attempts to evict a popped candidate on `self.device_key` strictly outside `self.state`.
    /// Returns `true` if evicted (unpinned) or `false` if a concurrent pin kept it resident (after
    /// restoring `rec` to `self.state`, or evicting unconditionally if the worker has since closed).
    /// Restores a candidate whose eviction was rejected because of a pin, evicting it
    /// unconditionally instead if the worker closed while unlocked. Returns `true` when a
    /// post-restore check (strictly outside `self.state`) shows the slot was unpinned before the
    /// restore completed.
    pub(super) fn restore_rejected_candidate(
        &self,
        rec: ResidentRecord,
        arc: &Arc<GpuResidentSlot>,
    ) -> bool {
        let drop_dead = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed || !self.is_live() {
                true
            } else {
                restore_record_locked(&mut st, rec);
                false
            }
        };
        if drop_dead {
            arc.evict_device(self.device_key);
            return false;
        }
        !arc.is_pinned_for_device(self.device_key)
    }

    pub(super) fn commit_eviction_candidate(
        &self,
        rec: ResidentRecord,
        arc: Arc<GpuResidentSlot>,
    ) -> bool {
        if arc.evict_device_if_unpinned(self.device_key) {
            return true;
        }
        let _unpinned = self.restore_rejected_candidate(rec, &arc);
        false
    }

    pub(super) fn evict_over_budget(&self, keep_slot: Option<&Weak<GpuResidentSlot>>) {
        let maybe_pinned: Vec<Arc<GpuResidentSlot>> = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed {
                return;
            }
            reap_dead_locked(&mut st);
            if st.lru.len() <= st.max_entries && st.resident_bytes <= st.max_bytes {
                return;
            }
            st.lru
                .iter()
                .filter_map(|r| r.slot.upgrade().filter(|s| s.has_any_pin()))
                .collect()
        };
        let mut skipped = SkipSet::default();
        for slot in maybe_pinned {
            if slot.is_pinned_for_device(self.device_key) {
                skipped.push(slot);
            }
        }
        self.evict_over_budget_with_skipped(keep_slot, skipped, false);
    }

    pub(super) fn evict_over_budget_with_skipped(
        &self,
        keep_slot: Option<&Weak<GpuResidentSlot>>,
        mut skipped: SkipSet,
        mut restored_any: bool,
    ) {
        const MAX_RECHECK_ROUNDS: usize = 4;
        let mut recheck_rounds = 0usize;
        let mut scan_cursor = 0usize;
        let mut seen_gen: Option<u64> = None;
        loop {
            let candidate = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.closed {
                    return;
                }
                if seen_gen != Some(st.lru_front_gen) {
                    scan_cursor = 0;
                }
                let next =
                    pop_next_over_budget_locked(&mut st, keep_slot, &skipped, &mut scan_cursor);
                seen_gen = Some(st.lru_front_gen);
                next
            };
            match candidate {
                PopCandidate::Ready(rec, arc) => {
                    if !self.commit_eviction_candidate(rec, Arc::clone(&arc)) {
                        restored_any = true;
                        skipped.push(arc);
                    }
                }
                PopCandidate::UnderBudget => break,
                PopCandidate::Exhausted => {
                    if !restored_any || recheck_rounds >= MAX_RECHECK_ROUNDS {
                        break;
                    }
                    // Re-check skipped entries strictly outside `self.state` after any restore so
                    // an unpin whose `on_slots_unpinned` ran while `resident_bytes` was temporarily
                    // reduced cannot leave the worker over budget.
                    recheck_rounds += 1;
                    restored_any = false;
                    seen_gen = None;
                    scan_cursor = 0;
                    if skipped.retain_where(|s| s.is_pinned_for_device(self.device_key)) == 0 {
                        break;
                    }
                }
            }
        }
    }

    pub(super) fn record_resident(&self, slot: Weak<GpuResidentSlot>, bytes: u64) {
        if rune_image::gpu_budget_active() {
            // Process-wide GPU residency budget owns LRU eviction & device-loss teardown in O(1);
            // avoid O(N) worker LRU scans when tracking thousands of heads (#6505).
            if !self.is_live()
                && let Some(old) = slot.upgrade()
            {
                old.evict_device(self.device_key);
            }
            return;
        }
        if slot.strong_count() == 0 {
            return;
        }
        let now = rune_core::time::now();
        let closed_slot = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed || !self.is_live() {
                slot.upgrade()
            } else {
                record_resident_locked(&mut st, Weak::clone(&slot), bytes, now);
                None
            }
        };
        if let Some(old) = closed_slot {
            old.evict_device(self.device_key);
            return;
        }
        self.evict_over_budget(Some(&slot));
    }

    pub(super) fn on_slots_unpinned(&self, slots: &[Arc<GpuResidentSlot>]) {
        if slots.is_empty() || rune_image::gpu_budget_active() {
            return;
        }
        let now = rune_core::time::now();
        {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed {
                return;
            }
            if slots.len() <= 16 {
                let mut ptrs = [0usize; 16];
                for (dst, s) in ptrs.iter_mut().zip(slots.iter()) {
                    *dst = Arc::as_ptr(s).addr();
                }
                let slice = &ptrs[..slots.len()];
                touch_matching_ptrs_locked(&mut st, now, |ptr| slice.contains(&ptr));
            } else {
                let ptrs: FxHashSet<usize> =
                    slots.iter().map(|s| Arc::as_ptr(s).addr()).collect();
                touch_matching_ptrs_locked(&mut st, now, |ptr| ptrs.contains(&ptr));
            }
        }
        self.evict_over_budget(None);
    }
}

#[cfg(test)]
#[path = "lru_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "lru_fast_tests.rs"]
mod lru_fast_tests;
