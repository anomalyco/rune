//! Stable reader scroll anchor (`ScrollAnchor`) and incremental mid-list / prepend splice
//! operations for [`VirtualList`].

use std::ops::Range;

use super::{RowExtentIndex, VIRTUAL_REBASE_THRESHOLD, VirtualList, places::Places};
use crate::runtime::HashSet;

/// Stable reader position inside a virtual list: the anchored row's key plus the wide `f64`
/// offset of the viewport's leading edge within that row (`camera_origin - row_start`).
///
/// Storing the displacement relative to `row_start` in `f64` preserves sub-point reading position
/// across prepends, mid-list splices, late height growth above the anchor, and wide scroll
/// origins past `2^24` pt:
/// - `0.0`: the row's start edge aligns flush with the viewport's start edge.
/// - Positive (e.g. `18.5`): the viewport starts `18.5` pt down inside the row (its top sits
///   `-18.5` pt above the viewport top).
/// - Negative (e.g. `-24.0`): the row starts `24.0` pt inside the viewport (below leading
///   padding, a header above the list, or a skipped `no_scroll_anchor` row).
#[derive(Clone, Debug, PartialEq)]
pub struct ScrollAnchor {
    /// Stable key identifying the anchored row.
    pub key: String,
    /// Leading viewport offset relative to the anchored row's start edge (`camera - row_start`),
    /// in logical points (`f64`).
    pub local_offset: f64,
}

impl ScrollAnchor {
    /// Creates an anchor for `key` with within-row offset `local_offset` (`camera - row_start`).
    /// Non-finite `local_offset` values normalize to `0.0`.
    pub fn new(key: impl Into<String>, local_offset: f64) -> Self {
        Self {
            key: key.into(),
            local_offset: if local_offset.is_finite() { local_offset } else { 0.0 },
        }
    }

    /// Creates an anchor from a viewport-relative row start offset (`row_start - camera`, matching
    /// [`crate::Tx::read_anchor`]). Non-finite values normalize to `0.0`.
    pub fn from_viewport_offset(key: impl Into<String>, viewport_relative_start: f64) -> Self {
        let rel = if viewport_relative_start.is_finite() { viewport_relative_start } else { 0.0 };
        Self {
            key: key.into(),
            local_offset: if rel == 0.0 { 0.0 } else { -rel },
        }
    }

    /// The anchored row's stable key.
    #[inline]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// The viewport leading edge's offset within the anchored row (`camera - row_start`).
    #[inline]
    pub const fn local_offset(&self) -> f64 {
        self.local_offset
    }

    /// The anchored row's start edge relative to the viewport's leading edge
    /// (`row_start - camera`, negative when partially scrolled off-screen).
    #[inline]
    pub const fn viewport_relative_start(&self) -> f64 {
        if self.local_offset == 0.0 { 0.0 } else { -self.local_offset }
    }

    /// Captures the first row ending after `camera_origin` in `index` (with leading container
    /// padding `pad_start`), resolving its key via `key_at`.
    pub fn capture(
        index: &RowExtentIndex,
        camera_origin: f64,
        pad_start: f64,
        key_at: impl FnOnce(usize) -> Option<String>,
    ) -> Option<Self> {
        if index.is_empty() || !camera_origin.is_finite() || !pad_start.is_finite() {
            return None;
        }
        let row = index.first_ending_after_with_pad(pad_start, camera_origin);
        if row >= index.len() {
            return None;
        }
        let key = key_at(row)?;
        let row_start = pad_start + index.offset_of(row);
        Some(Self::new(key, camera_origin - row_start))
    }

    /// Restores the logical `f64` camera origin that keeps `self.key` at its recorded
    /// `local_offset` after splices or extent updates, clamped to `>= 0.0`.
    pub fn resolve(
        &self,
        index: &RowExtentIndex,
        pad_start: f64,
        index_of: impl FnOnce(&str) -> Option<usize>,
    ) -> Option<f64> {
        if !pad_start.is_finite() || !self.local_offset.is_finite() {
            return None;
        }
        let row = index_of(&self.key)?;
        if row >= index.len() {
            return None;
        }
        Some((pad_start + index.offset_of(row) + self.local_offset).max(0.0))
    }

