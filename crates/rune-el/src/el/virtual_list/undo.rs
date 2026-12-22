//! Compact `O(visible + delta)` rollback state for [`VirtualList`] during isolated
//! [`RetainedRegion`](crate::RetainedRegion) splices.
//!
//! On the hot path (`same_keys` or 1D `virtual_rows_append_only` with unchanged prefix heights),
//! capturing and committing a splice never clones `O(total_rows)` backing buffers (`keys`,
//! `places`, `measured`, `known`, `estimates`, `row_no_anchor`, `born`, `extents`,
//! `grid_row_map`). Only if an `O(total_rows)` destructive mutation is about to run does
//! [`VirtualListUndo::promote_full`] lazily snapshot the full pre-splice table.

use std::ops::Range;
use std::rc::Rc;

use super::heights::HeightsCache;
use super::{GridFullRow, KnownHeightsKey, Mounted, OptExtent, OverscanFill, PinnedHeaders, PrefixBootstrap, RowKey, RowKeySet, StickyIndex, VirtualFill, VirtualList};
use crate::el::virtual_rows::{EagerSetItems, RowHeights, RowLabels, RowSetPos};
use rune_core::HashSet;
use crate::runtime::selectable::virtual_selection::PinnedSelection;

/// Per-list rollback entry stored in `VirtualSpliceCheckpoint`.
#[doc(hidden)] pub enum VirtualListUndo {
    /// Compact `O(visible)` delta journal; never clones `O(total_rows)` buffers on the happy path.
    Delta(Box<VirtualListDelta>),
    /// Full pre-splice clone, created lazily only before an `O(total_rows)` destructive mutation.
    Full(VirtualList),
    /// Transient sentinel used while upgrading `Delta -> Full` in place.
    Empty,
}

impl VirtualListUndo {
    /// Captures an `O(visible)` delta checkpoint of `v` without cloning `O(total_rows)` vectors.
    #[doc(hidden)] pub fn capture(v: &VirtualList) -> Self {
        Self::Delta(Box::new(VirtualListDelta::capture(v)))
    }

    /// Lazily upgrades a `Delta` entry to a full pre-splice `VirtualList` clone immediately before
    /// an `O(total_rows)` destructive mutation runs on `current`.
    #[doc(hidden)] pub fn promote_full(&mut self, current: &VirtualList) {
        if !matches!(self, Self::Delta(_)) {
            return;
        }
        let prev = std::mem::replace(self, Self::Empty);
        if let Self::Delta(delta) = prev {
            let mut snap = current.clone();
            delta.restore(&mut snap);
            *self = Self::Full(snap);
        }
    }

    /// Records the pre-splice measured height & explicit extent of mounted row `row` (at most once
    /// per row, `O(1)` per visible row) while in `Delta` mode.
    #[inline]
    #[doc(hidden)] pub fn record_measured_row(&mut self, v: &VirtualList, row: usize) {
        if let Self::Delta(delta) = self {
            delta.record_measured_row(v, row);
        }
    }

    /// Records the pre-splice `row_no_anchor[index]` bit before mutating it while in `Delta` mode.
    #[inline]
    #[doc(hidden)] pub fn record_no_anchor(&mut self, v: &VirtualList, index: usize, next: bool) {
        if let Self::Delta(delta) = self {
            delta.record_no_anchor(v, index, next);
        }
    }

    /// Restores `v` to its exact pre-splice state.
    #[doc(hidden)] pub fn restore(self, v: &mut VirtualList) {
        match self {
            Self::Delta(delta) => delta.restore(v),
            Self::Full(orig) => *v = orig,
            Self::Empty => {}
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn is_delta(&self) -> bool {
        matches!(self, Self::Delta(_))
    }
}

