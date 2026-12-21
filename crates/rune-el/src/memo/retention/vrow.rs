//! Isolated compact cold-memo budget for offscreen `virtual_rows` entries (`e.virtual_row != 0`).
//!
//! Keeps rapid virtual scrolling and dynamic row churn from hoarding megabytes or polluting the
//! tab/view SLRU and `GhostRing` while still caching a small warm buffer of recently scrolled-out
//! rows.

use super::super::{ColdEvictItem, EntryKey, MemoCache};
use super::{COLD_MAX_BYTES, COLD_MAX_ENTRIES, entry_cold_bytes};

/// Maximum number of offscreen `virtual_rows` (`e.virtual_row != 0`) cold memo entries retained
/// outside the tab/view SLRU pool.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub const VIRTUAL_ROW_COLD_MAX_ENTRIES: usize = 256;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[doc(hidden)] pub const VIRTUAL_ROW_COLD_MAX_ENTRIES: usize = 64;

/// Maximum approximate heap bytes retained by offscreen `virtual_rows` (`e.virtual_row != 0`)
/// cold memo entries.
#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[doc(hidden)] pub const VIRTUAL_ROW_COLD_MAX_BYTES: u64 = 512 << 10;
#[cfg(any(target_arch = "wasm32", target_os = "ios", target_os = "android"))]
#[doc(hidden)] pub const VIRTUAL_ROW_COLD_MAX_BYTES: u64 = 256 << 10;

/// Clamps a requested `(max_bytes, max_entries)` cold virtual-row memo budget to the platform's
/// general cold memo ceiling (`0..=COLD_MAX_BYTES`, `0..=COLD_MAX_ENTRIES`).
#[inline]
#[doc(hidden)] pub fn clamp_virtual_row_cold_budget(max_bytes: u64, max_entries: usize) -> (u64, usize) {
    (max_bytes.min(COLD_MAX_BYTES), max_entries.min(COLD_MAX_ENTRIES))
}

/// Per-[`MemoCache`] bounded cap for cold offscreen `virtual_rows` (`e.virtual_row != 0`) entries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct VirtualRowColdBudget {
    pub(super) max_bytes: u64,
    pub(super) max_entries: usize,
}

impl Default for VirtualRowColdBudget {
    #[inline]
    fn default() -> Self {
        Self {
            max_bytes: VIRTUAL_ROW_COLD_MAX_BYTES,
            max_entries: VIRTUAL_ROW_COLD_MAX_ENTRIES,
        }
    }
}

impl VirtualRowColdBudget {
    #[inline]
    fn clamped(max_bytes: u64, max_entries: usize) -> Self {
        let (max_bytes, max_entries) = clamp_virtual_row_cold_budget(max_bytes, max_entries);
        Self { max_bytes, max_entries }
    }
}

/// Cap on queued distinct dropped virtual-row tags per commit before overflowing to
/// [`DroppedVirtualRows::All`], keeping bulk clears O(1) memory without dropping eviction
/// guarantees on raised cold virtual-row budgets.
#[doc(hidden)] pub const MAX_DROPPED_VIRTUAL_TAGS: usize = 1024;

/// Queued dropped `virtual_rows` tags for the active commit.
///
/// Tracks exact distinct tags up to [`MAX_DROPPED_VIRTUAL_TAGS`], an explicit survival set
/// ([`Self::AllExcept`]) when an overflowed flush still fits within the tag cap, or [`Self::All`]
/// so bulk removals still evict every cold (non-live) virtual-row memo in `keep_since` while
/// keeping rows that stayed live (`e.pass >= since`) and tab/view (`e.virtual_row == 0`) memos
/// intact.
#[doc(hidden)] pub enum DroppedVirtualRows {
    Tags(rune_core::HashSet<u64>),
    AllExcept(rune_core::HashSet<u64>),
    All,
}

impl Default for DroppedVirtualRows {
    #[inline]
    fn default() -> Self {
        Self::Tags(rune_core::HashSet::default())
    }
}

impl DroppedVirtualRows {
    #[inline]
    pub(super) fn insert(&mut self, tag: u64) {
        if tag == 0 {
            return;
        }
        match self {
            Self::Tags(tags) => {
                if tags.contains(&tag) {
                    return;
                }
                if tags.len() < MAX_DROPPED_VIRTUAL_TAGS {
                    tags.insert(tag);
                } else {
                    *self = Self::All;
                }
            }
            Self::AllExcept(keep) => {
                keep.remove(&tag);
            }
            Self::All => {}
        }
    }

