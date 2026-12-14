//! O(1) dirty-page tracking, freelist page reuse, O(visible) touched/shown sets, and disjoint
//! budgeted vs. unmanaged slot/page indices for [`ImageAtlas`].

use super::ImageAtlas;
use crate::slots::{Slot, SlotKey};

impl ImageAtlas {
    /// Queues `index` in `self.dirty_pages` (deduplicated) and advances `dirty_epoch`.
    #[inline]
    pub(super) fn mark_page_dirty(&mut self, index: usize) {
        if let Some(page) = self.pages.get_mut(index) {
            if !page.dirty_queued {
                page.dirty_queued = true;
                self.dirty_pages.push(index);
            }
            self.dirty_epoch = self.dirty_epoch.wrapping_add(1).max(1);
        }
    }

    /// Monotonic epoch advanced whenever any page's content, binding, or active state changes.
    #[doc(hidden)]
    #[inline]
    pub fn dirty_epoch(&self) -> u64 {
        self.dirty_epoch
    }

    /// Monotonic epoch advanced on `invalidate()`, `clear()`, or full-atlas resyncs.
    #[doc(hidden)]
    #[inline]
    pub fn full_sync_epoch(&self) -> u64 {
        self.full_sync_epoch
    }

    /// Drains the page indices changed since the last GPU upload into `out` in O(dirty) time.
    #[doc(hidden)]
    pub fn take_dirty_pages(&mut self, out: &mut Vec<usize>) {
        out.clear();
        self.dirty_whole = false;
        for index in self.dirty_pages.drain(..) {
            if let Some(page) = self.pages.get_mut(index) {
                page.dirty_queued = false;
                page.pending_adopt = false;
                out.push(index);
            }
        }
    }

    /// Total slot-table scan visits performed on this atlas (test hook for O(visible) assertions).
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn slot_visits(&self) -> usize {
        self.slots.visits()
    }

    #[inline]
    pub(super) fn touch_page(&mut self, page_idx: usize) {
        if let Some(page) = self.pages.get_mut(page_idx)
            && !page.touched
        {
            page.touched = true;
            self.touched_pages.push(page_idx);
        }
    }

    #[inline]
    pub(super) fn touch_slot_key(&mut self, key: SlotKey) -> Option<usize> {
        let frame = self.frame;
        let (was_touched, page_idx) = {
            let slot = self.slots.get_mut(&key)?;
            let was = slot.touched;
            slot.touched = true;
            slot.last_frame = frame;
            (was, slot.page)
        };
        if !was_touched {
            self.touched_slots.push(key);
        }
        self.touch_page(page_idx);
        Some(page_idx)
    }

    fn index_slot_kind(&mut self, key: SlotKey, page_idx: usize) {
        let Some(page) = self.pages.get(page_idx) else { return };
        if page.is_standalone_image() {
            let list = self.head_slots_by_source.entry(key.0).or_default();
            if !list.contains(&key.1) {
                list.push(key.1);
            }
        } else if page.is_tail_page() {
            let list = self.tail_slots_by_source.entry(key.0).or_default();
            if !list.contains(&key.1) {
                list.push(key.1);
            }
        } else {
            self.unmanaged_slots.insert(key);
            self.unmanaged_pages.insert(page_idx);
            self.budget_pages_dirty = true;
        }
    }

    pub(super) fn unindex_slot_kind(&mut self, key: SlotKey, page_idx: usize) {
        let Some(page) = self.pages.get(page_idx) else { return };
        if page.is_standalone_image() {
            if let Some(list) = self.head_slots_by_source.get_mut(&key.0) {
                list.retain(|&lv| lv != key.1);
                if list.is_empty() {
                    self.head_slots_by_source.remove(&key.0);
                }
            }
        } else if page.is_tail_page() {
            if let Some(list) = self.tail_slots_by_source.get_mut(&key.0) {
                list.retain(|&lv| lv != key.1);
                if list.is_empty() {
                    self.tail_slots_by_source.remove(&key.0);
                }
            }
        } else {
            self.unmanaged_slots.remove(&key);
            self.budget_pages_dirty = true;
        }
    }

    pub(super) fn insert_indexed_slot(&mut self, key: SlotKey, slot: Slot) {
        let new_page = slot.page;
        let touched = slot.touched;
        if let Some(old) = self.slots.remove(&mut self.pages, &key) {
            self.unindex_slot_kind(key, old.page);
        }
        self.slots.insert(&mut self.pages, key, slot);
        self.index_slot_kind(key, new_page);
        if touched {
            self.touched_slots.push(key);
            self.touch_page(new_page);
        }
    }

    pub(super) fn remove_indexed_slot(&mut self, key: &SlotKey) -> Option<Slot> {
        let old = self.slots.remove(&mut self.pages, key)?;
        self.unindex_slot_kind(*key, old.page);
        Some(old)
    }

