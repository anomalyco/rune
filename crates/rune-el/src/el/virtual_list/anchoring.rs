//! Row anchor exclusion (`El::no_scroll_anchor`) and first-visible row queries of a [`VirtualList`].
use super::*;

impl VirtualList {
    #[inline]
    #[doc(hidden)] pub fn is_row_no_anchor(&self, index: usize) -> bool {
        self.row_no_anchor.get(index).copied().unwrap_or(false)
    }

    pub fn set_row_no_anchor(&mut self, index: usize, excluded: bool) {
        if index >= self.keys.len() { return; }
        if excluded {
            if self.row_no_anchor.len() < self.keys.len() {
                self.row_no_anchor.resize(self.keys.len(), false);
            }
            self.row_no_anchor[index] = true;
        } else if let Some(slot) = self.row_no_anchor.get_mut(index) {
            *slot = false;
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    pub fn set_no_anchor(&mut self, key: &str, excluded: bool) {
        if let Some(i) = self.index_of(key) { self.set_row_no_anchor(i, excluded); }
    }

    /// Whether automatic scroll anchoring is active at list-local scroll offset `offset`.
    #[inline]
    #[doc(hidden)] pub fn anchors_at(&self, offset: f64) -> bool {
        !self.no_anchor && (!self.anchor_off_top || offset > 0.5)
    }

    /// Re-picks `anchor` against pre-layout heights if the row chosen by `select`/`hold`
    /// turned out to carry `El::no_scroll_anchor` once built.
    pub fn reanchor_if_excluded(&mut self) {
        let Some((key, _)) = &self.anchor else { return };
        let disabled = self.no_anchor || self.anchor_offset.is_some_and(|o| !self.anchors_at(o));
        let excluded = disabled || self.index_of(key).is_some_and(|i| self.is_row_no_anchor(i));
        if excluded {
            self.anchor = if disabled { None } else { self.anchor_offset.and_then(|o| self.anchor_at(o)) };
        }
    }

    pub fn prefix(&self, end: usize) -> f64 {
        self.extents.offset_of(end)
    }

    /// The end of the first `end` rows (without the gap after row `end - 1`).
    pub fn row_end(&self, end: usize) -> f64 {
        self.extents.row_end(end)
    }

    /// The first anchor-eligible item still visible at `offset`, among those `keep` accepts, and its row start.
    pub fn first_visible(&self, offset: f64, keep: impl Fn(&str) -> bool) -> Option<(RowKey, f64)> {
        if !self.anchors_at(offset) { return None; }
        let pad = self.pad_start_f64();
        let rows = self.row_count();
        let first_row = self.extents.first_ending_after_with_pad(pad, offset);
        for r in first_row..rows {
            if let Some(i) = self.row_item_range(r).find(|&i| !self.is_row_no_anchor(i) && keep(&self.keys[i])) {
                return Some((self.keys[i].clone(), pad + self.prefix(r)));
            }
        }
        None
    }

    /// Like `first_visible`, stopping once rows start at or past `offset + self.viewport`.
    #[doc(hidden)] pub fn first_visible_in_viewport(&self, offset: f64, keep: impl Fn(&str) -> bool) -> Option<(RowKey, f64)> {
        if !self.anchors_at(offset) { return None; }
        let pad = self.pad_start_f64();
        let rows = self.row_count();
        let first_row = self.extents.first_ending_after_with_pad(pad, offset);
        let limit = offset + f64::from(self.viewport);
        for r in first_row..rows {
            let row_start = pad + self.prefix(r);
            if row_start.partial_cmp(&limit) != Some(std::cmp::Ordering::Less) { break; }
            if let Some(i) = self.row_item_range(r).find(|&i| !self.is_row_no_anchor(i) && keep(&self.keys[i])) {
                return Some((self.keys[i].clone(), row_start));
            }
        }
        None
    }

    /// Whether any visible item in the viewport satisfies `keep`, regardless of `no_anchor`.
    #[doc(hidden)] pub fn any_visible_in_viewport(&self, offset: f64, keep: impl Fn(&str) -> bool) -> bool {
        let pad = self.pad_start_f64();
        let rows = self.row_count();
        let first_row = self.extents.first_ending_after_with_pad(pad, offset);
        let limit = offset + f64::from(self.viewport);
        for r in first_row..rows {
            if (pad + self.prefix(r)).partial_cmp(&limit) != Some(std::cmp::Ordering::Less) { break; }
            if self.row_item_range(r).any(|i| keep(&self.keys[i])) {
                return true;
            }
        }
        false
    }
}
