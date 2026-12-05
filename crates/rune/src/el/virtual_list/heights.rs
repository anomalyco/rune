//! Known per-row main-axis extents ([`crate::El::virtual_row_heights`]) for [`VirtualList`].

use super::VirtualList;

#[inline]
fn normalize_known_height(h: Option<f32>, whole_rows: bool) -> Option<f32> {
    let h = h.filter(|v| v.is_finite())?.max(0.0);
    Some(if whole_rows { (h + 0.5).floor() } else { h })
}

impl VirtualList {
    #[inline]
    pub(crate) fn known_height(&self, row: usize) -> Option<f32> {
        self.known.get(row).copied().flatten()
    }

    /// Whether at least one row currently has an app-supplied known height
    /// (`El::virtual_row_heights`).
    #[inline]
    pub(crate) fn has_known_heights(&self) -> bool {
        !self.known.is_empty()
    }

    /// Applies known per-item heights from `height_at` (`0..self.keys.len()`).
    ///
    /// - A row whose known height did not change keeps any measured layout height.
    /// - A row whose known height changed invalidates its stale measurement so both mounted and
    ///   offscreen rows update immediately (for example after a zoom change).
    /// - A row returning `None` (or non-finite) falls back to `self.estimate` when unmeasured.
    /// - For a wrapped grid (`self.grid_cols > 0`), each grid row takes the maximum known height
    ///   among its items.
    pub(crate) fn set_known_heights(
        &mut self,
        whole_rows: bool,
        mut height_at: impl FnMut(usize) -> Option<f32>,
    ) -> bool {
        let rows = self.row_count();
        if rows == 0 {
            let changed = !self.known.is_empty();
            self.known.clear();
            return changed;
        }
        let cols = self.grid_cols;
        let len = self.keys.len();
        let mut changed = false;
        let mut any_known = false;
        if !self.known.is_empty() && self.known.len() != rows {
            self.known.resize(rows, None);
        }
        for r in 0..rows {
            let new_h = if cols > 0 {
                let lo = r * cols;
                let hi = (lo + cols).min(len);
                let mut max_h: Option<f32> = None;
                for i in lo..hi {
                    if let Some(h) = normalize_known_height(height_at(i), whole_rows) {
                        max_h = Some(max_h.map_or(h, |acc| acc.max(h)));
                    }
                }
                max_h
            } else {
                normalize_known_height(height_at(r), whole_rows)
            };
            if new_h.is_some() {
                any_known = true;
            }
            let old_h = self.known_height(r);
            if new_h == old_h {
                continue;
            }
            changed = true;
            if self.known.is_empty() && new_h.is_some() {
                self.known.resize(rows, None);
            }
            if !self.known.is_empty() {
                self.known[r] = new_h;
            }
            match new_h {
                Some(h) => {
                    self.measured[r] = None;
                    if self.row_heights[r] != h {
                        self.row_heights[r] = h;
                        self.sums_stale.set(true);
                    }
                }
                None => {
                    if self.measured[r].is_none() && self.row_heights[r] != self.estimate {
                        self.row_heights[r] = self.estimate;
                        self.sums_stale.set(true);
                    }
                }
            }
        }
        if !any_known {
            self.known.clear();
        }
        changed
    }

    /// Drops any previously supplied known heights, reverting unmeasured rows to `self.estimate`
    /// while preserving measured layout heights.
    pub(crate) fn clear_known_heights(&mut self) -> bool {
        if self.known.is_empty() {
            return false;
        }
        let mut changed = false;
        for (r, old) in self.known.drain(..).enumerate() {
            if old.is_some() {
                changed = true;
                if self.measured.get(r).copied().flatten().is_none()
                    && let Some(h) = self.row_heights.get_mut(r)
                    && *h != self.estimate
                {
                    *h = self.estimate;
                    self.sums_stale.set(true);
                }
            }
        }
        changed
    }

    pub(crate) fn sync_known_heights(
        &mut self,
        heights: Option<&crate::el::virtual_rows::RowHeights>,
        state: crate::states::StatesRef<'_>,
        whole_rows: bool,
    ) -> bool {
        match heights {
            Some(heights) => self.set_known_heights(whole_rows, |i| heights.get(state, i)),
            None => self.clear_known_heights(),
        }
    }
}