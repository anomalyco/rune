//! Visible range, mounted window placement and window coverage queries of a [`VirtualList`].
use super::*;

/// Tolerance (points) for [`crate::el::VisibleRows::fully_visible`] containment so fractional
/// scroll offsets or sub-pixel rounding at the viewport edge do not exclude an otherwise
/// fully-visible row.
#[doc(hidden)] pub const FULLY_VISIBLE_TOLERANCE_PT: f64 = 1.0;

impl VirtualList {
    /// The item index range intersecting the scroll viewport (`offset .. offset + viewport`).
    pub fn visible_range(&self, offset: f64, pinned: bool) -> Range<usize> {
        if self.row_count() == 0 { return 0..0; }
        let max = self.camera_max_offset();
        let offset = if pinned { max } else { offset.clamp(0.0, max) };
        let pad = self.pad_start_f64();
        let start = self.extents.first_ending_after_with_pad(pad, offset);
        let end = self.extents.first_starting_at_or_after_with_pad(pad, offset + f64::from(self.viewport)).max(start);
        self.item_range_of_rows(start..end)
    }

    /// Overlapping and fully-visible item index ranges for a scroll viewport scrolled to
    /// `scroll_offset` along this list's axis (or pinned to its end when `pinned`), after
    /// shrinking the viewport's leading edge by `leading_inset` and trailing edge by
    /// `trailing_inset` (both in points, measured from the scroll viewport's edges).
    pub fn visible_rows_with_inset(
        &self,
        scroll_offset: f64,
        pinned: bool,
        leading_inset: f64,
        trailing_inset: f64,
    ) -> crate::el::VisibleRows {
        if self.row_count() == 0 {
            return crate::el::VisibleRows::default();
        }
        let vp = f64::from(self.viewport);
        if !vp.is_finite() || vp <= 0.0 {
            return crate::el::VisibleRows::default();
        }
        let lead = if leading_inset.is_finite() { leading_inset.max(0.0) } else { 0.0 };
        let trail = if trailing_inset.is_finite() { trailing_inset.max(0.0) } else { 0.0 };
        if lead + trail >= vp {
            return crate::el::VisibleRows::default();
        }
        let top = self.top;
        // Preserve negative top rubber-band overscroll offsets so `[vis_start, vis_end]` tracks
        // the true visible content window instead of over-reporting clipped trailing rows.
        let scroll = if scroll_offset.is_finite() { scroll_offset } else { 0.0 };
        let end_inset = f64::from(self.viewport_end_inset.max(0.0));
        let raw_list_start = if self.nested || (!self.sole_scroll_child && self.tail > 0.0) {
            if pinned {
                self.extent() + self.tail + end_inset - vp
            } else {
                scroll - top
            }
        } else if pinned {
            scroll.max((top + self.extent() + end_inset - vp).max(0.0)) - top
        } else {
            scroll - top
        };
        let vis_start = raw_list_start + lead;
        let vis_end = raw_list_start + vp - trail;
        if vis_start >= vis_end {
            return crate::el::VisibleRows::default();
        }
        let pad = self.pad_start_f64();
        let ov_start = self.extents.first_ending_after_with_pad(pad, vis_start);
        let ov_end = self.extents.first_starting_at_or_after_with_pad(pad, vis_end).max(ov_start);
        let overlapping = if ov_start < ov_end {
            self.item_range_of_rows(ov_start..ov_end)
        } else {
            0..0
        };
        let full_start = self
            .extents
            .first_starting_at_or_after_with_pad(pad, vis_start - FULLY_VISIBLE_TOLERANCE_PT)
            .max(ov_start);
        let full_end = self
            .extents
            .first_ending_after_with_pad(pad, vis_end + FULLY_VISIBLE_TOLERANCE_PT)
            .min(ov_end);
        let fully_visible = if full_start < full_end {
            self.item_range_of_rows(full_start..full_end)
        } else {
            0..0
        };
        crate::el::VisibleRows { overlapping, fully_visible }
    }