/// Scalar, `O(visible)`, and touched-row rollback record for a [`VirtualList`].
#[doc(hidden)] pub struct VirtualListDelta {
    prev_len: usize,
    prev_rows: usize,
    extents_gen: u64,
    had_known: bool,
    had_estimates: bool,
    had_no_anchor: bool,
    saved_measured: Vec<(usize, OptExtent, Option<f64>)>,
    saved_no_anchor: Vec<(usize, bool)>,
    heights_cache: HeightsCache,
    keys_fresh: bool,
    held: bool,
    entering: RowKeySet,
    range: Range<usize>,
    before: f32,
    after: f32,
    before_f64: f64,
    after_f64: f64,
    sole_scroll_child: bool,
    layout_origin: f64,
    tail_omitted: f64,
    estimate: f32,
    indexed: bool,
    horizontal: bool,
    grid_cols: usize,
    grid_cell_w: f32,
    grid_col_gap: f32,
    grid_fixed_cols: Option<usize>,
    grid_measured_width: Option<f32>,
    grid_full_rows: Option<Rc<[GridFullRow]>>,
    grid_avail_w: f32,
    col_range: Range<usize>,
    pad_left_grid: f32,
    pad_right_grid: f32,
    grid_viewport_w: f32,
    grid_left: f64,
    grid_scroll_x_path: Option<Box<str>>,
    grid_col_window_ok: bool,
    overscan_override: Option<(f32, f32)>,
    last_scroll_vel: f32,
    keep_mounted_up_to: u32,
    initial_quiet_prefix: u32,
    initial_quiet_commit: Option<u64>,
    fill_mode: VirtualFill,
    set_pos: Option<RowSetPos>,
    row_labels: Option<RowLabels>,
    eager_set_items: Option<EagerSetItems>,
    shown: HashSet<RowKey>,
    focused_row: Option<RowKey>,
    selection: PinnedSelection,
    selected_row: Option<RowKey>,
    reveal_selected: Option<RowKey>,
    reveal_selected_enabled: bool,
    scroll_path: String,
    viewport: f32,
    last_measured_viewport: f32,
    viewport_end_inset: f32,
    top: f64,
    nested: bool,
    tail: f64,
    passed: bool,
    pad_top: f32,
    pad_bottom: f32,
    pad_left: f32,
    pad_right: f32,
    sticky_headers: Option<Rc<[(usize, u8)]>>,
    sticky_index: Option<Rc<StickyIndex>>,
    pinned_headers: PinnedHeaders,
    gap: f32,
    no_anchor: bool,
    anchor_off_top: bool,
    anchor: Option<(RowKey, f64)>,
    anchor_offset: Option<f64>,
    keys_version: Option<u64>,
    keys_prefix_version: Option<u64>,
    keys_evicted: Option<(u64, u64)>,
    visible_inset: (f32, f32),
    reported_visible: Option<Range<usize>>,
    reported_fully_visible: Option<Range<usize>>,
    reported_visible_detail: Option<crate::el::VisibleRows>,
    mounted: Option<Mounted>,
    overscan_fill: OverscanFill,
    prefix_bootstrap: Option<PrefixBootstrap>,
    instant_pose_fill: bool,
    keys_gen: u64,
    layout_gen: u64,
    last_committed_geom: Option<(u32, u64, u64, u32, u32, u32)>,
    row_reads: crate::memo::Reads,
    #[cfg(debug_assertions)]
    append_only_fast: bool,
    #[cfg(debug_assertions)]
    append_source: Option<&'static std::panic::Location<'static>>,
}

