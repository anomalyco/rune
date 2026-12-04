//! Applied-window membership, retaining allocations for rows that stay mounted.
use super::*;

impl VirtualList {
    /// Records the applied window, keeping the keys and table allocation for rows that stay.
    /// Compare by key, not by range: a reorder or replacement can keep the same indices.
    pub(crate) fn commit_mounted(&mut self) {
        let mut shown = std::mem::take(&mut self.shown);
        shown.retain(|key| self.index_of(key).is_some_and(|i| self.is_mounted(i)));
        let capacity = (self.range.len().saturating_add(1).saturating_mul(4)).max(64);
        if shown.capacity() > capacity { shown.shrink_to(capacity); }
        for i in self.mounted_indices() {
            let key = &self.keys[i];
            if !shown.contains(key) { shown.insert(key.clone()); }
        }
        self.shown = shown;
        self.mounted = self.indexed.then(|| Mounted::of(self));
    }
}