    /// Signed scroll delta (`new_camera - current_camera`) needed to restore this anchor against
    /// `index`, or `0.0` when `self.key` is absent or inputs are non-finite.
    pub fn delta(
        &self,
        index: &RowExtentIndex,
        pad_start: f64,
        current_camera: f64,
        index_of: impl FnOnce(&str) -> Option<usize>,
    ) -> f64 {
        if !current_camera.is_finite() {
            return 0.0;
        }
        self.resolve(index, pad_start, index_of)
            .map_or(0.0, |target| target - current_camera)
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
    /// Captures a [`ScrollAnchor`] for the first anchor-eligible row visible at `camera_origin`
    /// (in list-local coordinates, matching [`Self::first_visible`]).
    #[allow(dead_code)]
    pub(crate) fn capture_anchor(&self, camera_origin: f64) -> Option<ScrollAnchor> {
        self.capture_anchor_where(camera_origin, |_| true)
    }

    /// Captures a [`ScrollAnchor`] for the first anchor-eligible row visible at `camera_origin`
    /// satisfying `keep`.
    #[allow(dead_code)]
    pub(crate) fn capture_anchor_where(
        &self,
        camera_origin: f64,
        keep: impl Fn(&str) -> bool,
    ) -> Option<ScrollAnchor> {
        if !camera_origin.is_finite() {
            return None;
        }
        let (key, row_start) = self.first_visible(camera_origin, keep)?;
        Some(ScrollAnchor::new(key, camera_origin - row_start))
    }

    /// Captures a [`ScrollAnchor`] restricted to rows starting before
    /// `camera_origin + self.viewport`.
    #[allow(dead_code)]
    pub(crate) fn capture_anchor_in_viewport(
        &self,
        camera_origin: f64,
        keep: impl Fn(&str) -> bool,
    ) -> Option<ScrollAnchor> {
        if !camera_origin.is_finite() {
            return None;
        }
        let (key, row_start) = self.first_visible_in_viewport(camera_origin, keep)?;
        Some(ScrollAnchor::new(key, camera_origin - row_start))
    }

    /// Resolves a list-local [`ScrollAnchor`] to its current `f64` camera origin in `O(log N)`.
    #[allow(dead_code)]
    pub(crate) fn resolve_anchor(&self, anchor: &ScrollAnchor) -> Option<f64> {
        let item = self.index_of(&anchor.key)?;
        let row = self.row_of_item(item);
        Some((self.pad_start_f64() + self.prefix(row) + anchor.local_offset).max(0.0))
    }

    /// Returns the wide [`ScrollAnchor`] for a viewport scrolled to `scroll_offset` along this
    /// list's axis (including `self.top`), skipping `El::no_scroll_anchor` rows.
    pub(crate) fn scroll_anchor_wide(&self, scroll_offset: f64) -> Option<ScrollAnchor> {
        if self.no_anchor || !scroll_offset.is_finite() || !(self.viewport > 0.0) {
            return None;
        }
        let top = f64::from(self.top);
        let list_offset = (scroll_offset - top).max(0.0);
        let limit = scroll_offset + f64::from(self.viewport) - top;
        if !(limit > list_offset) {
            return None;
        }
        let pad = self.pad_start_f64();
        let rows = self.row_count();
        let first_row = self.extents.first_ending_after_with_pad(pad, list_offset);
        let cols = self.grid_cols.max(1);
        for r in first_row..rows {
            let row_start = pad + self.prefix(r);
            if !(row_start < limit) {
                break;
            }
            let lo = r * cols;
            let hi = (lo + cols).min(self.keys.len());
            if let Some(i) = (lo..hi).find(|&i| !self.is_row_no_anchor(i)) {
                let rel = top + row_start - scroll_offset;
                if rel < f64::from(self.viewport) {
                    return Some(ScrollAnchor::from_viewport_offset(self.keys[i].clone(), rel));
                }
            }
        }
        None
    }

    /// Replaces `range` with `new_keys` (and optional per-row explicit `f64` extents) on a
    /// non-grid list, updating [`RowExtentIndex`] in `O(log N + K)` via B-tree split/join.
    ///
    /// Preserves measured/known/estimated heights, birth commits, `no_scroll_anchor` flags,
    /// keyed `focused_row`, `selected_row`, and offscreen `selection` pins for surviving rows.
    /// Returns `None`, mutating nothing, when `self.is_grid()`, `range` is out of bounds,
    /// `new_extents` length mismatches `new_keys`, or any new key duplicates another new key or a
    /// surviving row outside `range`.
    #[allow(dead_code)]
    pub fn splice_keys(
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
            if self.index_of(&new_keys[0]).is_some_and(|i| !range.contains(&i)) {
                return None;
            }
        } else if added > 1 {
            let mut seen = HashSet::with_capacity_and_hasher(added, Default::default());
            for k in &new_keys {
                if !seen.insert(k.as_str())
                    || self.index_of(k).is_some_and(|i| !range.contains(&i))
                {
                    return None;
                }
            }
        }
        if range.is_empty() && added == 0 {
            return Some(offset.and_then(|o| self.capture_anchor_in_viewport(o, |_| true)));
        }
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
        if let Some(exts) = new_extents {
            self.extents.splice(range.clone(), exts.iter().copied());
        } else {
            self.extents.splice_default(range.clone(), added);
        }
        self.born.splice(range.clone(), std::iter::repeat_n(commit, added));
        self.measured.splice(range.clone(), std::iter::repeat_n(None, added));
        if !self.known.is_empty() {
            self.known.splice(range.clone(), std::iter::repeat_n(None, added));
            if !self.known.iter().any(Option::is_some) {
                self.known.clear();
            }
        }
        let has_new_est = new_extents.is_some_and(|exts| exts.iter().any(Option::is_some));
        if !self.estimates.is_empty() || has_new_est {
            if self.estimates.is_empty() {
                self.estimates.resize(prev_len, None);
            }
            match new_extents {
                Some(exts) => {
                    self.estimates.splice(
                        range.clone(),
                        exts.iter().map(|o| o.map(|v| if !v.is_finite() || v <= 0.0 { 0.0 } else { v as f32 })),
                    );
                }
                None => {
                    self.estimates.splice(range.clone(), std::iter::repeat_n(None, added));
                }
            }
            if !self.estimates.iter().any(Option::is_some) {
                self.estimates = Vec::new();
            }
        }
        if !self.row_no_anchor.is_empty() {
            self.row_no_anchor.splice(range.clone(), std::iter::repeat_n(false, added));
            if !self.row_no_anchor.iter().any(|&v| v) {
                self.row_no_anchor = Vec::new();
            }
        }
        if is_pure_append {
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
        let new_start = remap_boundary(self.range.start, range.start, range.end, added);
        let new_end = remap_boundary(self.range.end, range.start, range.end, added).max(new_start);
        self.range = new_start.min(self.keys.len())..new_end.min(self.keys.len());
        self.pinned_header = self.pinned_header.and_then(|h| {
            if range.contains(&h) {
                None
            } else {
                Some(remap_boundary(h, range.start, range.end, added))
            }
        });
        self.keys_fresh = true;
        self.held = held;
        self.heights_cache.clear_stamp();
        self.reported_visible = None;
        self.mounted = None;
        #[cfg(debug_assertions)]
        {
            self.append_only_fast = false;
        }
        Some(anchor)
    }

    /// Prepends `new_keys` (with optional explicit `f64` extents) before row `0`, returning the
    /// surviving reader [`ScrollAnchor`] at `offset`.
    #[allow(dead_code)]
    pub fn prepend_keys(
        &mut self,
        new_keys: Vec<String>,
        new_extents: Option<&[Option<f64>]>,
        commit: u64,
        offset: Option<f64>,
    ) -> Option<Option<ScrollAnchor>> {
        self.splice_keys(0..0, new_keys, new_extents, commit, offset)
    }

    /// Viewport-local start offset of item `index`, subtracting `camera_origin` in `f64` before
    /// casting to `f32`.
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn local_row_offset(&self, index: usize, camera_origin: f64) -> f32 {
        let row = self.row_of_item(index);
        (self.pad_start_f64() + self.prefix(row) - camera_origin) as f32
    }

    /// Viewport-local `(start, end)` bounds of item `index`, subtracting `camera_origin` in `f64`
    /// before casting to `f32`.
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn local_row_bounds(&self, index: usize, camera_origin: f64) -> Option<(f32, f32)> {
        if index >= self.keys.len() {
            return None;
        }
        let row = self.row_of_item(index);
        let ext = self.extents.extent_of(row)?;
        let start = self.pad_start_f64() + self.prefix(row);
        let end = start + ext;
        Some(((start - camera_origin) as f32, (end - camera_origin) as f32))
    }

    /// Synchronizes `self.extents` at `row` from `measured` / `known` / `estimates`.
    #[inline]
    pub(super) fn sync_row_extent(&mut self, row: usize) -> bool {
        match self.measured.get(row).copied().flatten()
            .or_else(|| self.known_height(row))
            .or_else(|| self.row_estimate(row))
        {
            Some(h) => self.extents.set_extent(row, f64::from(h)),
            None => self.extents.clear_extent(row),
        }
    }

    /// Whether this list rebases Taffy padding to window-local coordinates for wide `f64` precision.
    #[inline]
    pub(crate) fn should_rebase(&self) -> bool {
        self.uses_growth_rows()
            && !self.nested
            && (self.before_f64 > VIRTUAL_REBASE_THRESHOLD || self.after_f64 > VIRTUAL_REBASE_THRESHOLD)
    }

    /// Whether the current mounted window omits giant leading or trailing spacers from Taffy.
    #[inline]
    pub(crate) fn is_rebased(&self) -> bool {
        self.layout_origin != 0.0 || self.tail_omitted != 0.0
    }

    /// Leading spacer handed to Taffy (`0.0` when rebased, else `self.before`).
    #[inline]
    pub(crate) fn taffy_before(&self) -> f32 {
        (self.before_f64 - self.layout_origin) as f32
    }

    /// Trailing spacer handed to Taffy (`0.0` when rebased, else `self.after`).
    #[inline]
    pub(crate) fn taffy_after(&self) -> f32 {
        (self.after_f64 - self.tail_omitted) as f32
    }

    /// Total extent omitted from Taffy layout padding (`layout_origin + tail_omitted`).
    #[inline]
    pub(crate) fn omitted_extent(&self) -> f64 {
        self.layout_origin + self.tail_omitted
    }

    /// Read-only access to the underlying [`RowExtentIndex`].
    #[allow(dead_code)]
    #[inline]
    pub(crate) fn extent_index(&self) -> &RowExtentIndex {
        &self.extents
    }
}