//! Isolated compact cold-memo budget for offscreen `virtual_rows` entries (`e.virtual_row != 0`).
//!
//! Keeps rapid virtual scrolling and dynamic row churn from hoarding megabytes or polluting the
//! tab/view SLRU and `GhostRing` while still caching a small warm buffer of recently scrolled-out
//! rows.

use super::super::{ColdEvictItem, EntryKey, MemoCache};
use super::entry_cold_bytes;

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

/// Cap on queued dropped virtual-row tags per commit so bulk clears stay O(1) memory while
/// letting the compact virtual-row cold cap evict any remaining entries.
const MAX_DROPPED_VIRTUAL_TAGS: usize = 1024;

impl MemoCache {
    /// Marks `tag` (`virtual_row_tag(list_path, row_key)`) as dropped by its virtual list during
    /// the active commit so cold entries for that row evict immediately in `keep_since` (still
    /// keeping any entry that remained live on `e.pass >= since`).
    #[inline]
    #[doc(hidden)] pub fn note_dropped_virtual_row(&mut self, tag: u64) {
        if tag != 0 && self.dropped_virtual_rows.len() < MAX_DROPPED_VIRTUAL_TAGS {
            self.dropped_virtual_rows.insert(tag);
        }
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