    /// Picks the items to mount for `offset`, clamped to the list's extent. With `budget` (the
    /// keys shown last commit), unpinned lists mount at most [`INDEXED_BUDGET`] of new rows shared
    /// across above and below beyond the viewport while pinned lists mount their full end window; see
    /// [`Self::select_with`] for freshly mounted/restored pinned overscan deferral.
    #[cfg(any(test, feature = "test-helpers"))] pub fn select(&mut self, offset: f64, pinned: bool, budget: Option<&HashSet<RowKey>>) {
        self.select_with(offset, pinned, budget.map_or(SelectBudget::None, SelectBudget::Scroll), true);
    }

    /// Keeps the items mounted now (clamped to the list), sets the anchor for `offset` as
    /// [`select_with`](Self::select_with) does, and re-derives the space before and after them.
    pub fn hold(&mut self, offset: f64, pinned: bool) {
        let max = self.camera_max_offset();
        let offset = if pinned { max } else if self.nested && self.passed { offset } else { offset.min(max) };
        let disable = pinned || self.passed || !self.anchors_at(offset);
        self.anchor_offset = (!disable).then_some(offset);
        self.anchor = if disable { None } else { self.anchor_at(offset) };
        let rows = self.row_count();
        let cur = self.mounted_row_range();
        self.place(cur.start.min(rows)..cur.end.min(rows));
    }

    #[doc(hidden)] pub fn place(&mut self, row_range: Range<usize>) {
        let rows = self.row_count();
        let total = self.prefix(rows) + self.tail_extent();
        let (start, end) = (row_range.start.min(rows), row_range.end.max(row_range.start).min(rows));
        let next_range = self.item_range_of_rows(start..end);
        let next_before = self.prefix(start);
        let next_after = if start < end { (total - self.row_end(end)).max(0.0) } else { (total - next_before).max(0.0) };
        let prev = (self.range.clone(), self.before_f64.to_bits(), self.after_f64.to_bits(), self.layout_origin.to_bits(), self.tail_omitted.to_bits());
        self.range = next_range;
        (self.before_f64, self.after_f64) = (next_before, next_after);
        (self.before, self.after) = (self.before_f64 as f32, self.after_f64 as f32);
        (self.layout_origin, self.tail_omitted) = self.rebase_omissions();
        let next_pinned = if !self.horizontal { self.compute_pinned_headers() } else { PinnedHeaders::EMPTY };
        let pinned_changed = self.pinned_headers != next_pinned;
        self.pinned_headers = next_pinned;
        if pinned_changed || prev != (self.range.clone(), self.before_f64.to_bits(), self.after_f64.to_bits(), self.layout_origin.to_bits(), self.tail_omitted.to_bits()) {
            self.layout_gen = self.layout_gen.wrapping_add(1);
        }
    }

    #[doc(hidden)] pub fn anchor_at(&self, offset: f64) -> Option<(RowKey, f64)> {
        if !self.anchors_at(offset) { return None; }
        let pad = self.pad_start_f64();
        let range = self.visible_range(offset, false);
        range.clone().find(|&i| !self.is_row_no_anchor(i) && self.measured[self.row_of_item(i)].is_some())
            .or_else(|| (!self.known.is_empty()).then(|| range.into_iter().find(|&i| !self.is_row_no_anchor(i) && self.known_height(self.row_of_item(i)).is_some())).flatten())
            .map(|i| (self.keys[i].clone(), pad + self.prefix(self.row_of_item(i))))
            .or_else(|| self.first_visible(offset, |_| true))
    }

    /// `(before_vp, after_vp)` overscan multipliers around the viewport. Explicit
    /// `overscan_override` stays symmetric; otherwise shifts to `(0.25, 1.0)` / `(1.0, 0.25)`
    /// while `|last_scroll_vel| > FAST_SCROLL_VEL_VP * viewport`.
    #[inline]
    pub(super) fn overscan_sides_vp(&self) -> (f32, f32) {
        if let Some((o, _)) = self.overscan_override {
            return (o, o);
        }
        let (vp, vel) = (self.viewport, self.last_scroll_vel);
        if vp.is_finite() && vp > 0.0 && vel.is_finite() {
            let threshold = FAST_SCROLL_VEL_VP * vp;
            if vel > threshold {
                return (FAST_SCROLL_TRAILING, FAST_SCROLL_OVERSCAN);
            }
            if vel < -threshold {
                return (FAST_SCROLL_OVERSCAN, FAST_SCROLL_TRAILING);
            }
        }
        (OVERSCAN, OVERSCAN)
    }

    /// `(lo, hi)` logical point bounds of the overscan window around `offset`.
    #[inline]
    #[doc(hidden)] pub fn overscan_bounds(&self, offset: f64) -> (f64, f64) {
        let vp = f64::from(self.viewport);
        let (before_vp, after_vp) = self.overscan_sides_vp();
        (offset - vp * f64::from(before_vp), offset + vp * (1.0 + f64::from(after_vp)))
    }

    #[inline]
    fn edge_sides_vp(&self) -> (f32, f32) {
        let edge = self.edge_vp();
        if self.overscan_override.is_some() {
            return (edge, edge);
        }
        let (before_vp, after_vp) = self.overscan_sides_vp();
        let clamp = |side: f32| if side < OVERSCAN { edge.min(FAST_SCROLL_TRAILING_EDGE) } else { edge };
        (clamp(before_vp), clamp(after_vp))
    }

    /// Whether an unpinned, indexed list whose active overscan extends past `IDLE_OVERSCAN`
    /// (`0.5` vp) already covers the viewport plus its immediate `IDLE_OVERSCAN` band (clamped to
    /// each side's active overscan) so only the remaining offscreen overscan tail awaits lazy idle
    /// fill. Explicit `overscan_override <= IDLE_OVERSCAN` and pinned lists bypass the idle delay.
    #[doc(hidden)] pub fn idle_overscan_covered(&self, offset: f64, pinned: bool) -> bool {
        #[allow(clippy::neg_cmp_op_on_partial_ord)]
        if self.overscan_override.is_some_and(|(o, _)| !(o > IDLE_OVERSCAN))
            || !self.indexed
            || pinned
            || !self.viewport.is_finite()
            || self.viewport <= 0.0
        {
            return false;
        }
        let rows = self.row_count();
        let logical_rows = self.logical_row_count();
        if rows == 0 {
            return logical_rows == 0;
        }
        if self.viewport_uncovered(offset, false) {
            return false;
        }
        let passed = self.passed || self.passes_at(offset, false);
        let offset = if self.nested && passed { offset } else { offset.min(self.camera_max_offset()) };
        let (pad, vp) = (self.pad_start_f64(), f64::from(self.viewport));
        let (before_vp, after_vp) = self.overscan_sides_vp();
        let lo = offset - vp * f64::from(before_vp.min(IDLE_OVERSCAN));
        let hi = offset + vp * (1.0 + f64::from(after_vp.min(IDLE_OVERSCAN)));
        if rows < logical_rows && hi > pad + self.prefix(rows) {
            return false;
        }
        let want_start = self.extents.first_ending_after_with_pad(pad, lo);
        let want_end = self.extents.first_starting_at_or_after_with_pad(pad, hi);
        let cur = self.mounted_row_range();
        cur.start <= want_start && cur.end >= want_end
    }

    /// The rows within the overscan around `offset`: rows ending at or before its start go,
    /// rows starting before its end stay.
    #[doc(hidden)] pub fn overscan(&self, offset: f64) -> (usize, usize) {
        if self.keep_mounted_up_to != 0 && self.keeps_all_mounted() {
            return (0, self.row_count());
        }
        let pad = self.pad_start_f64();
        let (lo, hi) = self.overscan_bounds(offset);
        let start = self.extents.first_ending_after_with_pad(pad, lo);
        (start, self.extents.first_starting_at_or_after_with_pad(pad, hi))
    }

    /// How much mounted content lies outside the overscan around `offset`: rows that grew since
    /// the window was picked and lay out for nothing.
    #[doc(hidden)] pub fn spare(&self, offset: f64, pinned: bool) -> f32 {
        if pinned || self.keys.is_empty() { return 0.0; }
        let cur = self.mounted_row_range();
        let passed = self.passed || self.passes_at(offset, false);
        let clamped = if self.nested && passed { offset } else { offset.min(self.camera_max_offset()) };
        let (start, end) = self.overscan(clamped);
        let above = self.prefix(start.min(cur.end)) - self.prefix(cur.start.min(start));
        let below = self.row_end(cur.end) - self.row_end(end.max(cur.start).min(cur.end));
        (above.max(0.0) + below.max(0.0)) as f32
    }

    pub fn anchor_delta(&self) -> f64 {
        let Some((key, old)) = &self.anchor else { return 0.0 };
        let Some(i) = self.index_of(key) else { return 0.0 };
        f64::from(self.pad_start()) + self.item_offset(i) - old
    }

    pub fn needs_window(&self, offset: f64, pinned: bool) -> bool {
        let rows = self.row_count();
        if rows == 0 { return false; }
        if self.viewport > 0.0 && self.has_deferred_overscan_fill() {
            return true;
        }
        self.needs_mounted_window(offset, pinned)
    }

    /// Geometric window-edge check over the currently mounted row interval, ignoring any pending
    /// deferred offscreen overscan hydration so `VirtualWindowCertificate` can certify `PoseOnly`
    /// scrolling while the viewport stays inside currently mounted rows.
    pub fn needs_mounted_window(&self, offset: f64, pinned: bool) -> bool {
        let rows = self.row_count();
        let logical_rows = self.logical_row_count();
        if rows == 0 { return logical_rows > 0; }
        let cur = self.mounted_row_range();
        if self.keep_mounted_up_to != 0
            && self.keeps_all_mounted()
            && (cur.start > 0 || cur.end < logical_rows)
        {
            return true;
        }
        if pinned {
            return cur.end != logical_rows || self.passed || self.viewport_uncovered(0.0, true);
        }
        // A shared-viewport list scrolled past its trailing overscan still holding mounted rows
        // (or a pinned header) must request a window pass so those offscreen rows evict cleanly.
        let passed = self.passed || self.passes_at(offset, false);
        let offset = if self.nested && passed { offset } else { offset.min(self.camera_max_offset()) };
        if !self.sole_scroll_child
            && passed
            && (cur.start < cur.end || !self.pinned_headers.is_empty())
        {
            let (want_start, want_end) = self.overscan(offset);
            if want_start >= want_end {
                return true;
            }
        }
        let (pad, vp) = (f64::from(self.pad_start()), f64::from(self.viewport));
        let (before_edge_vp, after_edge_vp) = self.edge_sides_vp();
        let top_edge = vp * f64::from(before_edge_vp);
        let bot_edge = vp * f64::from(after_edge_vp);
        let top = pad + self.row_end(cur.start.min(rows));
        (cur.start > 0 && offset < top + top_edge)
            || (cur.end < logical_rows && offset + vp > pad + self.prefix(cur.end) - bot_edge)
    }

    /// Whether the viewport at `offset` (or the end when `pinned`) reaches an unmounted row,
    /// leaving part of it blank. An edge inside the inter-row gap immediately before `range.start`
    /// or after `range.end - 1` belongs to no row and is covered.
    pub fn viewport_uncovered(&self, offset: f64, pinned: bool) -> bool {
        let rows = self.row_count();
        let logical_rows = self.logical_row_count();
        if rows == 0 { return logical_rows > 0; }
        let cur = self.mounted_row_range();
        let passed = self.passed || self.passes_at(offset, pinned);
        let offset = if pinned { self.camera_max_offset() } else if self.nested && passed { offset } else { offset.min(self.camera_max_offset()) };
        let (pad, vp) = (f64::from(self.pad_start()), f64::from(self.viewport));
        let prev_end = pad + self.row_end(cur.start.min(rows));
        (cur.start > 0 && offset < prev_end)
            || (cur.end < logical_rows && offset + vp > pad + self.prefix(cur.end))
    }

    /// How many rows of the overscan around `offset` are still unmounted: zero when the window
    /// is filled. The fill measures this at its bound to tell a list that is still making
    /// progress from one whose heights keep changing under it. Only the overscan's own rows
    /// count: after a jump the mounted window may lie wholly above or below it, and the rows
    /// between the two are wanted by neither. A pinned list wants the overscan at its end,
    /// extended by [`Self::pinned_window_start`] up to [`Self::pinned_rows`] rows within its
    /// pixel ceiling, as [`select_with`](Self::select_with) mounts them.
    #[doc(hidden)] pub fn unfilled(&self, offset: f64, pinned: bool) -> usize {
        let rows = self.row_count();
        let logical_rows = self.logical_row_count();
        if logical_rows == 0 { return 0; }
        if rows == 0 { return logical_rows; }
        let cur = self.mounted_row_range();
        let (clamped, start, end) = if pinned {
            let clamped = self.camera_max_offset();
            let (start, end) = self.overscan(clamped);
            (clamped, self.pinned_window_start(start, end), end)
        } else {
            let passed = self.passed || self.passes_at(offset, false);
            let clamped = if self.nested && passed { offset } else { offset.min(self.camera_max_offset()) };
            let (start, end) = self.overscan(clamped);
            (clamped, start, end)
        };
        let tail_rows = if rows < logical_rows {
            if self.keep_mounted_up_to != 0 && self.keeps_all_mounted() {
                logical_rows - rows
            } else {
                let tail_lo = self.pad_start_f64() + self.prefix(rows);
                let tail_hi = tail_lo + self.tail_extent().max(0.0);
                let (lo, hi) = self.overscan_bounds(clamped);
                let span_lo = lo.max(tail_lo);
                let span_hi = hi.min(tail_hi);
                if span_hi > span_lo {
                    let gap = f64::from(self.gap.max(0.0));
                    let est = f64::from(self.estimate.max(0.0));
                    let stride = (est + gap).max(1.0);
                    let first_start = tail_lo + gap;
                    let rem = logical_rows - rows;
                    let first = if span_lo < first_start + est {
                        0
                    } else {
                        let f = ((span_lo - first_start - est) / stride).floor() + 1.0;
                        if !f.is_finite() || f >= rem as f64 { rem } else { f as usize }
                    };
                    let last = if span_hi <= first_start {
                        0
                    } else {
                        let l = ((span_hi - first_start) / stride).ceil();
                        if !l.is_finite() || l >= rem as f64 { rem } else { l as usize }
                    };
                    last.saturating_sub(first)
                } else {
                    0
                }
            }
        } else {
            0
        };
        let mounted = cur.end.min(end).saturating_sub(cur.start.max(start));
        end.saturating_sub(start) - mounted + tail_rows
    }

    /// Zero-allocation, `Clone` iterator over mounted item indices in ascending document order,
    /// shared by [`Self::mounted_indices`] and remount `ListPlan::mounted_indices`.
    #[inline]
    #[doc(hidden)] pub fn mounted_indices_of(
        pinned: &PinnedHeaders,
        range: Range<usize>,
        grid_cols: usize,
        col_range: Range<usize>,
    ) -> impl Iterator<Item = usize> + Clone + use<> {
        let windowed = grid_cols > 1
            && pinned.is_empty()
            && !col_range.is_empty()
            && col_range.end <= grid_cols
            && (col_range.start > 0 || col_range.end < grid_cols);
        if windowed {
            let row_start = range.start / grid_cols;
            let row_end = range.end.div_ceil(grid_cols);
            MountedIndices::Grid2d(GridWindowIter::new(
                row_start..row_end,
                col_range,
                grid_cols,
                range.end,
            ))
        } else {
            let range_start = range.start;
            MountedIndices::Linear { pinned: pinned.clone(), pin_pos: 0, range_start, range }
        }
    }

    #[inline]
    fn col_overscan_vp(&self) -> (f32, f32) {
        match self.overscan_override {
            Some((o, e)) => (o.min(MAX_OVERSCAN), e.min(o)),
            None => (COL_OVERSCAN, COL_EDGE),
        }
    }

    #[inline]
    fn col_window_geom(&self, scroll_x: f64, viewport_w: f32) -> Option<(usize, f64, f64, f64, f64, f64)> {
        let cols = self.grid_cols;
        if cols <= 1
            || self.grid_full_rows.is_some()
            || self.sticky_headers.is_some()
            || !self.pinned_headers.is_empty()
            || !viewport_w.is_finite()
            || viewport_w <= 0.0
            || !self.grid_cell_w.is_finite()
            || self.grid_cell_w <= 0.0
            || !self.grid_col_gap.is_finite()
            || self.grid_col_gap < 0.0
        {
            return None;
        }
        let cell_w = f64::from(self.grid_cell_w);
        let gap = f64::from(self.grid_col_gap);
        let stride_x = cell_w + gap;
        let pad_l = if self.pad_left.is_finite() { f64::from(self.pad_left).max(0.0) } else { 0.0 };
        let pad_r = if self.pad_right.is_finite() { f64::from(self.pad_right).max(0.0) } else { 0.0 };
        let total_w = pad_l + cols as f64 * cell_w + (cols - 1) as f64 * gap + pad_r;
        let vp = f64::from(viewport_w);
        let max_x = (total_w - vp).max(0.0);
        let off = if scroll_x.is_finite() { scroll_x.min(max_x) } else { 0.0 };
        Some((cols, cell_w, stride_x, pad_l, vp, off))
    }

    #[inline]
    fn set_col_range_and_pads(&mut self, next: Range<usize>, stride_x: f64) -> bool {
        let (pad_l, pad_r) = if next.start == 0 && next.end == self.grid_cols {
            (0.0_f32, 0.0_f32)
        } else {
            (
                (next.start as f64 * stride_x) as f32,
                (self.grid_cols.saturating_sub(next.end) as f64 * stride_x) as f32,
            )
        };
        let changed = self.col_range != next
            || self.pad_left_grid.to_bits() != pad_l.to_bits()
            || self.pad_right_grid.to_bits() != pad_r.to_bits();
        self.col_range = next;
        self.pad_left_grid = pad_l;
        self.pad_right_grid = pad_r;
        if changed {
            self.layout_gen = self.layout_gen.wrapping_add(1);
        }
        changed
    }

    /// Resets the column window to full width (`0..grid_cols`) with zero extra horizontal padding.
    #[doc(hidden)] pub fn reset_col_window(&mut self) -> bool {
        let next = 0..self.grid_cols;
        let changed = self.col_range != next
            || self.pad_left_grid.to_bits() != 0.0_f32.to_bits()
            || self.pad_right_grid.to_bits() != 0.0_f32.to_bits();
        self.col_range = next;
        self.pad_left_grid = 0.0;
        self.pad_right_grid = 0.0;
        if changed {
            self.layout_gen = self.layout_gen.wrapping_add(1);
        }
        changed
    }

    /// Recomputes `pad_left_grid` and `pad_right_grid` for the current `col_range`.
    #[doc(hidden)] pub fn sync_grid_col_padding(&mut self) {
        let stride_x = if self.grid_cell_w.is_finite() && self.grid_cell_w > 0.0 {
            f64::from(self.grid_cell_w) + f64::from(self.grid_col_gap.max(0.0))
        } else {
            0.0
        };
        let cur = self.col_range.clone();
        self.set_col_range_and_pads(cur, stride_x);
    }

    /// Selects the mounted column range `col_range` and horizontal spacer paddings for a 2D
    /// `virtual_grid` at list-local offset `scroll_x` inside a horizontal viewport/clip of width
    /// `viewport_w`. Falls back to `0..grid_cols` when `grid_full_rows` or `sticky_headers` is
    /// set, `keep_mounted_up_to` applies, or column/viewport widths are non-positive or non-finite.
    #[doc(hidden)] pub fn select_cols(&mut self, scroll_x: f64, viewport_w: f32) -> bool {
        if (self.keep_mounted_up_to != 0 && self.keeps_all_mounted()) || self.grid_cols <= 1 {
            return self.reset_col_window();
        }
        let Some((cols, cell_w, stride_x, pad_l, vp, off)) = self.col_window_geom(scroll_x, viewport_w) else {
            return self.reset_col_window();
        };
        let (ov_vp, _) = self.col_overscan_vp();
        let ov = vp * f64::from(ov_vp.max(0.0));
        let lo = off - ov;
        let hi = off + vp + ov;
        let mut start = if lo < pad_l + cell_w {
            0
        } else {
            (((lo - pad_l - cell_w) / stride_x).floor() as usize).saturating_add(1).min(cols)
        };
        while start > 0 && pad_l + (start - 1) as f64 * stride_x + cell_w > lo {
            start -= 1;
        }
        while start < cols && pad_l + start as f64 * stride_x + cell_w <= lo {
            start += 1;
        }
        let mut end = if hi <= pad_l {
            0
        } else {
            (((hi - pad_l) / stride_x).ceil() as usize).min(cols)
        };
        while end < cols && pad_l + end as f64 * stride_x < hi {
            end += 1;
        }
        while end > start && pad_l + (end - 1) as f64 * stride_x >= hi {
            end -= 1;
        }
        if start >= end {
            let c = start.min(cols - 1);
            start = c;
            end = c + 1;
        }
        self.set_col_range_and_pads(start..end, stride_x)
    }

    /// Whether horizontal scrolling/resizing at `scroll_x` inside `viewport_w` reached the
    /// horizontal overscan edge of `col_range` (or must expand back to full columns under
    /// `keep_mounted_up_to`).
    #[doc(hidden)] pub fn needs_col_window(&self, scroll_x: f64, viewport_w: f32) -> bool {
        if self.grid_cols <= 1 || self.keys.is_empty() {
            return false;
        }
        if self.keep_mounted_up_to != 0 && self.keeps_all_mounted() {
            return self.is_col_windowed();
        }
        if !self.is_col_windowed() {
            return false;
        }
        let Some((cols, cell_w, stride_x, pad_l, vp, off)) = self.col_window_geom(scroll_x, viewport_w) else {
            return false;
        };
        let (_, edge_vp) = self.col_overscan_vp();
        let edge = vp * f64::from(edge_vp.max(0.0));
        let (c0, c1) = (self.col_range.start, self.col_range.end);
        (c0 > 0 && off < pad_l + (c0 - 1) as f64 * stride_x + cell_w + edge)
            || (c1 < cols && off + vp > pad_l + c1 as f64 * stride_x - edge)
    }

    /// Whether `scroll_x .. scroll_x + viewport_w` reaches an unmounted column outside `col_range`.
    #[doc(hidden)] pub fn col_window_uncovered(&self, scroll_x: f64, viewport_w: f32) -> bool {
        if !self.is_col_windowed() || self.keys.is_empty() {
            return false;
        }
        let Some((cols, cell_w, stride_x, pad_l, vp, off)) = self.col_window_geom(scroll_x, viewport_w) else {
            return false;
        };
        let (c0, c1) = (self.col_range.start, self.col_range.end);
        (c0 > 0 && off < pad_l + (c0 - 1) as f64 * stride_x + cell_w)
            || (c1 < cols && off + vp > pad_l + c1 as f64 * stride_x)
    }
}

