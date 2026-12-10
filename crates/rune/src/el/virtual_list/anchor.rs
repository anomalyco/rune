//! Stable reader scroll anchor (`ScrollAnchor`), rebase/extent-correction helpers, bulk extent
//! sync, and test-exercised incremental splice primitives for [`VirtualList`].

#[cfg(test)]
use std::ops::Range;
#[cfg(test)]
use std::rc::Rc;

#[cfg(test)]
use super::RowKey;
#[cfg(test)]
use super::places::Places;
use super::{
    OptExtent, SCENE_ORIGIN_SPAN, VIRTUAL_REBASE_THRESHOLD, VirtualList,
    extent_index::ExtentBuilder,
};
#[cfg(test)]
use crate::runtime::HashSet;

/// Minimum inline dirty-row capacity and lower bound on the scaled bulk-rebuild threshold
/// (`32.max(row_count / 8)`).
const INLINE_DIRTY_CAP: usize = 32;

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
            local_offset: if local_offset.is_finite() {
                local_offset
            } else {
                0.0
            },
        }
    }

    /// Creates an anchor from a viewport-relative row start offset (`row_start - camera`, matching
    /// [`crate::Tx::read_anchor`]). Non-finite values normalize to `0.0`.
    pub fn from_viewport_offset(key: impl Into<String>, viewport_relative_start: f64) -> Self {
        let rel = if viewport_relative_start.is_finite() {
            viewport_relative_start
        } else {
            0.0
        };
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
        if self.local_offset == 0.0 {
            0.0
        } else {
            -self.local_offset
        }
    }

    /// Captures the first row ending after `camera_origin` in `index` (with leading container
    /// padding `pad_start`), resolving its key via `key_at`.
    #[cfg(test)]
    pub(crate) fn capture(
        index: &super::RowExtentIndex,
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
    #[cfg(test)]
    pub(crate) fn resolve(
        &self,
        index: &super::RowExtentIndex,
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
    #[cfg(test)]
    pub(crate) fn delta(
        &self,
        index: &super::RowExtentIndex,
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

/// Releases excessive spare capacity after large deletions with 4×/2× hysteresis.
#[cfg(test)]
#[inline]
fn shrink_hysteresis<T>(v: &mut Vec<T>) {
    let len = v.len();
    if v.capacity() > 256 && v.capacity() > len.saturating_mul(4) {
        v.shrink_to(len.saturating_mul(2).max(256));
    }
}

#[cfg(test)]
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

/// Explicit collector for height/estimate mutations that tracks up to `32` dirty rows inline on
/// the stack, spills to a `Vec` up to `32.max(row_count / 8)` so sparse multi-row edits in large
/// lists stay `O(K log N)`, and drops straight to a single `O(N)` bottom-up [`ExtentBuilder`]
/// rebuild once the scaled threshold is exceeded.
enum DirtyState {
    Inline(usize),
    Spilled(Vec<usize>),
    Rebuild,
}

pub(super) struct DirtyExtents {
    buf: [usize; INLINE_DIRTY_CAP],
    limit: usize,
    state: DirtyState,
}

impl DirtyExtents {
    #[inline]
    pub(super) fn new(row_count: usize) -> Self {
        Self {
            buf: [0; INLINE_DIRTY_CAP],
            limit: INLINE_DIRTY_CAP.max(row_count / 8),
            state: DirtyState::Inline(0),
        }
    }

    #[inline]
    pub(super) fn push(&mut self, row: usize) {
        match &mut self.state {
            DirtyState::Inline(len) => {
                if *len < self.buf.len() {
                    self.buf[*len] = row;
                    *len += 1;
                } else if *len >= self.limit {
                    self.state = DirtyState::Rebuild;
                } else {
                    let mut rows = Vec::with_capacity((*len * 2).min(self.limit));
                    rows.extend_from_slice(&self.buf);
                    rows.push(row);
                    self.state = DirtyState::Spilled(rows);
                }
            }
            DirtyState::Spilled(rows) => {
                if rows.len() >= self.limit {
                    self.state = DirtyState::Rebuild;
                } else {
                    rows.push(row);
                }
            }
            DirtyState::Rebuild => {}
        }
    }

    #[inline]
    pub(super) fn flush(self, list: &mut VirtualList) {
        match self.state {
            DirtyState::Inline(len) => {
                for &r in &self.buf[..len] {
                    list.sync_row_extent(r);
                }
            }
            DirtyState::Spilled(rows) => {
                for r in rows {
                    list.sync_row_extent(r);
                }
            }
            DirtyState::Rebuild => list.rebuild_extents(),
        }
    }
}

impl VirtualList {
    /// Returns the wide [`ScrollAnchor`] for a viewport scrolled to `scroll_offset` along this
    /// list's axis (including `self.top`), skipping `El::no_scroll_anchor` rows.
    pub(crate) fn scroll_anchor_wide(&self, scroll_offset: f64) -> Option<ScrollAnchor> {
        if self.no_anchor
            || !scroll_offset.is_finite()
            || !self.viewport.is_finite()
            || self.viewport <= 0.0
        {
            return None;
        }
        let top = f64::from(self.top);
        let list_offset = (scroll_offset - top).max(0.0);
        let limit = scroll_offset + f64::from(self.viewport) - top;
        if !limit.is_finite() || limit <= list_offset {
            return None;
        }
        let pad = self.pad_start_f64();
        let rows = self.row_count();
        let first_row = self.extents.first_ending_after_with_pad(pad, list_offset);
        let cols = self.grid_cols.max(1);
        for r in first_row..rows {
            let row_start = pad + self.prefix(r);
            if !row_start.is_finite() || row_start >= limit {
                break;
            }
            let lo = r * cols;
            let hi = (lo + cols).min(self.keys.len());
            if let Some(i) = (lo..hi).find(|&i| !self.is_row_no_anchor(i)) {
                let rel = top + row_start - scroll_offset;
                if rel < f64::from(self.viewport) {
                    return Some(ScrollAnchor::from_viewport_offset(
                        self.keys[i].as_str(),
                        rel,
                    ));
                }
            }
        }
        None
    }

    /// Synchronizes `self.extents` at `row` from `measured` / `known` / `estimates`.
    #[inline]
    pub(super) fn sync_row_extent(&mut self, row: usize) -> bool {
        match self
            .measured
            .get(row)
            .copied()
            .and_then(OptExtent::to_option)
            .or_else(|| self.known_height(row))
            .or_else(|| self.row_estimate(row))
        {
            Some(h) => self.extents.set_extent(row, f64::from(h)),
            None => self.extents.clear_extent(row),
        }
    }

    /// Rebuilds `self.extents` bottom-up in `O(N)` with tightly packed B-tree leaves from the
    /// current `measured` / `known` / `estimates` layers.
    pub(super) fn rebuild_extents(&mut self) {
        self.clear_stale_measured_if_pending();
        let rows = self.measured.len();
        let mut builder = ExtentBuilder::new();
        for r in 0..rows {
            let explicit = self.measured[r]
                .to_option()
                .or_else(|| self.known_height(r))
                .or_else(|| self.row_estimate(r))
                .map(f64::from);
            builder.push(explicit);
        }
        let prev_ext_gen = self.extents.extents_gen();
        self.extents = builder.finish(f64::from(self.estimate), f64::from(self.gap));
        self.extents.advance_extents_gen_from(prev_ext_gen);
        self.heights_cache.clear_reconcile();
        debug_assert_eq!(self.extents.has_stale(), self.heights_cache.is_pending());
    }

    /// Whether this list rebases Taffy padding to window-local coordinates for wide `f64` precision.
    ///
    /// Restricted to direct sole in-flow vertical growth-row children of their scroll viewport so
    /// trailing siblings, footers, second virtual lists, and enclosing styled/padded/growth
    /// wrappers never collapse or overlap when offscreen spacers are omitted from Taffy.
    #[inline]
    pub(crate) fn should_rebase(&self) -> bool {
        self.sole_scroll_child
            && self.uses_growth_rows()
            && !self.nested
            && (self.before_f64 > VIRTUAL_REBASE_THRESHOLD
                || self.after_f64 > VIRTUAL_REBASE_THRESHOLD)
    }

    /// Whether the current mounted window omits giant leading or trailing spacers from Taffy.
    #[inline]
    pub(crate) fn is_rebased(&self) -> bool {
        self.layout_origin != 0.0 || self.tail_omitted != 0.0
    }

    /// Fast-path guard indicating whether [`Self::layout_extent_correction`] may be non-zero.
    #[inline]
    pub(crate) fn has_extent_correction(&self) -> bool {
        const F32_INT_LIMIT: f64 = 16_777_216.0;
        self.is_rebased()
            || f64::from(self.pad_start()) + self.before_f64 >= F32_INT_LIMIT
            || f64::from(self.pad_end()) + self.after_f64 >= F32_INT_LIMIT
    }

    /// Canonical `f64` extent omitted from Taffy layout (when rebased) or lost to `f32` padding
    /// quantization past `2^24` pt (when non-rebased). Returns `0.0` for ordinary lists.
    #[inline]
    pub(crate) fn layout_extent_correction(&self) -> f64 {
        if self.is_rebased() {
            self.layout_origin + self.tail_omitted
        } else {
            self.padding_rounding_residual()
        }
    }

    /// Leading spacer handed to Taffy (`0.0` when rebased, else `self.before`).
    #[inline]
    pub(crate) fn taffy_before(&self) -> f32 {
        (self.before_f64 - self.layout_origin) as f32
    }

    /// Where a growth-row list's scene `y` coordinates are counted from, in list content points:
    /// the leading extent rounded down to a multiple of [`SCENE_ORIGIN_SPAN`]. Paint restores this
    /// offset via `virtual_growth_origin`. Because it steps only once per span of scroll, shifting
    /// the mounted window leaves every surviving row's scene rect and paint-keep record intact.
    #[inline]
    pub(crate) fn scene_origin(&self) -> f64 {
        if self.before_f64 > 0.0 && self.before_f64.is_finite() {
            (self.before_f64 / SCENE_ORIGIN_SPAN).floor() * SCENE_ORIGIN_SPAN
        } else {
            0.0
        }
    }

    /// Offset subtracted from a growth row's Taffy layout `y` to obtain its scene `y`: the Taffy
    /// leading spacer less how far the mounted window starts past [`Self::scene_origin`].
    #[inline]
    pub(crate) fn scene_before(&self) -> f64 {
        f64::from(self.taffy_before()) - (self.before_f64 - self.scene_origin())
    }

    /// Converts a growth row's Taffy layout `y` into its scene `y` (see [`Self::scene_before`]).
    #[inline]
    pub(crate) fn scene_y(&self, local_y: f32) -> f32 {
        (f64::from(local_y) - self.scene_before()) as f32
    }

    /// Trailing spacer handed to Taffy (`0.0` when rebased, else `self.after`).
    #[inline]
    pub(crate) fn taffy_after(&self) -> f32 {
        (self.after_f64 - self.tail_omitted) as f32
    }

    /// Captures a [`ScrollAnchor`] for the first anchor-eligible row visible at `camera_origin`.
    #[cfg(test)]
    pub(crate) fn capture_anchor(&self, camera_origin: f64) -> Option<ScrollAnchor> {
        if !camera_origin.is_finite() {
            return None;
        }
        let (key, row_start) = self.first_visible(camera_origin, |_| true)?;
        Some(ScrollAnchor::new(key, camera_origin - row_start))
    }

    /// Captures a [`ScrollAnchor`] restricted to rows starting before `camera_origin + viewport`.
    #[cfg(test)]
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
    #[cfg(test)]
    pub(crate) fn resolve_anchor(&self, anchor: &ScrollAnchor) -> Option<f64> {
        let item = self.index_of(&anchor.key)?;
        let row = self.row_of_item(item);
        Some((self.pad_start_f64() + self.prefix(row) + anchor.local_offset).max(0.0))
    }

    /// Replaces `range` with `new_keys` (and optional per-row explicit `f64` extents) on a
    /// non-grid list, updating [`super::RowExtentIndex`] via B-tree split/join, remapping
    /// `range`, `pinned_header`, and `sticky_headers`, and shrinking sparse vectors on deletion.
    #[cfg(test)]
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
            assert!(
                u32::try_from(self.keys.len().saturating_add(added)).is_ok(),
                "VirtualList row count exceeds u32::MAX"
            );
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
        self.reported_visible = None;
        self.mounted = None;
        #[cfg(debug_assertions)]
        {
            self.append_only_fast = false;
        }
        Some(anchor)
    }

    /// Prepends `new_keys` (with optional explicit `f64` extents) before row `0`.
    #[cfg(test)]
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
    #[cfg(test)]
    #[inline]
    pub(crate) fn local_row_offset(&self, index: usize, camera_origin: f64) -> f32 {
        let row = self.row_of_item(index);
        (self.pad_start_f64() + self.prefix(row) - camera_origin) as f32
    }

    /// Viewport-local `(start, end)` bounds of item `index`, subtracting `camera_origin` in `f64`.
    #[cfg(test)]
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

    /// Read-only access to the underlying [`super::RowExtentIndex`].
    #[cfg(test)]
    #[inline]
    pub(crate) fn extent_index(&self) -> &super::RowExtentIndex {
        &self.extents
    }
}
