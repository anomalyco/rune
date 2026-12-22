//! Lock-free on-screen pin counting on [`GpuResidentSlot`] and per-atlas frame pin tracking
//! ([`GpuPinSet`]) for unbudgeted off-UI-thread GPU residency.
//!
//! Each `ImageAtlas` calls [`GpuResidentSlot::pin`] at most once per visible slot and
//! [`GpuResidentSlot::unpin`] at most once when the slot leaves the frame, is cleared, switches
//! GPU devices, or the atlas drops. `ImageUploadWorker` skips pinned slots when enforcing its
//! default resident soft cap so simultaneously visible large images never evict each other, and
//! trims excess unpinned entries immediately when notified of unpins.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use rune_core::{FxHashMap, HashSet};

use super::GpuResidentSlot;

impl GpuResidentSlot {
    /// Increments the active on-screen pin count for this slot, saturating at `u32::MAX`.
    #[doc(hidden)]
    #[inline]
    pub fn pin(&self) {
        let _ = self
            .pin_count
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_add(1));
    }

    /// Decrements the active on-screen pin count for this slot, saturating at `0`.
    #[doc(hidden)]
    #[inline]
    pub fn unpin(&self) {
        let prev = self
            .pin_count
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
        debug_assert!(prev.is_ok(), "GpuResidentSlot::unpin underflow");
    }

    /// Whether at least one live atlas currently pins this slot as visible on screen.
    #[doc(hidden)]
    #[inline]
    pub fn is_pinned(&self) -> bool {
        self.pin_count.load(Ordering::SeqCst) > 0
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn pin_count(&self) -> u32 {
        self.pin_count.load(Ordering::SeqCst)
    }
}

/// Disjoint two-generation set of [`GpuResidentSlot`]s pinned by one [`crate::ImageAtlas`].
///
/// `drawn` holds slots touched during the in-progress frame; `shown` holds slots kept from the
/// last completed frame. Because `pin` moves an already-shown slot from `shown` into `drawn`
/// without incrementing `pin_count` again, steady frames perform zero atomic writes, and
/// `drawn` and `shown` remain strictly disjoint.
#[derive(Default)]
pub(crate) struct GpuPinSet {
    drawn: FxHashMap<usize, Arc<GpuResidentSlot>>,
    shown: FxHashMap<usize, Arc<GpuResidentSlot>>,
}

impl GpuPinSet {
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.drawn.is_empty() && self.shown.is_empty()
    }

    pub(crate) fn pin(&mut self, slot: &Arc<GpuResidentSlot>) {
        let key = Arc::as_ptr(slot) as usize;
        if self.drawn.contains_key(&key) {
            return;
        }
        if let Some(existing) = self.shown.remove(&key) {
            self.drawn.insert(key, existing);
            return;
        }
        slot.pin();
        self.drawn.insert(key, Arc::clone(slot));
    }

    /// Unpins every slot from the previous frame that was not drawn in the current frame, promotes
    /// `drawn` to `shown`, and returns the unpinned slots (without allocating when none left).
    pub(crate) fn finish_frame(&mut self) -> Vec<Arc<GpuResidentSlot>> {
        let mut unpinned = Vec::new();
        if !self.shown.is_empty() {
            unpinned.reserve(self.shown.len());
            for (_, slot) in self.shown.drain() {
                slot.unpin();
                unpinned.push(slot);
            }
        }
        std::mem::swap(&mut self.shown, &mut self.drawn);
        unpinned
    }

    /// Unpins every currently held slot across both generations and returns them.
    pub(crate) fn clear(&mut self) -> Vec<Arc<GpuResidentSlot>> {
        if self.is_empty() {
            return Vec::new();
        }
        let mut unpinned = Vec::with_capacity(self.drawn.len().saturating_add(self.shown.len()));
        for (_, slot) in self.drawn.drain().chain(self.shown.drain()) {
            slot.unpin();
            unpinned.push(slot);
        }
        unpinned
    }

    /// Unpins any previously shown slot whose pointer is no longer in `active` (called when idle
    /// `rest()` drops standalone/block pages whose owners were dropped or evicted off-screen).
    pub(crate) fn retain_active(&mut self, active: &HashSet<usize>) -> Vec<Arc<GpuResidentSlot>> {
        let mut unpinned = Vec::new();
        self.shown.retain(|key, slot| {
            if active.contains(key) {
                true
            } else {
                slot.unpin();
                unpinned.push(Arc::clone(slot));
                false
            }
        });
        self.drawn.retain(|key, slot| {
            if active.contains(key) {
                true
            } else {
                slot.unpin();
                unpinned.push(Arc::clone(slot));
                false
            }
        });
        unpinned
    }
}

impl Drop for GpuPinSet {
    fn drop(&mut self) {
        for (_, slot) in self.drawn.drain().chain(self.shown.drain()) {
            slot.unpin();
        }
    }
}