    #[inline]
    pub(super) fn mark_all_except(&mut self, mut keep: rune_core::HashSet<u64>) {
        match self {
            Self::Tags(tags) => {
                if !tags.is_empty() {
                    keep.retain(|tag| !tags.contains(tag));
                }
                *self = if keep.is_empty() { Self::All } else { Self::AllExcept(keep) };
            }
            Self::AllExcept(existing) => {
                keep.retain(|tag| existing.contains(tag));
                *self = if keep.is_empty() { Self::All } else { Self::AllExcept(keep) };
            }
            Self::All => {}
        }
    }

    #[inline]
    pub(super) fn mark_overflow(&mut self) {
        *self = Self::All;
    }

    #[inline]
    pub(super) fn is_empty(&self) -> bool {
        matches!(self, Self::Tags(tags) if tags.is_empty())
    }

    #[inline]
    pub(super) fn contains(&self, tag: u64) -> bool {
        match self {
            Self::Tags(tags) => !tags.is_empty() && tags.contains(&tag),
            Self::AllExcept(keep) => tag != 0 && !keep.contains(&tag),
            Self::All => true,
        }
    }

    #[inline]
    pub(super) fn clear(&mut self) {
        match self {
            Self::Tags(tags) => tags.clear(),
            Self::AllExcept(_) | Self::All => *self = Self::default(),
        }
    }

    #[inline]
    pub(super) fn clear_and_shrink(&mut self) {
        match self {
            Self::Tags(tags) => {
                tags.clear();
                if tags.capacity() > 64 {
                    tags.shrink_to(64);
                }
            }
            Self::AllExcept(_) | Self::All => *self = Self::default(),
        }
    }

    #[inline]
    pub(super) fn heap_bytes(&self) -> usize {
        match self {
            Self::Tags(tags) | Self::AllExcept(tags) => super::set_cap_bytes(tags),
            Self::All => 0,
        }
    }
}

