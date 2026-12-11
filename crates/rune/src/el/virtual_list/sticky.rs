//! Sticky section headers (`El::virtual_sticky_headers`) of a [`VirtualList`].

use std::rc::Rc;

use super::VirtualList;

impl VirtualList {
    pub(crate) fn set_sticky_headers(&mut self, headers: Option<Rc<[usize]>>) -> bool {
        let changed = self.sticky_headers != headers;
        self.sticky_headers = headers;
        if changed { self.layout_gen = self.layout_gen.wrapping_add(1); }
        changed
    }

    #[inline]
    pub(crate) fn is_sticky_header(&self, index: usize) -> bool {
        self.sticky_headers.as_deref().is_some_and(|hs| hs.binary_search(&index).is_ok())
    }

    /// Logical bottom (in list content coordinates, without `pad_top`) of the section started by
    /// sticky header `header_index`: the bottom of the last row before the next section header
    /// (whether sticky or a non-sticky full-width row), or the bottom of the entire list for the
    /// final section. `None` when `header_index` is not a registered sticky header.
    pub(crate) fn section_end(&self, header_index: usize) -> Option<f64> {
        let hs = self.sticky_headers.as_deref()?;
        if header_index >= self.keys.len() {
            return None;
        }
        let pos = hs.binary_search(&header_index).ok()?;
        let next_sticky = hs.get(pos + 1).copied().filter(|&nh| nh < self.keys.len());
        let next_full = self.grid_row_map.next_full_row_after(header_index);
        let end_item = match (next_sticky, next_full) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => self.keys.len(),
        };
        let header_row = self.row_of_item(header_index);
        let end_row = if end_item >= self.keys.len() {
            self.row_count()
        } else {
            self.row_of_item(end_item).max(header_row + 1)
        };
        Some(self.row_end(end_row))
    }

    /// The single sticky section header strictly above `self.range.start` that must stay mounted
    /// out of flow so the active section header remains visible and pinned at the top of the
    /// viewport (or ready to slide back in on upward scroll). `None` when `range.start` itself
    /// begins a section, precedes the first header, or falls inside a subsequent non-sticky
    /// section.
    pub(crate) fn compute_pinned_header(&self) -> Option<usize> {
        let hs = self.sticky_headers.as_deref()?;
        if hs.is_empty() || self.range.is_empty() {
            return None;
        }
        let idx = hs.partition_point(|&h| h < self.range.start);
        if idx == 0 {
            return None;
        }
        let h = hs[idx - 1];
        if h >= self.keys.len() || hs.get(idx) == Some(&self.range.start) {
            return None;
        }
        if self.grid_row_map.next_full_row_after(h).is_some_and(|next| next <= self.range.start) {
            return None;
        }
        Some(h)
    }
}