impl VirtualListDelta {
    fn capture(v: &VirtualList) -> Self {
        Self {
            prev_len: v.keys.len(),
            prev_rows: v.measured.len(),
            extents_gen: v.extents.extents_gen(),
            had_known: !v.known.is_empty(),
            had_estimates: !v.estimates.is_empty(),
            had_no_anchor: !v.row_no_anchor.is_empty(),
            saved_measured: Vec::new(),
            saved_no_anchor: Vec::new(),
            heights_cache: v.heights_cache.clone(),
            keys_fresh: v.keys_fresh,
            held: v.held,
            entering: v.entering.clone(),
            range: v.range.clone(),
            before: v.before,
            after: v.after,
            before_f64: v.before_f64,
            after_f64: v.after_f64,
            sole_scroll_child: v.sole_scroll_child,
            layout_origin: v.layout_origin,
            tail_omitted: v.tail_omitted,
            estimate: v.estimate,
            indexed: v.indexed,
            horizontal: v.horizontal,
            grid_cols: v.grid_cols,
            grid_cell_w: v.grid_cell_w,
            grid_col_gap: v.grid_col_gap,
            grid_fixed_cols: v.grid_fixed_cols,
            grid_measured_width: v.grid_measured_width,
            grid_full_rows: v.grid_full_rows.clone(),
            grid_avail_w: v.grid_avail_w,
            col_range: v.col_range.clone(),
            pad_left_grid: v.pad_left_grid,
            pad_right_grid: v.pad_right_grid,
            grid_viewport_w: v.grid_viewport_w,
            grid_left: v.grid_left,
            grid_scroll_x_path: v.grid_scroll_x_path.clone(),
            grid_col_window_ok: v.grid_col_window_ok,
            overscan_override: v.overscan_override,
            last_scroll_vel: v.last_scroll_vel,
            keep_mounted_up_to: v.keep_mounted_up_to,
            initial_quiet_prefix: v.initial_quiet_prefix,
            initial_quiet_commit: v.initial_quiet_commit,
            fill_mode: v.fill_mode,
            set_pos: v.set_pos.clone(),
            row_labels: v.row_labels.clone(),
            eager_set_items: v.eager_set_items.clone(),
            shown: v.shown.clone(),
            focused_row: v.focused_row.clone(),
            selection: v.selection.clone(),
            selected_row: v.selected_row.clone(),
            reveal_selected: v.reveal_selected.clone(),
            reveal_selected_enabled: v.reveal_selected_enabled,
            scroll_path: v.scroll_path.clone(),
            viewport: v.viewport,
            last_measured_viewport: v.last_measured_viewport,
            viewport_end_inset: v.viewport_end_inset,
            top: v.top,
            nested: v.nested,
            tail: v.tail,
            passed: v.passed,
            pad_top: v.pad_top,
            pad_bottom: v.pad_bottom,
            pad_left: v.pad_left,
            pad_right: v.pad_right,
            sticky_headers: v.sticky_headers.clone(),
            sticky_index: v.sticky_index.clone(),
            pinned_headers: v.pinned_headers.clone(),
            gap: v.gap,
            no_anchor: v.no_anchor,
            anchor_off_top: v.anchor_off_top,
            anchor: v.anchor.clone(),
            anchor_offset: v.anchor_offset,
            keys_version: v.keys_version,
            keys_prefix_version: v.keys_prefix_version,
            keys_evicted: v.keys_evicted,
            visible_inset: v.visible_inset,
            reported_visible: v.reported_visible.clone(),
            reported_fully_visible: v.reported_fully_visible.clone(),
            reported_visible_detail: v.reported_visible_detail.clone(),
            mounted: v.mounted.clone(),
            overscan_fill: v.overscan_fill,
            prefix_bootstrap: v.prefix_bootstrap.clone(),
            instant_pose_fill: v.instant_pose_fill,
            keys_gen: v.keys_gen,
            layout_gen: v.layout_gen,
            last_committed_geom: v.last_committed_geom,
            row_reads: v.row_reads.clone(),
            #[cfg(debug_assertions)]
            append_only_fast: v.append_only_fast,
            #[cfg(debug_assertions)]
            append_source: v.append_source,
        }
    }

    fn record_measured_row(&mut self, v: &VirtualList, row: usize) {
        if row >= self.prev_rows || row >= v.measured.len() {
            return;
        }
        if self.saved_measured.iter().any(|&(r, _, _)| r == row) {
            return;
        }
        self.saved_measured
            .push((row, v.measured[row], v.extents.explicit_extent_of(row)));
    }

