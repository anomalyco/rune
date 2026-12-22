//! Bounded resident-texture LRU tracking, per-device visibility-pin protection, and stale eviction
//! for [`super::ImageUploadWorker`].
//!
//! These LRU eviction paths never nest `worker.state` and [`GpuResidentSlot`]'s internal mutex:
//! candidate selection
//! releases `worker.state` before calling [`GpuResidentSlot::is_pinned_for_device`] or
//! [`GpuResidentSlot::evict_device_if_unpinned`], and any candidate that gets pinned concurrently
//! is restored to the LRU with deduplicated byte accounting.

use std::sync::{Arc, Weak};

use rune_core::FxHashSet;
use rune_image::{GpuImageUploader, GpuResidentSlot};

use super::{ImageUploadWorker, WORKER_REGISTRY, WorkerState};

pub(super) struct ResidentRecord {
    pub(super) slot: Weak<GpuResidentSlot>,
    pub(super) bytes: u64,
    pub(super) last_used: rune_core::time::Instant,
}

fn reap_dead_locked(st: &mut WorkerState) {
    let mut i = 0;
    while i < st.lru.len() {
        if st.lru[i].slot.strong_count() == 0
            && let Some(dead) = st.lru.remove(i)
        {
            st.resident_bytes = st.resident_bytes.saturating_sub(dead.bytes);
        } else {
            i += 1;
        }
    }
}

fn touch_matching_locked(
    st: &mut WorkerState,
    now: rune_core::time::Instant,
    mut matches: impl FnMut(&Arc<GpuResidentSlot>) -> bool,
) {
    let mut touched = Vec::new();
    let mut i = 0;
    while i < st.lru.len() {
        if st.lru[i].slot.upgrade().is_some_and(|s| matches(&s))
            && let Some(mut rec) = st.lru.remove(i)
        {
            rec.last_used = now;
            touched.push(rec);
        } else {
            i += 1;
        }
    }
    st.lru.extend(touched);
}

