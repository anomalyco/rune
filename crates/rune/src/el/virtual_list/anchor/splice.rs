//! Incremental key splice and prepend primitives of a [`VirtualList`], exercised by tests.

use std::ops::Range;
use std::rc::Rc;

use super::super::RowKey;
use super::super::places::{Places, assert_row_count_fits_u32};
use super::{OptExtent, ScrollAnchor, VirtualList};
use crate::runtime::HashSet;

/// Releases excessive spare capacity after large deletions with 4×/2× hysteresis.
#[inline]
fn shrink_hysteresis<T>(v: &mut Vec<T>) {
    let len = v.len();
    if v.capacity() > 256 && v.capacity() > len.saturating_mul(4) {
        v.shrink_to(len.saturating_mul(2).max(256));
    }
}

#[inline]
fn remap_boundary(pos: usize, start: usize, end: usize, inserted: usize) -> usize {
    if pos <= start {
        pos
    } else if pos <= end {
        start + inserted
    } else {
        pos - (end - start) + inserted
    }
}

impl VirtualList {
    /// Replaces `range` with `new_keys` (and optional per-row explicit `f64` extents) on a
    /// non-grid list, updating [`super::super::RowExtentIndex`] via B-tree split/join, remapping
    /// `range`, `pinned_header`, and `sticky_headers`, and shrinking sparse vectors on deletion.
    pub(crate) fn splice_keys(
        &mut self,
        range: Range<usize>,
        new_keys: Vec<String>,
        new_extents: Option<&[Option<f64>]>,
        commit: u64,
        offset: Option<f64>,
    ) -> Option<Option<ScrollAnchor>> {
        let prev_len = self.keys.len();
        if self.grid_cols > 0 || range.start > range.end || range.end > prev_len {
            return None;
        }
        if new_extents.is_some_and(|exts| exts.len() != new_keys.len()) {
            return None;
        }
        let added = new_keys.len();
        if added == 1 {
            if self
                .index_of(&new_keys[0])
                .is_some_and(|i| !range.contains(&i))
            {
                return None;
            }
        } else if added > 1 {
            let mut seen = HashSet::with_capacity_and_hasher(added, Default::default());
            for k in &new_keys {
                if !seen.insert(k.as_str()) || self.index_of(k).is_some_and(|i| !range.contains(&i))
                {
                    return None;
                }
            }
        }
        if range.is_empty() && added == 0 {
            return Some(offset.and_then(|o| self.capture_anchor_in_viewport(o, |_| true)));
        }
        self.materialize_pending();
        let survives = |k: &str| self.index_of(k).is_some_and(|i| !range.contains(&i));
        let anchor = if self.no_anchor {
            None
        } else {
            offset.and_then(|o| self.capture_anchor_in_viewport(o, survives))
        };
        let held = match offset {
            Some(o) => anchor.is_some() || self.any_visible_in_viewport(o, survives),
            None => range.len() < prev_len,
        };
        let is_pure_append = range.start == prev_len && range.end == prev_len;
        let shrank = added < range.len();
        if let Some(exts) = new_extents {
            self.extents.splice(range.clone(), exts.iter().copied());
        } else {
            self.extents.splice_default(range.clone(), added);
        }
        self.born
            .splice(range.clone(), std::iter::repeat_n(commit, added));
        self.measured
            .splice(range.clone(), std::iter::repeat_n(OptExtent::NONE, added));
        if !self.known.is_empty() {
            self.known
                .splice(range.clone(), std::iter::repeat_n(OptExtent::NONE, added));
            if !self.known.iter().any(|k| k.is_some()) {
                self.known.clear();
            }
        }
        let has_new_est = new_extents.is_some_and(|exts| exts.iter().any(Option::is_some));
        if !self.estimates.is_empty() || has_new_est {
            if self.estimates.is_empty() {
                self.estimates.resize(prev_len, OptExtent::NONE);
            }
            match new_extents {
                Some(exts) => {
                    self.estimates.splice(
                        range.clone(),
                        exts.iter().map(|o| {
                            OptExtent::from_option(o.map(|v| {
                                if !v.is_finite() || v <= 0.0 {
                                    0.0
                                } else {
                                    v as f32
                                }
                            }))
                        }),
                    );
                }
                None => {
                    self.estimates
                        .splice(range.clone(), std::iter::repeat_n(OptExtent::NONE, added));
                }
            }
            if !self.estimates.iter().any(|e| e.is_some()) {
                self.estimates = Vec::new();
            }
        }
        if !self.row_no_anchor.is_empty() {
            self.row_no_anchor
                .splice(range.clone(), std::iter::repeat_n(false, added));
            if !self.row_no_anchor.iter().any(|&v| v) {
                self.row_no_anchor = Vec::new();
            }
        }
        let new_keys: Vec<RowKey> = new_keys.into_iter().map(RowKey::from).collect();
        if is_pure_append {
            assert_row_count_fits_u32(self.keys.len().saturating_add(added));
            self.places.reserve(added);
            self.keys.reserve(added);
            for key in new_keys {
                let idx = self.keys.len();
                self.places.insert(&self.keys, &key, idx);
                self.keys.push(key);
            }
        } else {
            self.keys.splice(range.clone(), new_keys);
            let mut places = Places::with_capacity(self.keys.len());
            for (idx, key) in self.keys.iter().enumerate() {
                places.insert(&self.keys, key, idx);
            }
            self.places = places;
        }
        if shrank {
            shrink_hysteresis(&mut self.keys);
            shrink_hysteresis(&mut self.born);
            shrink_hysteresis(&mut self.measured);
            shrink_hysteresis(&mut self.known);
            shrink_hysteresis(&mut self.estimates);
            shrink_hysteresis(&mut self.row_no_anchor);
        }
        let new_start = remap_boundary(self.range.start, range.start, range.end, added);
        let new_end = remap_boundary(self.range.end, range.start, range.end, added).max(new_start);
        self.range = new_start.min(self.keys.len())..new_end.min(self.keys.len());
        self.sticky_headers = self.sticky_headers.take().and_then(|hs| {
            let remapped: Vec<usize> = hs
                .iter()
                .copied()
                .filter(|h| !range.contains(h))
                .map(|h| remap_boundary(h, range.start, range.end, added))
                .collect();
            (!remapped.is_empty()).then(|| Rc::from(remapped))
        });
        self.pinned_header = self.pinned_header.and_then(|h| {
            if range.contains(&h) {
                None
            } else {
                Some(remap_boundary(h, range.start, range.end, added))
            }
        });
        self.keys_gen = self.keys_gen.wrapping_add(1);
        self.layout_gen = self.layout_gen.wrapping_add(1);
        self.keys_fresh = true;
        self.held = held;
        self.heights_cache.clear_stamp();
        self.heights_cache.clear_reconcile();
        self.recount_height_layers();
        self.clear_reported_visible();
        self.mounted = None;
        #[cfg(debug_assertions)]
        {
            self.append_only_fast = false;
        }
        Some(anchor)
    }