    fn record_no_anchor(&mut self, v: &VirtualList, index: usize, next: bool) {
        if !self.had_no_anchor || index >= self.prev_len {
            return;
        }
        let cur = v.row_no_anchor.get(index).copied().unwrap_or(false);
        if cur == next || self.saved_no_anchor.iter().any(|&(i, _)| i == index) {
            return;
        }
        self.saved_no_anchor.push((index, cur));
    }

    fn restore(self, v: &mut VirtualList) {
        if v.keys.len() > self.prev_len {
            v.places.remove_tail(&v.keys, self.prev_len);
            v.keys.truncate(self.prev_len);
            v.born.truncate(self.prev_len);
        }
        if self.had_no_anchor {
            if v.row_no_anchor.len() > self.prev_len {
                v.row_no_anchor.truncate(self.prev_len);
            }
            for (index, old) in self.saved_no_anchor {
                if let Some(slot) = v.row_no_anchor.get_mut(index) {
                    *slot = old;
                }
            }
        } else {
            v.row_no_anchor.clear();
        }
        let cur_rows = v.measured.len();
        if cur_rows > self.prev_rows {
            v.measured.truncate(self.prev_rows);
            if self.had_known {
                v.known.truncate(self.prev_rows);
            } else {
                v.known.clear();
            }
            if self.had_estimates {
                v.estimates.truncate(self.prev_rows);
            } else {
                v.estimates.clear();
            }
            v.extents
                .replace_range_fresh(self.prev_rows..cur_rows, std::iter::empty());
        } else {
            if !self.had_known {
                v.known.clear();
            }
            if !self.had_estimates {
                v.estimates.clear();
            }
        }
        for (row, old_measured, old_extent) in self.saved_measured {
            if let Some(slot) = v.measured.get_mut(row) {
                *slot = old_measured;
            }
            match old_extent {
                Some(e) => {
                    v.extents.set_extent(row, e);
                }
                None => {
                    v.extents.clear_extent(row);
                }
            }
        }
        v.extents.set_mutation_gen(self.extents_gen);

        v.heights_cache = self.heights_cache;
        v.keys_fresh = self.keys_fresh;
        v.held = self.held;
        v.entering = self.entering;
        v.range = self.range;
        v.before = self.before;
        v.after = self.after;
        v.before_f64 = self.before_f64;
        v.after_f64 = self.after_f64;
        v.sole_scroll_child = self.sole_scroll_child;
        v.layout_origin = self.layout_origin;
        v.tail_omitted = self.tail_omitted;
        v.estimate = self.estimate;
        v.indexed = self.indexed;
        v.horizontal = self.horizontal;
        v.grid_cols = self.grid_cols;
        v.grid_cell_w = self.grid_cell_w;
        v.grid_col_gap = self.grid_col_gap;
        v.grid_fixed_cols = self.grid_fixed_cols;
        v.grid_measured_width = self.grid_measured_width;
        v.grid_full_rows = self.grid_full_rows;
        v.grid_avail_w = self.grid_avail_w;
        v.col_range = self.col_range;
        v.pad_left_grid = self.pad_left_grid;
        v.pad_right_grid = self.pad_right_grid;
        v.grid_viewport_w = self.grid_viewport_w;
        v.grid_left = self.grid_left;
        v.grid_scroll_x_path = self.grid_scroll_x_path;
        v.grid_col_window_ok = self.grid_col_window_ok;
        v.overscan_override = self.overscan_override;
        v.last_scroll_vel = self.last_scroll_vel;
        v.keep_mounted_up_to = self.keep_mounted_up_to;
        v.initial_quiet_prefix = self.initial_quiet_prefix;
        v.initial_quiet_commit = self.initial_quiet_commit;
        v.fill_mode = self.fill_mode;
        v.set_pos = self.set_pos;
        v.row_labels = self.row_labels;
        v.eager_set_items = self.eager_set_items;
        v.shown = self.shown;
        v.focused_row = self.focused_row;
        v.selection = self.selection;
        v.selected_row = self.selected_row;
        v.reveal_selected = self.reveal_selected;
        v.reveal_selected_enabled = self.reveal_selected_enabled;
        v.scroll_path = self.scroll_path;
        v.viewport = self.viewport;
        v.last_measured_viewport = self.last_measured_viewport;
        v.viewport_end_inset = self.viewport_end_inset;
        v.top = self.top;
        v.nested = self.nested;
        v.tail = self.tail;
        v.passed = self.passed;
        v.pad_top = self.pad_top;
        v.pad_bottom = self.pad_bottom;
        v.pad_left = self.pad_left;
        v.pad_right = self.pad_right;
        v.sticky_headers = self.sticky_headers;
        v.sticky_index = self.sticky_index;
        v.pinned_headers = self.pinned_headers;
        v.gap = self.gap;
        v.no_anchor = self.no_anchor;
        v.anchor_off_top = self.anchor_off_top;
        v.anchor = self.anchor;
        v.anchor_offset = self.anchor_offset;
        v.keys_version = self.keys_version;
        v.keys_prefix_version = self.keys_prefix_version;
        v.keys_evicted = self.keys_evicted;
        v.visible_inset = self.visible_inset;
        v.reported_visible = self.reported_visible;
        v.reported_fully_visible = self.reported_fully_visible;
        v.reported_visible_detail = self.reported_visible_detail;
        v.mounted = self.mounted;
        v.overscan_fill = self.overscan_fill;
        v.prefix_bootstrap = self.prefix_bootstrap;
        v.instant_pose_fill = self.instant_pose_fill;
        v.keys_gen = self.keys_gen;
        v.layout_gen = self.layout_gen;
        v.last_committed_geom = self.last_committed_geom;
        v.row_reads = self.row_reads;
        #[cfg(debug_assertions)]
        {
            v.append_only_fast = self.append_only_fast;
            v.append_source = self.append_source;
        }
    }
}

