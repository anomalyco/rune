//! Stable reader scroll anchor (`ScrollAnchor`), rebase/extent-correction helpers, bulk extent
//! sync, and test-exercised incremental splice primitives for [`VirtualList`].

use super::{
    OptExtent, SCENE_ORIGIN_SPAN, VIRTUAL_REBASE_THRESHOLD, VirtualList,
    extent_index::ExtentBuilder,
};

#[cfg(any(test, feature = "test-helpers"))]
mod splice;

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
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn capture(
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
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn resolve(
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
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn delta(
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


/// Explicit collector for height/estimate mutations that tracks up to `32` dirty rows inline on
/// the stack, spills to a `Vec` up to `32.max(row_count / 8)` so sparse multi-row edits in large
/// lists stay `O(K log N)`, and drops straight to a single `O(N)` bottom-up [`ExtentBuilder`]
/// rebuild once the scaled threshold is exceeded.
enum DirtyState {
    Inline(usize),
    Spilled(Vec<usize>),
    Rebuild,
}

#[doc(hidden)] pub struct DirtyExtents {
    buf: [usize; INLINE_DIRTY_CAP],
    limit: usize,
    state: DirtyState,
}

impl DirtyExtents {
    #[inline]
    #[doc(hidden)] pub fn new(row_count: usize) -> Self {
        Self {
            buf: [0; INLINE_DIRTY_CAP],
            limit: INLINE_DIRTY_CAP.max(row_count / 8),
            state: DirtyState::Inline(0),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn push(&mut self, row: usize) {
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
    #[doc(hidden)] pub fn flush(self, list: &mut VirtualList) {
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
    /// Visits anchor-eligible visible items in leading-edge order for a viewport scrolled to
    /// `scroll_offset` along this list's axis, stopping early when `visit` returns `false`.
    fn visit_scroll_anchors_wide(
        &self,
        scroll_offset: f64,
        mut visit: impl FnMut(ScrollAnchor) -> bool,
    ) {
        if self.no_anchor
            || !scroll_offset.is_finite()
            || !self.viewport.is_finite()
            || self.viewport <= 0.0
        {
            return;
        }
        let top = self.top;
        let list_offset = (scroll_offset - top).max(0.0);
        let viewport_limit = scroll_offset + f64::from(self.viewport) - top;
        if !viewport_limit.is_finite() || viewport_limit <= list_offset {
            return;
        }
        let pad = self.pad_start_f64();
        let rows = self.row_count();
        let first_row = self.extents.first_ending_after_with_pad(pad, list_offset);
        for r in first_row..rows {
            let row_start = pad + self.prefix(r);
            if !row_start.is_finite() || row_start >= viewport_limit {
                break;
            }
            let row_extent = self.extents.extent_of(r).unwrap_or_else(|| f64::from(self.estimate));
            if !row_extent.is_finite() || row_extent <= 0.0 {
                continue;
            }
            let rel = top + row_start - scroll_offset;
            if !rel.is_finite() || rel >= f64::from(self.viewport) {
                continue;
            }
            for i in self.row_item_range(r) {
                if self.is_row_no_anchor(i) {
                    continue;
                }
                if !visit(ScrollAnchor::from_viewport_offset(self.keys[i].as_str(), rel)) {
                    return;
                }
            }
        }
    }

    /// Returns the wide [`ScrollAnchor`] for a viewport scrolled to `scroll_offset` along this
    /// list's axis (including `self.top`), skipping `El::no_scroll_anchor` rows.
    #[doc(hidden)] pub fn scroll_anchor_wide(&self, scroll_offset: f64) -> Option<ScrollAnchor> {
        let mut first = None;
        self.visit_scroll_anchors_wide(scroll_offset, |anchor| {
            first = Some(anchor);
            false
        });
        first
    }

    /// Returns up to `limit` wide [`ScrollAnchor`]s for anchor-eligible items visible in a
    /// viewport scrolled to `scroll_offset` along this list's axis (including `self.top`),
    /// ordered from the leading edge forward and skipping `El::no_scroll_anchor` items.
    #[doc(hidden)] pub fn scroll_anchors_wide(&self, scroll_offset: f64, limit: usize) -> Vec<ScrollAnchor> {
        if limit == 0 {
            return Vec::new();
        }
        let mut out = Vec::with_capacity(limit.min(16));
        self.visit_scroll_anchors_wide(scroll_offset, |anchor| {
            out.push(anchor);
            out.len() < limit
        });
        out
    }

    /// Synchronizes `self.extents` at `row` from `measured` / `known` / `estimates`.
    #[inline]
    #[doc(hidden)] pub fn sync_row_extent(&mut self, row: usize) -> bool {
        match self
            .measured
            .get(row)
            .copied()
            .and_then(OptExtent::to_option)
            .or_else(|| self.known_height(row))
            .or_else(|| self.row_estimate(row))
            .or_else(|| self.grid_full_row_height(row))
        {
            Some(h) => self.extents.set_extent(row, f64::from(h)),
            None => self.extents.clear_extent(row),
        }
    }

    /// Rebuilds `self.extents` bottom-up in `O(N)` with tightly packed B-tree leaves from the
    /// current `measured` / `known` / `estimates` layers.
    #[doc(hidden)] pub fn rebuild_extents(&mut self) {
        self.clear_stale_measured_if_pending();
        let rows = self.measured.len();
        let mut builder = ExtentBuilder::new();
        for r in 0..rows {
            let explicit = self.measured[r]
                .to_option()
                .or_else(|| self.known_height(r))
                .or_else(|| self.row_estimate(r))
                .or_else(|| self.grid_full_row_height(r))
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
    #[doc(hidden)] pub fn should_rebase(&self) -> bool {
        self.sole_scroll_child
            && self.uses_growth_rows()
            && !self.nested
            && (self.before_f64 > VIRTUAL_REBASE_THRESHOLD
                || self.after_f64 > VIRTUAL_REBASE_THRESHOLD)
    }

    /// Computes `(layout_origin, tail_omitted)` independently per end so omitting a giant
    /// trailing spacer (`after_f64 > VIRTUAL_REBASE_THRESHOLD`) does not force non-zero
    /// `layout_origin` while `before_f64` still fits within exact non-rebased coordinates.
    #[inline]
    #[doc(hidden)] pub fn rebase_omissions(&self) -> (f64, f64) {
        if !self.should_rebase() {
            return (0.0, 0.0);
        }
        (
            if self.before_f64 > VIRTUAL_REBASE_THRESHOLD { self.before_f64 } else { 0.0 },
            if self.after_f64 > VIRTUAL_REBASE_THRESHOLD { self.after_f64 } else { 0.0 },
        )
    }

    /// Whether the current mounted window omits giant leading or trailing spacers from Taffy.
    #[inline]
    #[doc(hidden)] pub fn is_rebased(&self) -> bool {
        self.layout_origin != 0.0 || self.tail_omitted != 0.0
    }

    /// Fast-path guard indicating whether [`Self::layout_extent_correction`] may be non-zero.
    #[inline]
    #[doc(hidden)] pub fn has_extent_correction(&self) -> bool {
        const F32_INT_LIMIT: f64 = 16_777_216.0;
        self.is_rebased()
            || f64::from(self.pad_start()) + self.before_f64 >= F32_INT_LIMIT
            || f64::from(self.pad_end()) + self.after_f64 >= F32_INT_LIMIT
    }

    /// Canonical `f64` extent omitted from Taffy layout (when rebased) or lost to `f32` padding
    /// quantization past `2^24` pt (when non-rebased). Returns `0.0` for ordinary lists.
    #[inline]
    #[doc(hidden)] pub fn layout_extent_correction(&self) -> f64 {
        if self.is_rebased() {
            self.layout_origin + self.tail_omitted
        } else {
            self.padding_rounding_residual()
        }
    }

    /// Leading spacer handed to Taffy (`0.0` when rebased, else `self.before`).
    #[inline]
    #[doc(hidden)] pub fn taffy_before(&self) -> f32 {
        (self.before_f64 - self.layout_origin) as f32
    }

    /// Where a growth-row list's scene `y` coordinates are counted from, in list content points:
    /// the leading extent rounded down to a multiple of [`SCENE_ORIGIN_SPAN`]. Paint restores this
    /// offset via `virtual_growth_origin`. Because it steps only once per span of scroll, shifting
    /// the mounted window leaves every surviving row's scene rect and paint-keep record intact.
    #[inline]
    #[doc(hidden)] pub fn scene_origin(&self) -> f64 {
        if self.before_f64 > 0.0 && self.before_f64.is_finite() {
            (self.before_f64 / SCENE_ORIGIN_SPAN).floor() * SCENE_ORIGIN_SPAN
        } else {
            0.0
        }
    }

    /// Offset subtracted from a growth row's Taffy layout `y` to obtain its scene `y`: the Taffy
    /// leading spacer less how far the mounted window starts past [`Self::scene_origin`].
    #[inline]
    #[doc(hidden)] pub fn scene_before(&self) -> f64 {
        f64::from(self.taffy_before()) - (self.before_f64 - self.scene_origin())
    }

    /// Converts a growth row's Taffy layout `y` into its scene `y` (see [`Self::scene_before`]).
    #[inline]
    #[doc(hidden)] pub fn scene_y(&self, local_y: f32) -> f32 {
        (f64::from(local_y) - self.scene_before()) as f32
    }

    /// Trailing spacer handed to Taffy (`0.0` when rebased, else `self.after`).
    #[inline]
    #[doc(hidden)] pub fn taffy_after(&self) -> f32 {
        (self.after_f64 - self.tail_omitted) as f32
    }

    /// Captures a [`ScrollAnchor`] for the first anchor-eligible row visible at `camera_origin`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn capture_anchor(&self, camera_origin: f64) -> Option<ScrollAnchor> {
        if !camera_origin.is_finite() {
            return None;
        }
        let (key, row_start) = self.first_visible(camera_origin, |_| true)?;
        Some(ScrollAnchor::new(key, camera_origin - row_start))
    }

    /// Captures a [`ScrollAnchor`] restricted to rows starting before `camera_origin + viewport`.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn capture_anchor_in_viewport(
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
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn resolve_anchor(&self, anchor: &ScrollAnchor) -> Option<f64> {
        let item = self.index_of(&anchor.key)?;
        let row = self.row_of_item(item);
        Some((self.pad_start_f64() + self.prefix(row) + anchor.local_offset).max(0.0))
    }
}