impl MemoCache {
    /// Returns the active `(max_bytes, max_entries)` cold retention cap for offscreen
    /// `virtual_rows` (`e.virtual_row != 0`) memo entries.
    #[inline]
    #[doc(hidden)] pub const fn virtual_row_cold_budget(&self) -> (u64, usize) {
        (self.virtual_row_cold_budget.max_bytes, self.virtual_row_cold_budget.max_entries)
    }

    /// Updates the `(max_bytes, max_entries)` cold retention cap for offscreen `virtual_rows`
    /// (`e.virtual_row != 0`) memo entries, clamping to `(COLD_MAX_BYTES, COLD_MAX_ENTRIES)`.
    ///
    /// When either limit shrinks below currently retained cold virtual-row entries, immediately
    /// evicts oldest unpinned cold virtual-row entries down to the new cap, resyncs gauges, and
    /// returns `true` so callers can prune matching `MemoReuseCache` spans.
    #[doc(hidden)] pub fn set_virtual_row_cold_budget(
        &mut self,
        max_bytes: u64,
        max_entries: usize,
    ) -> bool {
        let next = VirtualRowColdBudget::clamped(max_bytes, max_entries);
        let prev = self.virtual_row_cold_budget;
        self.virtual_row_cold_budget = next;
        let shrank = next.max_bytes < prev.max_bytes || next.max_entries < prev.max_entries;
        if shrank {
            let had_wheel = self.retention.has_heap();
            self.retention.invalidate();
            if had_wheel {
                self.sync_tables_gauge();
            }
        }
        if !shrank || self.is_empty() {
            return false;
        }
        let mut cold_count = 0usize;
        let mut cold_bytes = 0u64;
        for e in self.entries.values().chain(self.digest_entries.values()) {
            if e.cold.cold_since != 0 && e.virtual_row != 0 {
                cold_count += 1;
                cold_bytes = cold_bytes.saturating_add(entry_cold_bytes(e));
            }
        }
        if cold_count <= next.max_entries && cold_bytes <= next.max_bytes {
            return false;
        }
        let before = cold_count;
        self.evict_cold_virtual_rows(
            &mut cold_count,
            &mut cold_bytes,
            next.max_entries,
            next.max_bytes,
        );
        if cold_count == before {
            return false;
        }
        self.sync_gauges();
        true
    }

    /// Marks `tag` (`virtual_row_tag(list_path, row_key)`) as dropped by its virtual list during
    /// the active commit so cold entries for that row evict immediately in `keep_since` (still
    /// keeping any entry that remained live on `e.pass >= since`).
    #[inline]
    #[doc(hidden)] pub fn note_dropped_virtual_row(&mut self, tag: u64) {
        self.dropped_virtual_rows.insert(tag);
    }

    /// Marks queued dropped virtual-row notifications overflowed for the active commit so the next
    /// `keep_since` evicts every cold (non-live) virtual-row entry while preserving live rows
    /// (`e.pass >= since`) and tab/view (`e.virtual_row == 0`) entries.
    #[inline]
    #[doc(hidden)] pub fn note_dropped_virtual_rows_overflow(&mut self) {
        self.dropped_virtual_rows.mark_overflow();
    }

    /// Marks all cold virtual-row entries dropped for the active commit except those whose
    /// `virtual_row_tag` appears in `keep` (preserving live rows on `e.pass >= since`, tab/view
    /// entries with `e.virtual_row == 0`, and any tags already queued as dropped).
    #[inline]
    #[doc(hidden)] pub fn note_dropped_virtual_rows_except(&mut self, keep: rune_core::HashSet<u64>) {
        self.dropped_virtual_rows.mark_all_except(keep);
    }

    /// Evicts oldest cold `virtual_rows` (`e.virtual_row != 0`) entries down to
    /// `(max_entries, max_bytes)` with parent-first cascade without touching `self.ghost` or
    /// tab/view (`e.virtual_row == 0`) entries.
    #[doc(hidden)] pub fn evict_cold_virtual_rows(
        &mut self,
        cold_count: &mut usize,
        cold_bytes: &mut u64,
        max_entries: usize,
        max_bytes: u64,
    ) {
        let mut items: Vec<ColdEvictItem> = self
            .entries
            .values()
            .chain(self.digest_entries.values())
            .filter(|e| e.cold.cold_since != 0 && e.virtual_row != 0)
            .map(|e| ColdEvictItem {
                cold_since: e.cold.cold_since,
                pass: e.pass,
                depth: e.depth,
                sort_len: e.id.sort_len(),
                id: e.id.clone(),
            })
            .collect();
        rune_core::sort::small_sort_unstable_by(&mut items, super::slru::cold_evict_lt);

        let mut cascade: Vec<EntryKey> = Vec::new();
        while (*cold_count > max_entries || *cold_bytes > max_bytes) && !items.is_empty() {
            let mut progress = false;
            let mut skipped = Vec::new();
            for item in items.drain(..) {
                if *cold_count <= max_entries && *cold_bytes <= max_bytes {
                    break;
                }
                let Some(e) = self.entry_ref(&item.id) else {
                    continue;
                };
                if e.cold.cold_since == 0 || e.virtual_row == 0 {
                    continue;
                }
                if self.entry_is_pinned(e) {
                    skipped.push(item);
                    continue;
                }
                let Some(removed) = self.remove_entry(&item.id) else {
                    continue;
                };
                progress = true;
                *cold_count -= 1;
                *cold_bytes = cold_bytes.saturating_sub(entry_cold_bytes(&removed));
                if let Some(c) = removed.cold.get() {
                    cascade.extend(c.nested.iter().cloned());
                }
                drop(removed);
                while let Some(nid) = cascade.pop() {
                    if *cold_count <= max_entries && *cold_bytes <= max_bytes {
                        cascade.clear();
                        break;
                    }
                    let unpinned_cold_vrow = self.entry_ref(&nid).is_some_and(|c| {
                        c.cold.cold_since != 0 && c.virtual_row != 0 && !self.entry_is_pinned(c)
                    });
                    if !unpinned_cold_vrow {
                        continue;
                    }
                    if let Some(child) = self.remove_entry(&nid) {
                        *cold_count -= 1;
                        *cold_bytes = cold_bytes.saturating_sub(entry_cold_bytes(&child));
                        if let Some(c) = child.cold.get() {
                            cascade.extend(c.nested.iter().cloned());
                        }
                        drop(child);
                    }
                }
            }
            if !progress {
                break;
            }
            items = skipped;
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn cold_virtual_row_len(&self) -> usize {
        self.entries
            .values()
            .chain(self.digest_entries.values())
            .filter(|e| e.cold.cold_since != 0 && e.virtual_row != 0)
            .count()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn cold_virtual_row_bytes(&self) -> u64 {
        self.entries
            .values()
            .chain(self.digest_entries.values())
            .filter(|e| e.cold.cold_since != 0 && e.virtual_row != 0)
            .map(entry_cold_bytes)
            .sum()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn cold_view_len(&self) -> usize {
        self.entries
            .values()
            .chain(self.digest_entries.values())
            .filter(|e| e.cold.cold_since != 0 && e.virtual_row == 0)
            .count()
    }
}

/// Marks `tag` (`virtual_row_tag(list_path, row_key)`) dropped on the live active [`MemoCache`]
/// inside the thread-local memo scope (used during `measure` while `Measurement::memo` holds an
/// empty placeholder), falling back to `fallback` when no memo scope is active.
#[doc(hidden)] pub fn note_dropped_virtual_row_active(fallback: &mut MemoCache, tag: u64) {
    if tag == 0 {
        return;
    }
    let routed = super::super::SCOPES.with_borrow_mut(|scopes| {
        let Some(s) = scopes.last_mut().filter(|s| !s.verifying) else {
            return false;
        };
        s.cache.note_dropped_virtual_row(tag);
        true
    });
    if !routed {
        fallback.note_dropped_virtual_row(tag);
    }
}

/// Marks queued dropped virtual-row notifications overflowed on the live active [`MemoCache`]
/// inside the thread-local memo scope, falling back to `fallback` when no memo scope is active.
#[doc(hidden)] pub fn note_dropped_virtual_rows_overflow_active(fallback: &mut MemoCache) {
    let routed = super::super::SCOPES.with_borrow_mut(|scopes| {
        let Some(s) = scopes.last_mut().filter(|s| !s.verifying) else {
            return false;
        };
        s.cache.note_dropped_virtual_rows_overflow();
        true
    });
    if !routed {
        fallback.note_dropped_virtual_rows_overflow();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set_of(tags: &[u64]) -> rune_core::HashSet<u64> {
        tags.iter().copied().collect()
    }

    #[test]
    fn all_except_keeps_listed_tags_ignores_zero_and_resets_on_clear() {
        let mut cache = MemoCache::default();
        cache.note_dropped_virtual_rows_except(set_of(&[10, 20]));
        assert!(!cache.dropped_virtual_rows.is_empty());
        assert!(!cache.dropped_virtual_rows.contains(0));
        assert!(!cache.dropped_virtual_rows.contains(10));
        assert!(!cache.dropped_virtual_rows.contains(20));
        assert!(cache.dropped_virtual_rows.contains(30));
        assert!(cache.dropped_virtual_rows.heap_bytes() > 0);

        cache.note_dropped_virtual_row(10);
        assert!(cache.dropped_virtual_rows.contains(10));
        assert!(!cache.dropped_virtual_rows.contains(20));

        cache.dropped_virtual_rows.clear();
        assert!(cache.dropped_virtual_rows.is_empty());
        assert_eq!(cache.dropped_virtual_rows.heap_bytes(), 0);

        cache.note_dropped_virtual_rows_except(set_of(&[40]));
        cache.dropped_virtual_rows.clear_and_shrink();
        assert!(cache.dropped_virtual_rows.is_empty());
        assert_eq!(cache.dropped_virtual_rows.heap_bytes(), 0);
    }

    #[test]
    fn all_except_merges_with_prior_drops_and_overflow() {
        let mut from_tags = MemoCache::default();
        from_tags.note_dropped_virtual_row(10);
        from_tags.note_dropped_virtual_rows_except(set_of(&[10, 20]));
        assert!(from_tags.dropped_virtual_rows.contains(10));
        assert!(!from_tags.dropped_virtual_rows.contains(20));
        assert!(from_tags.dropped_virtual_rows.contains(30));

        from_tags.note_dropped_virtual_rows_except(set_of(&[20, 40]));
        assert!(!from_tags.dropped_virtual_rows.contains(20));
        assert!(from_tags.dropped_virtual_rows.contains(40));

        let mut from_all = MemoCache::default();
        from_all.note_dropped_virtual_rows_overflow();
        from_all.note_dropped_virtual_rows_except(set_of(&[10]));
        assert!(matches!(from_all.dropped_virtual_rows, DroppedVirtualRows::All));

        let mut drained = MemoCache::default();
        drained.note_dropped_virtual_row(10);
        drained.note_dropped_virtual_rows_except(set_of(&[10]));
        assert!(matches!(drained.dropped_virtual_rows, DroppedVirtualRows::All));
        assert_eq!(drained.dropped_virtual_rows.heap_bytes(), 0);
    }
}