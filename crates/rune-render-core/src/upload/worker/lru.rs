//! Bounded resident-texture LRU tracking, visibility-pin protection, and stale eviction for
//! [`super::ImageUploadWorker`].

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

pub(super) fn evict_slots(device_key: u64, evicted: Vec<Arc<GpuResidentSlot>>) {
    for slot in evicted {
        slot.evict_device(device_key);
    }
}

/// Removes dead `Weak` entries and pops the least-recently-used unpinned entries (strictly
/// oldest `last_used`, oldest queue position on ties) while `lru.len() > max_entries` or
/// `resident_bytes > max_bytes`.
///
/// Entries that are currently pinned (`GpuResidentSlot::is_pinned`) or match `keep_slot` are
/// never evicted; if only protected entries remain, the loop stops and allows the worker to stay
/// temporarily above its soft limit until an image leaves the screen.
pub(super) fn pop_over_budget_locked(
    st: &mut WorkerState,
    keep_slot: Option<&Weak<GpuResidentSlot>>,
) -> Vec<Arc<GpuResidentSlot>> {
    let mut evicted = Vec::new();
    reap_dead_locked(st);
    while st.lru.len() > st.max_entries || st.resident_bytes > st.max_bytes {
        let mut dead_idx: Option<usize> = None;
        let mut victim: Option<(usize, rune_core::time::Instant, Arc<GpuResidentSlot>)> = None;
        for (i, rec) in st.lru.iter().enumerate() {
            let Some(arc) = rec.slot.upgrade() else {
                dead_idx = Some(i);
                break;
            };
            if keep_slot.is_some_and(|k| Weak::ptr_eq(&rec.slot, k)) || arc.is_pinned() {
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
        let Some((idx, _, arc)) = victim else { break };
        if let Some(old) = st.lru.remove(idx) {
            st.resident_bytes = st.resident_bytes.saturating_sub(old.bytes);
        }
        evicted.push(arc);
    }
    evicted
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

/// Evicts off-thread standalone GPU textures on `device_key` not pinned and not present in
/// `keep_slot_ptrs` whose device-wide `last_used` timestamp is at least `min_age` old (preserving
/// textures shown in this or any sibling window sharing the device).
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
    let evicted: Vec<Arc<GpuResidentSlot>> = {
        let mut st = worker.state.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        let mut i = 0;
        while i < st.lru.len() {
            let live = st.lru[i].slot.upgrade();
            if let Some(ref s) = live
                && (s.is_pinned() || keep_slot_ptrs.contains(&(Arc::as_ptr(s) as usize)))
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
                    out.push(s);
                }
            }
        }
        out
    };
    let dropped = !evicted.is_empty();
    evict_slots(device_key, evicted);
    dropped
}

impl ImageUploadWorker {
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
        let evicted = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed || !self.is_live() {
                slot.upgrade().into_iter().collect()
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
                pop_over_budget_locked(&mut st, Some(&slot))
            }
        };
        evict_slots(self.device_key, evicted);
    }

    pub(super) fn on_slots_unpinned(&self, slots: &[Arc<GpuResidentSlot>]) {
        if slots.is_empty() || rune_image::gpu_budget_active() {
            return;
        }
        let now = rune_core::time::now();
        let evicted = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if st.closed {
                return;
            }
            if slots.len() <= 16 {
                touch_matching_locked(&mut st, now, |s| {
                    slots.iter().any(|u| Arc::ptr_eq(s, u))
                });
            } else {
                let ptrs: FxHashSet<usize> =
                    slots.iter().map(|s| Arc::as_ptr(s) as usize).collect();
                touch_matching_locked(&mut st, now, |s| ptrs.contains(&(Arc::as_ptr(s) as usize)));
            }
            pop_over_budget_locked(&mut st, None)
        };
        evict_slots(self.device_key, evicted);
    }
}

#[cfg(test)]
#[path = "lru_tests.rs"]
mod tests;