    /// Prepends `new_keys` (with optional explicit `f64` extents) before row `0`.
    pub(crate) fn prepend_keys(
        &mut self,
        new_keys: Vec<String>,
        new_extents: Option<&[Option<f64>]>,
        commit: u64,
        offset: Option<f64>,
    ) -> Option<Option<ScrollAnchor>> {
        self.splice_keys(0..0, new_keys, new_extents, commit, offset)
    }

    /// Viewport-local start offset of item `index`, subtracting `camera_origin` in `f64` first.
    #[inline]
    pub(crate) fn local_row_offset(&self, index: usize, camera_origin: f64) -> f32 {
        let row = self.row_of_item(index);
        (self.pad_start_f64() + self.prefix(row) - camera_origin) as f32
    }

    /// Viewport-local `(start, end)` bounds of item `index`, subtracting `camera_origin` in `f64`.
    #[inline]
    pub(crate) fn local_row_bounds(&self, index: usize, camera_origin: f64) -> Option<(f32, f32)> {
        if index >= self.keys.len() {
            return None;
        }
        let row = self.row_of_item(index);
        let ext = self.extents.extent_of(row)?;
        let start = self.pad_start_f64() + self.prefix(row);
        Some((
            (start - camera_origin) as f32,
            (start + ext - camera_origin) as f32,
        ))
    }

    /// Read-only access to the underlying [`super::super::RowExtentIndex`].
    #[inline]
    pub(crate) fn extent_index(&self) -> &super::super::RowExtentIndex {
        &self.extents
    }
}