#[derive(Clone, Copy, Debug)]
struct GridWindowIter {
    row: usize,
    row_end: usize,
    col: usize,
    col_start: usize,
    col_end: usize,
    grid_cols: usize,
    item_end: usize,
}

impl GridWindowIter {
    #[inline]
    fn new(row_range: Range<usize>, col_range: Range<usize>, grid_cols: usize, item_end: usize) -> Self {
        let (row, row_end) = if row_range.start < row_range.end && col_range.start < col_range.end && grid_cols > 0 {
            (row_range.start, row_range.end)
        } else {
            (0, 0)
        };
        Self { row, row_end, col: col_range.start, col_start: col_range.start, col_end: col_range.end, grid_cols, item_end }
    }

    #[inline]
    fn remaining(&self) -> usize {
        if self.row >= self.row_end {
            return 0;
        }
        let eff_end = self.row_end.min(self.item_end.div_ceil(self.grid_cols));
        if self.row >= eff_end {
            return 0;
        }
        let cols_per_row = self.col_end - self.col_start;
        let mut total = (eff_end - self.row).saturating_mul(cols_per_row) - (self.col - self.col_start);
        let last_row = eff_end - 1;
        let last_len = self.item_end.saturating_sub(last_row.saturating_mul(self.grid_cols));
        let clipped_start = if self.row == last_row { self.col } else { self.col_start };
        if last_len < self.col_end {
            total = total.saturating_sub(self.col_end - last_len.max(clipped_start));
        }
        total
    }
}

