//! 2-segment scan-resistant SLRU eviction (`80%` protected / `20%` probationary) for tab/view
//! cold memo entries (`e.virtual_row == 0`).

use super::super::{ColdEvictItem, Entry, EntryKey, MemoCache, hash_of};
use super::entry_cold_bytes;

pub(super) fn cold_evict_lt(a: &ColdEvictItem, b: &ColdEvictItem) -> bool {
    (a.cold_since, a.pass, a.depth, a.sort_len) < (b.cold_since, b.pass, b.depth, b.sort_len)
}

fn prot_evict_lt(a: &(ColdEvictItem, u64), b: &(ColdEvictItem, u64)) -> bool {
    cold_evict_lt(&a.0, &b.0)
}

impl MemoCache {
    /// True when a surviving enclosing parent or external placeholder still holds `e.built` or
    /// `e.built.children` (`Rc<Shared>` for direct wrappers), so evicting `e` now would subtract
    /// its bytes without releasing its backing memory.
    #[doc(hidden)] pub fn entry_is_pinned(&self, e: &Entry) -> bool {
        if std::rc::Rc::strong_count(&e.built.0) > 1 {
            return true;
        }
        let shared_refs = std::rc::Rc::strong_count(&e.built.children);
        if shared_refs <= 1 {
            return false;
        }
        let mut accounted = 1usize;
        let mut cur = e;
        while accounted < shared_refs {
            let Some(next) = cur.cold.nested.iter().find_map(|nid| {
                self.entry_ref(nid)
                    .filter(|c| std::rc::Rc::ptr_eq(&c.built.children, &e.built.children))
            }) else {
                return true;
            };
            accounted += 1;
            cur = next;
        }
        false
    }

    /// 2-segment scan-resistant SLRU eviction (`80%` protected / `20%` probationary) over tab/view
    /// cold entries (`e.virtual_row == 0`) with parent-first cross-segment pinning and an outer
    /// convergence loop that revisits skipped pinned entries once their owning parents evict.
    #[doc(hidden)] pub fn evict_cold_slru(
        &mut self,
        cold_count: &mut usize,
        cold_bytes: &mut u64,
        max_cold: usize,
        max_cold_bytes: u64,
    ) {
        let mut prot: Vec<(ColdEvictItem, u64)> = Vec::new();
        let mut prob: Vec<ColdEvictItem> = Vec::new();
        let mut prot_bytes = 0u64;
        for e in self
            .entries
            .values()
            .chain(self.digest_entries.values())
            .filter(|e| e.cold.cold_since != 0 && e.virtual_row == 0)
        {
            let item = ColdEvictItem {
                cold_since: e.cold.cold_since,
                pass: e.pass,
                depth: e.depth,
                sort_len: e.id.sort_len(),
                id: e.id.clone(),
            };
            if e.promoted {
                let bytes = entry_cold_bytes(e);
                prot_bytes = prot_bytes.saturating_add(bytes);
                prot.push((item, bytes));
            } else {
                prob.push(item);
            }
        }
        let (prot_max_entries, prot_max_bytes) =
            (max_cold.saturating_mul(4) / 5, max_cold_bytes.saturating_mul(4) / 5);
        let (mut prot_count, mut prot_sorted) = (prot.len(), false);
        if prot_count > prot_max_entries || prot_bytes > prot_max_bytes {
            rune_core::sort::small_sort_unstable_by(&mut prot, prot_evict_lt);
            prot_sorted = true;
            let mut demote = 0usize;
            while demote < prot.len()
                && (prot_count > prot_max_entries || prot_bytes > prot_max_bytes)
            {
                prot_count -= 1;
                prot_bytes = prot_bytes.saturating_sub(prot[demote].1);
                demote += 1;
            }
            for (item, _) in prot.drain(..demote) {
                if let Some(e) = self.entry_mut(&item.id) {
                    e.promoted = false;
                }
                prob.push(item);
            }
        }
        rune_core::sort::small_sort_unstable_by(&mut prob, cold_evict_lt);
        let mut prot_items: Option<Vec<ColdEvictItem>> = None;
        while *cold_count > max_cold || *cold_bytes > max_cold_bytes {
            let mut next_prob = Vec::new();
            let prob_progress = self.evict_slru_cohort(
                prob,
                &mut next_prob,
                cold_count,
                cold_bytes,
                max_cold,
                max_cold_bytes,
                false,
            );
            prob = next_prob;
            if *cold_count <= max_cold && *cold_bytes <= max_cold_bytes {
                break;
            }
            if prob_progress && !prob.is_empty() {
                continue;
            }
            let prot_vec = prot_items.get_or_insert_with(|| {
                if !prot_sorted {
                    rune_core::sort::small_sort_unstable_by(&mut prot, prot_evict_lt);
                }
                prot.drain(..).map(|(item, _)| item).collect()
            });
            let cur_prot = std::mem::take(prot_vec);
            let mut next_prot = Vec::new();
            let prot_progress = self.evict_slru_cohort(
                cur_prot,
                &mut next_prot,
                cold_count,
                cold_bytes,
                max_cold,
                max_cold_bytes,
                !prob.is_empty(),
            );
            *prot_vec = next_prot;
            if !prob_progress && !prot_progress {
                break;
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn evict_slru_cohort(
        &mut self,
        items: Vec<ColdEvictItem>,
        skipped: &mut Vec<ColdEvictItem>,
        cold_count: &mut usize,
        cold_bytes: &mut u64,
        max_cold: usize,
        max_cold_bytes: u64,
        yield_after_one: bool,
    ) -> bool {
        let mut progress = false;
        let mut cascade: Vec<EntryKey> = Vec::new();
        let mut iter = items.into_iter();
        while let Some(item) = iter.next() {
            if *cold_count <= max_cold && *cold_bytes <= max_cold_bytes {
                break;
            }
            let Some(e) = self.entry_ref(&item.id) else {
                continue;
            };
            if self.entry_is_pinned(e) {
                skipped.push(item);
                continue;
            }
            let Some(removed) = self.remove_entry(&item.id) else {
                continue;
            };
            progress = true;
            self.ghost.push(hash_of(&removed.id));
            *cold_count -= 1;
            *cold_bytes = cold_bytes.saturating_sub(entry_cold_bytes(&removed));
            if let Some(c) = removed.cold.get() {
                cascade.extend(c.nested.iter().cloned());
            }
            drop(removed);
            while let Some(nid) = cascade.pop() {
                if *cold_count <= max_cold && *cold_bytes <= max_cold_bytes {
                    cascade.clear();
                    break;
                }
                let unpinned_cold = self.entry_ref(&nid).is_some_and(|e| {
                    e.cold.cold_since != 0 && e.virtual_row == 0 && !self.entry_is_pinned(e)
                });
                if !unpinned_cold {
                    continue;
                }
                if let Some(child) = self.remove_entry(&nid) {
                    self.ghost.push(hash_of(&child.id));
                    *cold_count -= 1;
                    *cold_bytes = cold_bytes.saturating_sub(entry_cold_bytes(&child));
                    if let Some(c) = child.cold.get() {
                        cascade.extend(c.nested.iter().cloned());
                    }
                    drop(child);
                }
            }
            if yield_after_one {
                skipped.extend(iter);
                break;
            }
        }
        progress
    }
}