fn restore_record_locked(st: &mut WorkerState, rec: ResidentRecord) {
    if rec.slot.strong_count() == 0 {
        return;
    }
    if let Some(existing) = st.lru.iter_mut().find(|r| Weak::ptr_eq(&r.slot, &rec.slot)) {
        if rec.last_used > existing.last_used {
            existing.last_used = rec.last_used;
        }
        return;
    }
    st.resident_bytes = st.resident_bytes.saturating_add(rec.bytes);
    let pos = st
        .lru
        .iter()
        .position(|r| r.last_used > rec.last_used)
        .unwrap_or(st.lru.len());
    st.lru.insert(pos, rec);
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
        let ptr = Arc::as_ptr(&slot) as usize;
        if let Some(ptrs) = self.ptrs.as_mut() {
            if ptrs.insert(ptr) {
                self.arcs.push(slot);
            }
            return;
        }
        if self.arcs.iter().any(|s| Arc::ptr_eq(s, &slot)) {
            return;
        }
        self.arcs.push(slot);
        if self.arcs.len() > 16 {
            self.ptrs = Some(self.arcs.iter().map(|s| Arc::as_ptr(s) as usize).collect());
        }
    }

    fn contains(&self, slot: &Arc<GpuResidentSlot>) -> bool {
        match &self.ptrs {
            Some(ptrs) => ptrs.contains(&(Arc::as_ptr(slot) as usize)),
            None => self.arcs.iter().any(|s| Arc::ptr_eq(s, slot)),
        }
    }

    fn retain_where(&mut self, mut keep: impl FnMut(&Arc<GpuResidentSlot>) -> bool) -> usize {
        let before = self.arcs.len();
        self.arcs.retain(|s| {
            if keep(s) {
                true
            } else {
                if let Some(ptrs) = self.ptrs.as_mut() {
                    ptrs.remove(&(Arc::as_ptr(s) as usize));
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

/// Reaps dead `Weak` entries and pops the single least-recently-used candidate (oldest
/// `last_used`, oldest queue position on ties) not matching `keep_slot` or `skipped` while the
/// worker exceeds `max_entries` or `max_bytes`.
///
pub(super) enum PopCandidate {
    Ready(ResidentRecord, Arc<GpuResidentSlot>),
    Exhausted,
    UnderBudget,
}

/// Does not lock any `GpuResidentSlot`; callers must release `worker.state` and pass any returned
/// candidate to [`ImageUploadWorker::commit_eviction_candidate`].
pub(super) fn pop_next_over_budget_locked(
    st: &mut WorkerState,
    keep_slot: Option<&Weak<GpuResidentSlot>>,
    skipped: &SkipSet,
) -> PopCandidate {
    reap_dead_locked(st);
    while st.lru.len() > st.max_entries || st.resident_bytes > st.max_bytes {
        let mut dead_idx: Option<usize> = None;
        let mut victim: Option<(usize, rune_core::time::Instant, Arc<GpuResidentSlot>)> = None;
        for (i, rec) in st.lru.iter().enumerate() {
            let Some(arc) = rec.slot.upgrade() else {
                dead_idx = Some(i);
                break;
            };
            if keep_slot.is_some_and(|k| Weak::ptr_eq(&rec.slot, k)) || skipped.contains(&arc) {
                continue;
            }
            if victim
                .as_ref()
                .is_none_or(|(_, oldest, _)| rec.last_used < *oldest)
            {
                victim = Some((i, rec.last_used, arc));
            }
        }
        if let Some(i) = dead_idx {
            if let Some(dead) = st.lru.remove(i) {
                st.resident_bytes = st.resident_bytes.saturating_sub(dead.bytes);
            }
            continue;
        }
        let Some((idx, _, arc)) = victim else {
            return PopCandidate::Exhausted;
        };
        let Some(rec) = st.lru.remove(idx) else {
            continue;
        };
        st.resident_bytes = st.resident_bytes.saturating_sub(rec.bytes);
        return PopCandidate::Ready(rec, arc);
    }
    PopCandidate::UnderBudget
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
    touch_matching_locked(&mut st, now, |s| {
        active_slot_ptrs.contains(&(Arc::as_ptr(s) as usize))
    });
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
    let candidates: Vec<(ResidentRecord, Arc<GpuResidentSlot>)> = {
        let mut st = worker.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        let mut i = 0;
        while i < st.lru.len() {
            let live = st.lru[i].slot.upgrade();
            if let Some(ref s) = live
                && keep_slot_ptrs.contains(&(Arc::as_ptr(s) as usize))
            {
                st.lru[i].last_used = now;
                i += 1;
                continue;
            }
            if live.is_some() && now.saturating_duration_since(st.lru[i].last_used) < min_age {
                i += 1;
                continue;
            }
            if let Some(old) = st.lru.remove(i) {
                st.resident_bytes = st.resident_bytes.saturating_sub(old.bytes);
                if let Some(s) = live {
                    out.push((old, s));
                }
            }
        }
        out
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
        loop {
            let candidate = {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if st.closed {
                    return;
                }
                pop_next_over_budget_locked(&mut st, keep_slot, &skipped)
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
                reap_dead_locked(&mut st);
                if let Some(pos) = st.lru.iter().position(|r| Weak::ptr_eq(&r.slot, &slot))
                    && let Some(old) = st.lru.remove(pos)
                {
                    st.resident_bytes = st.resident_bytes.saturating_sub(old.bytes);
                }
                st.lru.push_back(ResidentRecord {
                    slot: Weak::clone(&slot),
                    bytes,
                    last_used: now,
                });
                st.resident_bytes = st.resident_bytes.saturating_add(bytes);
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
                touch_matching_locked(&mut st, now, |s| slots.iter().any(|u| Arc::ptr_eq(s, u)));
            } else {
                let ptrs: FxHashSet<usize> =
                    slots.iter().map(|s| Arc::as_ptr(s) as usize).collect();
                touch_matching_locked(&mut st, now, |s| ptrs.contains(&(Arc::as_ptr(s) as usize)));
            }
        }
        self.evict_over_budget(None);
    }
}

#[cfg(test)]
#[path = "lru_tests.rs"]
mod tests;