    pub(super) fn pop_free_page(&mut self) -> Option<usize> {
        while let Some(idx) = self.free_pages.pop() {
            if idx < self.pages.len()
                && !self.pages[idx].is_active()
                && !self.is_budget_page_deferred(idx)
            {
                return Some(idx);
            }
        }
        None
    }

    pub(super) fn empty_page_at(&mut self, index: usize) {
        let Some(page) = self.pages.get(index) else { return };
        if !page.is_active() {
            return;
        }
        if let Some(shared) = page.shared_tail_ref() {
            let key = (shared.device_key, shared.tail_page_id);
            if self.shared_tail_pages.get(&key).copied() == Some(index) {
                self.shared_tail_pages.remove(&key);
            }
        } else if page.is_tail_page() || !page.is_standalone_image() {
            self.budget_pages_dirty = true;
        }
        self.unmanaged_pages.remove(&index);
        self.pages[index].empty();
        self.free_pages.push(index);
        // `empty_page_at` only runs once `live_slots == 0`, so no current-frame `Kind::Image`
        // quad can sample `index` and any unmounted previous-frame quad is already diffed by
        // `Damage::plan`. Still mark `index` dirty so `upload_images` releases its GPU texture.
        self.mark_page_dirty(index);
    }

    /// Rebuilds only page-level O(1) indices (`free_pages`, `shown_pages`, `touched_pages`,
    /// `shared_tail_pages`, `unmanaged_pages`, `has_cpu_page_data`) without scanning `self.slots`.
    pub(super) fn rebuild_page_indices(&mut self) {
        self.shared_tail_pages.clear();
        self.free_pages.clear();
        self.shown_pages.clear();
        self.touched_pages.clear();
        self.unmanaged_pages.clear();
        self.has_cpu_page_data = false;
        for (idx, page) in self.pages.iter().enumerate() {
            if !page.is_active() {
                self.free_pages.push(idx);
                continue;
            }
            if !page.data().is_empty() || !page.deferred_gpu_only_releases.is_empty() {
                self.has_cpu_page_data = true;
            }
            if let Some(shared) = page.shared_tail_ref() {
                self.shared_tail_pages
                    .insert((shared.device_key, shared.tail_page_id), idx);
            } else if !page.is_standalone_image() && !page.is_tail_page() {
                self.unmanaged_pages.insert(idx);
            }
            if page.shown {
                self.shown_pages.push(idx);
            }
            if page.touched {
                self.touched_pages.push(idx);
            }
        }
        self.budget_pages_dirty = true;
    }

    /// Rebuilds the O(1) source/free/shown/unmanaged indices after a full-retain maintenance pass
    /// (`rest`, `trim_unused`, non-budgeted `end_frame`, or event-ring overflow resync).
    pub(super) fn rebuild_budget_indices(&mut self) {
        self.head_slots_by_source.clear();
        self.tail_slots_by_source.clear();
        self.shared_tail_pages.clear();
        self.free_pages.clear();
        self.shown_slots.clear();
        self.touched_slots.clear();
        self.shown_pages.clear();
        self.touched_pages.clear();
        self.unmanaged_slots.clear();
        self.unmanaged_pages.clear();
        self.has_cpu_page_data = false;
        for (idx, page) in self.pages.iter().enumerate() {
            if !page.is_active() {
                self.free_pages.push(idx);
                continue;
            }
            if !page.data().is_empty() || !page.deferred_gpu_only_releases.is_empty() {
                self.has_cpu_page_data = true;
            }
            if let Some(shared) = page.shared_tail_ref() {
                self.shared_tail_pages
                    .insert((shared.device_key, shared.tail_page_id), idx);
            } else if !page.is_standalone_image() && !page.is_tail_page() {
                self.unmanaged_pages.insert(idx);
            }
            if page.shown {
                self.shown_pages.push(idx);
            }
            if page.touched {
                self.touched_pages.push(idx);
            }
        }
        for (&key, slot) in self.slots.iter() {
            let page = &self.pages[slot.page];
            if page.is_standalone_image() {
                let list = self.head_slots_by_source.entry(key.0).or_default();
                if !list.contains(&key.1) {
                    list.push(key.1);
                }
            } else if page.is_tail_page() {
                let list = self.tail_slots_by_source.entry(key.0).or_default();
                if !list.contains(&key.1) {
                    list.push(key.1);
                }
            } else {
                self.unmanaged_slots.insert(key);
                self.unmanaged_pages.insert(slot.page);
            }
            if slot.shown {
                self.shown_slots.push(key);
            }
            if slot.touched {
                self.touched_slots.push(key);
            }
        }
        self.budget_pages_dirty = true;
    }
}