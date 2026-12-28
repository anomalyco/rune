//! Per-device on-screen pin counting on [`GpuResidentSlot`] and per-atlas frame pin tracking
//! ([`GpuPinSet`]) for unbudgeted off-UI-thread GPU residency.
//!
//! Pin counts live inside [`GpuResidentSlot`]'s own mutex (separate from published head entries)
//! so pinning + residency inspection and [`GpuResidentSlot::evict_device_if_unpinned`] serialize
//! atomically without ever nesting the worker and slot mutexes. A `has_pins` atomic mirror keeps
//! the unpinned fast path lock-free.
//!
//! Each `ImageAtlas` pins a visible slot at most once per `device_key` and unpins it at most once
//! when it leaves the frame, is cleared, switches GPU devices, or the atlas drops.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use rune_core::{FxHashMap, FxHashSet, HashSet};

use super::GpuResidentSlot;

impl GpuResidentSlot {
    fn inc_pin_locked(inner: &mut super::GpuResidentInner, device_key: u64) {
        if let Some((_, count)) = inner.pins.iter_mut().find(|(k, _)| *k == device_key) {
            *count = count.saturating_add(1);
        } else {
            inner.pins.push((device_key, 1));
        }
    }

    /// Increments the active on-screen pin count for `device_key`, saturating at `u32::MAX`.
    #[doc(hidden)]
    pub fn pin_for_device(&self, device_key: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        Self::inc_pin_locked(&mut inner, device_key);
        self.has_pins.store(true, Ordering::Release);
    }

    /// Atomically increments the pin count for `device_key` and reports whether a live head handle
    /// for `(device_key, generation)` is currently resident, linearizing with
    /// [`Self::evict_device_if_unpinned`] under the slot mutex.
    pub(crate) fn pin_for_device_and_check_resident(
        &self,
        device_key: u64,
        generation: u64,
        check_resident: bool,
    ) -> bool {
        let (resident, dead) = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            Self::inc_pin_locked(&mut inner, device_key);
            self.has_pins.store(true, Ordering::Release);
            if check_resident && self.has_resident.load(Ordering::Acquire) {
                let dead = Self::prune_dead(&mut inner, &self.has_resident);
                let found = inner
                    .entries
                    .iter()
                    .any(|e| e.device_key == device_key && e.generation == generation);
                (found, dead)
            } else {
                (false, Vec::new())
            }
        };
        drop(dead);
        resident
    }

    /// Decrements the active on-screen pin count for `device_key`, removing the entry at `0`.
    #[doc(hidden)]
    pub fn unpin_for_device(&self, device_key: u64) {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = inner.pins.iter().position(|&(k, _)| k == device_key) {
            if inner.pins[pos].1 > 1 {
                inner.pins[pos].1 -= 1;
            } else {
                inner.pins.swap_remove(pos);
            }
        } else {
            debug_assert!(false, "GpuResidentSlot::unpin_for_device underflow");
        }
        self.has_pins.store(!inner.pins.is_empty(), Ordering::Release);
    }

    /// Lock-free hint indicating whether any device currently holds a pin on this slot.
    #[doc(hidden)]
    #[inline]
    pub fn has_any_pin(&self) -> bool {
        self.has_pins.load(Ordering::Acquire)
    }

    /// Whether at least one live atlas currently pins this slot on `device_key`.
    #[doc(hidden)]
    pub fn is_pinned_for_device(&self, device_key: u64) -> bool {
        if !self.has_pins.load(Ordering::Acquire) {
            return false;
        }
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.pins.iter().any(|&(k, n)| k == device_key && n > 0)
    }

    /// Evicts any published GPU head handle for `device_key` only when `device_key` has `0` active
    /// pins, dropping evicted handles strictly outside the slot mutex.
    ///
    /// Returns `true` when `device_key` was unpinned (eviction proceeded, or no handle was
    /// present) and `false` when a pin on `device_key` prevented eviction.
    #[doc(hidden)]
    pub fn evict_device_if_unpinned(&self, device_key: u64) -> bool {
        let mut dropped = Vec::new();
        let mut dead_tails = Vec::new();
        let evicted = {
            let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.pins.iter().any(|&(k, n)| k == device_key && n > 0) {
                false
            } else {
                inner.in_flight.retain(|&(k, _)| k != device_key);
                let mut i = 0;
                while i < inner.entries.len() {
                    if inner.entries[i].device_key == device_key || !inner.entries[i].is_live() {
                        dropped.push(inner.entries.swap_remove(i).handle);
                    } else {
                        i += 1;
                    }
                }
                self.has_resident
                    .store(!inner.entries.is_empty(), Ordering::Release);
                dead_tails.extend(Self::prune_dead_tails(&mut inner, &self.has_tail));
                true
            }
        };
        drop(dropped);
        drop(dead_tails);
        evicted
    }

    /// Whether `(device_key, generation)` was the most recently published live head on this slot
    /// (retained across eviction so a returning hidden view can re-upload without a blank frame).
    pub(crate) fn was_published_on(&self, device_key: u64, generation: u64) -> bool {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.last_published == Some((device_key, generation))
    }

    #[cfg(test)]
    pub(crate) fn pin_count_for_device(&self, device_key: u64) -> u32 {
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner
            .pins
            .iter()
            .find_map(|&(k, n)| (k == device_key).then_some(n))
            .unwrap_or(0)
    }
}