impl Iterator for GridWindowIter {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        if self.row >= self.row_end {
            return None;
        }
        let idx = self.row.saturating_mul(self.grid_cols).saturating_add(self.col);
        if idx >= self.item_end {
            self.row = self.row_end;
            return None;
        }
        self.col += 1;
        if self.col >= self.col_end {
            self.col = self.col_start;
            self.row += 1;
        }
        Some(idx)
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.remaining();
        (rem, Some(rem))
    }
}

impl ExactSizeIterator for GridWindowIter {}

#[derive(Clone, Debug)]
enum MountedIndices {
    Linear {
        pinned: PinnedHeaders,
        pin_pos: usize,
        range_start: usize,
        range: Range<usize>,
    },
    Grid2d(GridWindowIter),
}

impl Iterator for MountedIndices {
    type Item = usize;

    #[inline]
    fn next(&mut self) -> Option<usize> {
        match self {
            Self::Linear { pinned, pin_pos, range_start, range } => {
                let slice = pinned.as_slice();
                if let Some(&h) = slice.get(*pin_pos)
                    && h < *range_start
                {
                    *pin_pos += 1;
                    return Some(h);
                }
                if let Some(i) = range.next() {
                    return Some(i);
                }
                while let Some(&h) = slice.get(*pin_pos) {
                    *pin_pos += 1;
                    if h >= range.end {
                        return Some(h);
                    }
                }
                None
            }
            Self::Grid2d(iter) => iter.next(),
        }
    }

    #[inline]
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            Self::Linear { pinned, pin_pos, range_start, range } => {
                let extra = pinned.as_slice()[*pin_pos..]
                    .iter()
                    .filter(|&&h| h < *range_start || h >= range.end)
                    .count();
                let rem = extra + range.len();
                (rem, Some(rem))
            }
            Self::Grid2d(iter) => iter.size_hint(),
        }
    }
}

impl ExactSizeIterator for MountedIndices {}