impl VirtualList {
    #[inline]
    #[doc(hidden)] pub fn gap_val(&self) -> f32 {
        self.gap
    }

    #[inline]
    #[doc(hidden)] pub fn estimate_val(&self) -> f32 {
        self.estimate
    }

    /// Conservative `O(1)` check for whether [`Self::sync_extents_checked`] could mutate any row
    /// index `< prev_rows` in `known`, `estimates`, `measured`, or `extents`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn will_sync_touch_prefix(
        &self,
        heights: Option<&RowHeights>,
        heights_key: KnownHeightsKey,
        estimates: Option<&RowHeights>,
        estimates_key: KnownHeightsKey,
        same_keys: bool,
        appended_from: Option<usize>,
        allow_unchanged_skip: bool,
    ) -> bool {
        if self.heights_cache.is_pending() || self.extents.has_stale() {
            return true;
        }
        let len = self.keys.len();
        let grid_cols = self.grid_cols;
        let layer_safe = |cb: Option<&RowHeights>,
                          vec_empty: bool,
                          slot: &super::heights::StampSlot,
                          key: KnownHeightsKey| {
            match cb {
                None => vec_empty,
                Some(h) => {
                    slot.would_skip(h.id(), key, len, grid_cols, same_keys, allow_unchanged_skip)
                        || appended_from
                            .is_some_and(|start| slot.would_suffix(start, key, grid_cols))
                }
            }
        };
        !layer_safe(
            heights,
            self.known.is_empty(),
            &self.heights_cache.known,
            heights_key,
        ) || !layer_safe(
            estimates,
            self.estimates.is_empty(),
            &self.heights_cache.estimates,
            estimates_key,
        )
    }
}