struct PinnedSlot {
    slot: Arc<GpuResidentSlot>,
    /// True while the slot is waiting on a deferred off-thread upload/reload with no allocated
    /// atlas page yet, so idle `rest()` reconciliation does not drop its pin prematurely.
    deferred: bool,
}

/// Disjoint two-generation set of [`GpuResidentSlot`]s pinned by one [`crate::ImageAtlas`] on its
/// current `device_key`, plus the set of `source_id`s whose retained standalone sibling awaits
/// adoption of a replacement off-thread upload.
#[derive(Default)]
pub(crate) struct GpuPinSet {
    device_key: Option<u64>,
    drawn: FxHashMap<usize, PinnedSlot>,
    shown: FxHashMap<usize, PinnedSlot>,
    awaiting_replacement: FxHashSet<u64>,
    sync_reupload_bytes: usize,
}

impl GpuPinSet {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.drawn.is_empty() && self.shown.is_empty()
    }

    #[inline]
    pub(crate) fn has_drawn(&self) -> bool {
        !self.drawn.is_empty()
    }

    /// Whether any currently tracked pin is waiting on a deferred upload/reload without an
    /// allocated atlas page.
    #[inline]
    pub(crate) fn has_deferred(&self) -> bool {
        !self.is_empty()
            && self
                .drawn
                .values()
                .chain(self.shown.values())
                .any(|entry| entry.deferred)
    }

    #[inline]
    pub(crate) fn set_empty_device(&mut self, device_key: Option<u64>) {
        debug_assert!(self.is_empty());
        self.device_key = device_key;
    }

    /// Associates this pin set with `device_key`, pinning any unbound frame-0 slots accumulated
    /// before the atlas learned its GPU device. Callers must `clear()` first when switching away
    /// from a prior `Some(old_key)`.
    pub(crate) fn bind_device(&mut self, device_key: Option<u64>) {
        debug_assert!(self.device_key.is_none() || self.is_empty());
        self.device_key = device_key;
        if let Some(dk) = device_key {
            for entry in self.drawn.values().chain(self.shown.values()) {
                entry.slot.pin_for_device(dk);
            }
        }
    }

    /// Pins `slot` for the current frame and clears `deferred` (callers mark it deferred if the
    /// upload is queued without allocating a page). When `check_resident` is `true` and the atlas
    /// is bound to a device, returns whether `(device_key, generation)` is currently resident,
    /// atomically linearized with [`GpuResidentSlot::evict_device_if_unpinned`] on first pin.
    pub(crate) fn pin_and_check(
        &mut self,
        slot: &Arc<GpuResidentSlot>,
        generation: u64,
        check_resident: bool,
    ) -> bool {
        let key = Arc::as_ptr(slot) as usize;
        if let Some(entry) = self.drawn.get_mut(&key) {
            entry.deferred = false;
            return check_resident
                && self
                    .device_key
                    .is_some_and(|dk| slot.get_handle(dk, generation).is_some());
        }
        if let Some(mut existing) = self.shown.remove(&key) {
            existing.deferred = false;
            self.drawn.insert(key, existing);
            return check_resident
                && self
                    .device_key
                    .is_some_and(|dk| slot.get_handle(dk, generation).is_some());
        }
        let resident = if let Some(dk) = self.device_key {
            slot.pin_for_device_and_check_resident(dk, generation, check_resident)
        } else {
            false
        };
        self.drawn.insert(
            key,
            PinnedSlot { slot: Arc::clone(slot), deferred: false },
        );
        resident
    }

    /// Marks `slot` (already pinned in the current frame) as waiting on a deferred upload/reload
    /// without an allocated atlas page.
    pub(crate) fn mark_deferred(&mut self, slot: &Arc<GpuResidentSlot>) {
        let key = Arc::as_ptr(slot) as usize;
        if let Some(entry) = self.drawn.get_mut(&key) {
            entry.deferred = true;
        }
    }

    /// Unpins every slot from the previous frame that was not drawn in the current frame, promotes
    /// `drawn` to `shown`, and returns the unpinned slots (without allocating when none left).
    pub(crate) fn finish_frame(&mut self) -> Vec<Arc<GpuResidentSlot>> {
        self.sync_reupload_bytes = 0;
        let dk = self.device_key;
        let mut unpinned = Vec::new();
        if !self.shown.is_empty() {
            unpinned.reserve(self.shown.len());
            for (_, entry) in self.shown.drain() {
                if let Some(dk) = dk {
                    entry.slot.unpin_for_device(dk);
                }
                unpinned.push(entry.slot);
            }
        }
        std::mem::swap(&mut self.shown, &mut self.drawn);
        unpinned
    }

    /// Promotes `drawn` into `shown` without unpinning entries already in `shown`.
    pub(crate) fn merge_drawn_into_shown(&mut self) {
        self.sync_reupload_bytes = 0;
        if self.drawn.is_empty() {
            return;
        }
        if self.shown.is_empty() {
            std::mem::swap(&mut self.shown, &mut self.drawn);
            return;
        }
        self.shown.reserve(self.drawn.len());
        for (key, entry) in self.drawn.drain() {
            debug_assert!(!self.shown.contains_key(&key), "GpuPinSet::drawn and shown must stay disjoint");
            self.shown.insert(key, entry);
        }
    }

    /// Unpins every currently held slot across both generations and clears pending replacement
    /// adoption flags, keeping `self.device_key` intact.
    pub(crate) fn clear(&mut self) -> Vec<Arc<GpuResidentSlot>> {
        self.awaiting_replacement.clear();
        self.sync_reupload_bytes = 0;
        if self.is_empty() {
            return Vec::new();
        }
        let dk = self.device_key;
        let mut unpinned = Vec::with_capacity(self.drawn.len().saturating_add(self.shown.len()));
        for (_, entry) in self.drawn.drain().chain(self.shown.drain()) {
            if let Some(dk) = dk {
                entry.slot.unpin_for_device(dk);
            }
            unpinned.push(entry.slot);
        }
        unpinned
    }

    /// Unpins any pinned slot whose pointer is no longer in `active` (called when idle `rest()`
    /// drops standalone/block pages), while preserving live deferred uploads that do not yet have
    /// an allocated atlas page.
    pub(crate) fn retain_active(&mut self, active: &HashSet<usize>) -> Vec<Arc<GpuResidentSlot>> {
        let dk = self.device_key;
        let mut unpinned = Vec::new();
        let mut retain_map = |map: &mut FxHashMap<usize, PinnedSlot>| {
            map.retain(|key, entry| {
                let keep = (entry.deferred && Arc::strong_count(&entry.slot) > 1)
                    || active.contains(key);
                if !keep {
                    if let Some(dk) = dk {
                        entry.slot.unpin_for_device(dk);
                    }
                    unpinned.push(Arc::clone(&entry.slot));
                }
                keep
            });
        };
        retain_map(&mut self.shown);
        retain_map(&mut self.drawn);
        unpinned
    }

    #[inline]
    pub(crate) fn mark_awaiting_replacement(&mut self, source_id: u64) {
        self.awaiting_replacement.insert(source_id);
    }

    #[inline]
    pub(crate) fn has_awaiting_replacement(&self, source_id: u64) -> bool {
        !self.awaiting_replacement.is_empty() && self.awaiting_replacement.contains(&source_id)
    }

    #[inline]
    pub(crate) fn clear_awaiting_replacement(&mut self, source_id: u64) {
        if !self.awaiting_replacement.is_empty() {
            self.awaiting_replacement.remove(&source_id);
        }
    }

    #[inline]
    pub(crate) fn clear_all_awaiting_replacements(&mut self) {
        self.awaiting_replacement.clear();
    }

    #[inline]
    pub(crate) fn retain_awaiting_replacements(&mut self, mut keep: impl FnMut(u64) -> bool) {
        if !self.awaiting_replacement.is_empty() {
            self.awaiting_replacement.retain(|&id| keep(id));
        }
    }

    #[inline]
    pub(crate) fn reset_sync_reupload(&mut self) {
        self.sync_reupload_bytes = 0;
    }

    /// Reserves `bytes` from the current frame's synchronous standalone re-upload cap.
    #[inline]
    pub(crate) fn try_reserve_sync_reupload(&mut self, bytes: usize, cap: usize) -> bool {
        let Some(next) = self.sync_reupload_bytes.checked_add(bytes) else {
            return false;
        };
        if next > cap {
            return false;
        }
        self.sync_reupload_bytes = next;
        true
    }
}

impl Drop for GpuPinSet {
    fn drop(&mut self) {
        let Some(dk) = self.device_key else {
            return;
        };
        for (_, entry) in self.drawn.drain().chain(self.shown.drain()) {
            entry.slot.unpin_for_device(dk);
        }
    }
}
