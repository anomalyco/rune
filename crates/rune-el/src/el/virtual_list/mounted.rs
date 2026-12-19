//! Applied-window membership, row-selection budgeting and parking cleanup.
use super::*;

/// Maximum unmounted rows in a target overscan window that an indexed virtual list mounts in
/// one pass so [`OverscanFill::Settled`] unlocks `VirtualWindowCertificate` (`PoseOnly`) on
/// the remount frame instead of deferring offscreen overscan across multiple follow-up commits.
#[doc(hidden)] pub const MAX_INSTANT_POSE_ROWS: usize = 12;
/// Maximum unmounted offscreen extent (in viewports) allowed by the single-pass
/// [`MAX_INSTANT_POSE_ROWS`] bypass so a few tall rows still fill incrementally.
const MAX_INSTANT_POSE_SPAN_VP: f64 = 0.75;

/// Incremental fill phase for deferred offscreen overscan rows on pinned and unpinned lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum OverscanFill {
    #[default]
    Settled,
    /// Offscreen overscan rows outside `range` still need incremental fill commits.
    Deferred { pinned: bool },
    /// The latest fill batch reached the pre-layout `(full_start, full_end)`; if layout measures
    /// any row shorter than estimated so another row now fits in the target window, re-arm
    /// [`Self::Deferred`] in [`VirtualList::commit_mounted`].
    Verifying { offset_bits: u64, pinned: bool },
}

/// Row-mounting budget policy for [`VirtualList::select_with`].
#[derive(Clone, Copy)]
#[doc(hidden)] pub enum SelectBudget<'a> {
    /// Mount the full target window (overscan plus any pixel-capped pinned-row floor).
    None,
    /// Unpinned scroll budget: pace proactive offscreen overscan refill to `INDEXED_PACED_BUDGET`
    /// shared across above and below while settled with ample buffer, and burst up to
    /// `INDEXED_BUDGET.max(overscan_vp / 6.0)` combined whenever the viewport is uncovered,
    /// buffer falls below the floor, or an active [`OverscanFill`] run is still completing;
    /// pinned lists stay unbudgeted on normal non-deferred commits.
    Scroll(&'a HashSet<RowKey>),
    /// Freshly mounted, restored, or replaced bottom-pinned pass (including `!lands` tab switches
    /// and early fresh-window retries): mount 100% of visible rows plus `PINNED_FIRST_GUARD` above
    /// and mark [`OverscanFill::Deferred`] if any rows remain.
    PinnedFirst(&'a HashSet<RowKey>),
    /// Freshly mounted, restored, or replaced unpinned pass (including instant/unprompted opens
    /// and early fresh-window retries) on anchored lists: mount 100% of visible rows plus
    /// `PINNED_FIRST_GUARD` around the viewport on Frame 0 and mark [`OverscanFill::Deferred`] so
    /// offscreen overscan hydrates progressively via `virtual_fill`.
    UnpinnedFirst(&'a HashSet<RowKey>),
    /// Incremental bottom-pinned overscan fill: mount 100% of visible rows plus up to
    /// `INDEXED_BUDGET` (at least one unmounted row) above per frame while keeping
    /// [`OverscanFill::Deferred`] until `start == full_start`.
    PinnedFill(&'a HashSet<RowKey>),
    /// Stationary non-fresh `VirtualFill::Lazy` overscan promotion: keep already-visible rows
    /// mounted without expanding offscreen guard rows until scrolling starts.
    LazyStationary(&'a HashSet<RowKey>),
    /// Per-list instant programmatic scroll remount: mount the full target overscan in one pass
    /// when unmounted rows fit [`MAX_INSTANT_POSE_ROWS`] and `MAX_INSTANT_POSE_SPAN_VP`,
    /// settling immediately when heights are exact or entering [`OverscanFill::Verifying`].
    InstantPose(&'a HashSet<RowKey>),
}

impl<'a> SelectBudget<'a> {
    /// Chooses the budgeting policy for a `window()` pass during layout measurement.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    #[doc(hidden)] pub fn for_window(
        indexed: bool,
        spreads: bool,
        budgets_fresh_retry: bool,
        rescaled: bool,
        relayout_resize: bool,
        pinned: bool,
        no_anchor: bool,
        lands: bool,
        committing: bool,
        force_all: bool,
        fresh_window: bool,
        deferred_overscan_fill: bool,
        fill_mode: VirtualFill,
        shown: &'a HashSet<RowKey>,
    ) -> Self {
        if !indexed || rescaled || force_all || fill_mode == VirtualFill::Eager {
            return Self::None;
        }
        if (spreads || budgets_fresh_retry) && committing && fresh_window {
            if pinned {
                return Self::PinnedFirst(shown);
            }
            if !no_anchor || fill_mode == VirtualFill::Lazy {
                return Self::UnpinnedFirst(shown);
            }
        }
        if fill_mode == VirtualFill::Lazy && !pinned && committing && (spreads || budgets_fresh_retry) {
            return if deferred_overscan_fill || !lands {
                Self::Scroll(shown)
            } else {
                Self::LazyStationary(shown)
            };
        }
        if !spreads || (!fresh_window && relayout_resize) {
            Self::None
        } else if pinned && committing && deferred_overscan_fill {
            Self::PinnedFill(shown)
        } else if (!pinned && committing && deferred_overscan_fill) || !lands {
            Self::Scroll(shown)
        } else {
            Self::None
        }
    }
}

impl VirtualList {
    /// Whether this list still has deferred offscreen overscan rows (including a final fill batch
    /// whose measured rows shrank below their pre-layout estimates).
    #[inline]
    #[doc(hidden)] pub fn has_deferred_overscan_fill(&self) -> bool {
        match self.overscan_fill {
            OverscanFill::Deferred { .. } => true,
            OverscanFill::Verifying { offset_bits, pinned } => {
                let offset = if pinned {
                    self.camera_max_offset()
                } else {
                    f64::from_bits(offset_bits)
                };
                self.viewport > 0.0 && self.unfilled(offset, pinned) > 0
            }
            OverscanFill::Settled => false,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn overscan_fill(&self) -> OverscanFill {
        self.overscan_fill
    }

    #[inline]
    #[doc(hidden)] pub fn set_overscan_fill(&mut self, fill: OverscanFill) {
        self.overscan_fill = fill;
    }

    #[inline]
    #[doc(hidden)] pub fn set_instant_pose_fill(&mut self, enable: bool) {
        self.instant_pose_fill = enable;
    }

    #[inline]
    #[doc(hidden)] pub fn take_instant_pose_fill(&mut self) -> bool {
        std::mem::replace(&mut self.instant_pose_fill, false)
    }

    /// Whether every row in `start..end` has an exact pre-layout height (`known_height` or
    /// previously measured), guaranteeing layout cannot shrink a row and expose new overscan rows.
    #[inline]
    fn exact_heights_in(&self, start: usize, end: usize) -> bool {
        (start..end).all(|r| {
            self.known_height(r).is_some()
                || self.measured.get(r).is_some_and(|m| m.is_some())
        })
    }

    #[inline]
    fn row_shown(&self, r: usize, shown: &HashSet<RowKey>) -> bool {
        let first_k = self.first_windowed_item_of_row(r);
        first_k < self.keys.len() && shown.contains(self.keys[first_k].as_str())
    }

    /// Whether `full_start..full_end` has at most [`MAX_INSTANT_POSE_ROWS`] unmounted rows and at
    /// most `MAX_INSTANT_POSE_SPAN_VP` viewports of unmounted offscreen extent.
    #[inline]
    fn fits_instant_pose_window(&self, offset: f64, full_start: usize, full_end: usize, is_mounted: impl Fn(usize) -> bool) -> bool {
        let vp = f64::from(self.viewport);
        if !vp.is_finite() || vp <= 0.0 || !offset.is_finite() { return false; }
        if full_start >= full_end { return true; }
        let (pad, gap, est, max_span) = (self.pad_start_f64(), self.extents.gap(), self.extents.default_extent(), vp * MAX_INSTANT_POSE_SPAN_VP);
        let first = self.extents.first_ending_after_with_pad(pad, offset).max(full_start);
        let last = self.extents.first_starting_at_or_after_with_pad(pad, offset + vp).max(first);
        let (mut unmounted, mut offscreen_span) = (0usize, 0.0_f64);
        for r in full_start..full_end {
            if is_mounted(r) { continue; }
            unmounted += 1;
            if unmounted > MAX_INSTANT_POSE_ROWS { return false; }
            if !(first..last).contains(&r) {
                offscreen_span += self.extents.extent_of(r).unwrap_or(est) + gap;
                #[allow(clippy::neg_cmp_op_on_partial_ord)]
                if !(offscreen_span <= max_span) { return false; }
            }
        }
        true
    }

    /// Whether this indexed, unpinned list can fill its full target overscan at `offset` in one
    /// remount pass within [`MAX_INSTANT_POSE_ROWS`] and `MAX_INSTANT_POSE_SPAN_VP`.
    #[inline]
    #[doc(hidden)] pub fn fits_instant_pose_overscan(&self, offset: f64, pinned: bool) -> bool {
        if !self.indexed || pinned || !self.viewport.is_finite() || self.viewport <= 0.0 || !offset.is_finite() || self.keys.is_empty() {
            return false;
        }
        let unfilled = self.unfilled(offset, false);
        if unfilled == 0 { return true; }
        if unfilled > MAX_INSTANT_POSE_ROWS { return false; }
        let passed = self.passed || self.passes_at(offset, false);
        let offset = if self.nested && passed { offset } else { offset.min(self.camera_max_offset()) };
        let (full_start, full_end) = self.overscan(offset);
        let cur = self.mounted_row_range();
        self.fits_instant_pose_window(offset, full_start, full_end, |r| cur.contains(&r))
    }

    /// Monotonic counter incremented whenever row keys change, append, splice, or park.
    #[inline]
    #[doc(hidden)] pub fn keys_gen(&self) -> u64 {
        self.keys_gen
    }

    /// Monotonic counter incremented whenever mounted window bounds, padding, viewport, top,
    /// cross-axis width, overscan policy, or sticky-header configuration changes.
    #[inline]
    #[doc(hidden)] pub fn layout_gen(&self) -> u64 {
        self.layout_gen
    }

    /// Monotonic counter incremented whenever row extents, gap, or default estimate change.
    #[inline]
    #[doc(hidden)] pub fn extents_gen(&self) -> u64 {
        self.extents.extents_gen()
    }

    /// Extends a bottom-pinned list's `full_start` upward toward `full_end.saturating_sub(floor)`
    /// only while the mounted span `start..full_end` stays within
    /// `(viewport * (1.0 + overscan_vp())).max(PINNED_FLOOR_MIN_PX)`.
    ///
    /// Compact rows (up to 37.5 pt stride including gap) retain the full 32-row floor, whereas
    /// tall rows stop once the pixel ceiling is reached instead of forcing 32 off-screen rows mounted.
    #[doc(hidden)] pub fn pinned_window_start(&self, full_start: usize, full_end: usize) -> usize {
        let floor = self.pinned_rows();
        if floor == 0 || full_start == 0 {
            return full_start;
        }
        let min_start = full_end.saturating_sub(floor);
        if full_start <= min_start {
            return full_start;
        }
        let vp = f64::from(self.viewport);
        let gap = f64::from(self.gap);
        let est = f64::from(self.estimate);
        let max_px = (vp * (1.0 + f64::from(self.overscan_vp()))).max(PINNED_FLOOR_MIN_PX);
        let mut start = full_start;
        let mut mounted_px = if start < full_end {
            (self.row_end(full_end) - self.prefix(start)).max(0.0)
        } else {
            0.0
        };
        while start > min_start {
            let r = start - 1;
            let row_px = self.extents.extent_of(r).unwrap_or(est);
            let step = row_px + if start < full_end { gap } else { 0.0 };
            if mounted_px + step > max_px {
                break;
            }
            mounted_px += step;
            start = r;
        }
        start
    }

    /// Picks the items to mount for `offset` using `budget`. Updates `overscan_fill` only when
    /// `committing` is true so non-committing probes (`content_height`) cannot swallow a pending
    /// pinned overscan fill.
    #[doc(hidden)] pub fn select_with(&mut self, offset: f64, pinned: bool, budget: SelectBudget<'_>, committing: bool) {
        let max = self.camera_max_offset();
        let offset = if pinned { max } else if self.nested && self.passed { offset } else { offset.min(max) };
        if self.keep_mounted_up_to != 0 && self.keeps_all_mounted() {
            let disable = pinned || self.passed || !self.anchors_at(offset);
            self.anchor_offset = (!disable).then_some(offset);
            self.anchor = if disable { None } else { self.anchor_at(offset) };
            if committing {
                self.overscan_fill = OverscanFill::Settled;
            }
            self.place(0..self.row_count());
            return;
        }
        let (pad, gap, vp, est) = (self.pad_start_f64(), f64::from(self.gap), f64::from(self.viewport), f64::from(self.estimate));
        let (mut full_start, full_end) = self.overscan(offset);
        if pinned {
            full_start = self.pinned_window_start(full_start, full_end);
        }
        let continuing_fill = self.overscan_fill != OverscanFill::Settled;
        let mut scroll_fill = false;
        let mut verify_pose_fill = false;
        let mut instant_unpinned_first = false;
        let overscan_vp = self.overscan_vp();
        // Scale deferred fill budget past `INDEXED_BUDGET` for large configured overscans (up to
        // `MAX_OVERSCAN = 8.0` vp) so hydration finishes well inside `FILL_FRAMES = 12` even with
        // row-height rounding slack, while keeping default `<= 3.0` vp at `0.5` vp/frame.
        let fill_cap = INDEXED_BUDGET.max(overscan_vp / 6.0);
        let (mut start, mut end) = match budget {
            SelectBudget::Scroll(shown) if !pinned => {
                let rows = self.row_count();
                let cur = self.mounted_row_range();
                let first = self.extents.first_ending_after_with_pad(pad, offset).max(full_start);
                let last = self.extents.first_starting_at_or_after_with_pad(pad, offset + vp).max(first);
                let uncovered = self.viewport_uncovered(offset, false) || (first..last).any(|r| !self.row_shown(r, shown));
                let buffer_floor = vp * f64::from((self.edge_vp() * 0.5).min(1.0));
                let low_buffer = buffer_floor > 0.0
                    && ((full_start < cur.start
                        && (offset - (pad + self.row_end(cur.start.min(rows)))) < buffer_floor)
                        || (cur.end < full_end
                            && ((pad + self.prefix(cur.end.min(rows))) - (offset + vp)) < buffer_floor));
                let burst = uncovered || low_buffer;
                let cap = if burst || continuing_fill { fill_cap } else { INDEXED_PACED_BUDGET };
                let exact_stride_pose_fit = self.indexed
                    && self.fill_mode != VirtualFill::Lazy
                    && (!self.known.is_empty() || self.grid_cols > 0)
                    && self.fits_instant_pose_window(offset, full_start, full_end, |r| self.row_shown(r, shown));
                let picked = if cap >= overscan_vp || exact_stride_pose_fit {
                    scroll_fill = false;
                    if exact_stride_pose_fit && !self.exact_heights_in(full_start, full_end) {
                        verify_pose_fill = true;
                    }
                    (full_start, full_end)
                } else {
                    scroll_fill = burst;
                    let budget_px = vp * f64::from(cap);
                    self.select_budgeted(offset, full_start, full_end, pad, gap, vp, est, shown, budget_px)
                };
                self.expand_for_undershoot(offset, false, pad, gap, vp, est, picked)
            }
            SelectBudget::InstantPose(shown) if !pinned => {
                if self.fits_instant_pose_window(offset, full_start, full_end, |r| self.row_shown(r, shown)) {
                    scroll_fill = false;
                    verify_pose_fill = !self.exact_heights_in(full_start, full_end);
                    (full_start, full_end)
                } else {
                    scroll_fill = true;
                    let budget_px = vp * f64::from(fill_cap);
                    let picked = self.select_budgeted(offset, full_start, full_end, pad, gap, vp, est, shown, budget_px);
                    self.expand_for_undershoot(offset, false, pad, gap, vp, est, picked)
                }
            }
            SelectBudget::PinnedFirst(shown) if pinned => {
                self.select_viewport_first(offset, true, full_start, full_end, pad, gap, vp, est, shown, false)
            }
            SelectBudget::UnpinnedFirst(shown) if !pinned => {
                let exact = self.exact_heights_in(full_start, full_end);
                if self.fill_mode != VirtualFill::Lazy
                    && full_end.saturating_sub(full_start) <= MAX_INSTANT_POSE_ROWS
                    && (exact || self.grid_cols > 0)
                    && self.fits_instant_pose_window(offset, full_start, full_end, |_| false)
                {
                    instant_unpinned_first = true;
                    verify_pose_fill = !exact;
                    (full_start, full_end)
                } else {
                    self.select_viewport_first(offset, false, full_start, full_end, pad, gap, vp, est, shown, false)
                }
            }
            SelectBudget::LazyStationary(shown) if !pinned => {
                self.select_viewport_first(offset, false, full_start, full_end, pad, gap, vp, est, shown, true)
            }
            SelectBudget::PinnedFill(shown) if pinned => {
                if self.pinned_rows() == 0 && fill_cap >= overscan_vp {
                    (full_start, full_end)
                } else {
                    let budget_px = if vp > 0.0 && overscan_vp > 0.0 {
                        (vp * f64::from(fill_cap.min(overscan_vp))).max(PINNED_FILL_MIN_BUDGET_PX)
                    } else {
                        0.0
                    };
                    self.select_budgeted(offset, full_start, full_end, pad, gap, vp, est, shown, budget_px)
                }
            }
            _ => {
                if self.mounted.is_none() || self.fill_mode == VirtualFill::Eager {
                    self.expand_for_undershoot(offset, pinned, pad, gap, vp, est, (full_start, full_end))
                } else {
                    (full_start, full_end)
                }
            }
        };
        // Rows drawn in the viewport stay while motion still shows them where layout has moved
        // them out (rows below a fold gliding open), within an overscan of the window.
        let (mut lo, mut hi) = (start, end);
        let overscan_px = vp * f64::from(self.overscan_vp());
        if start < end {
            for i in self.drawn.iter().filter_map(|k| self.index_of(k)) {
                if self.is_sticky_header(i) { continue; }
                let r = self.row_of_item(i);
                if r < start && self.prefix(start) - self.prefix(r) <= overscan_px { lo = lo.min(r); }
                if r >= end && self.row_end(r + 1) - self.row_end(end) <= overscan_px { hi = hi.max(r + 1); }
            }
        }
        (start, end) = (lo, hi);
        // A row still at its estimate grows or shrinks once measured; anchoring to it would move
        // the measured rows below, such as the reader's row under a page that just landed.
        let disable = pinned || self.passed || !self.anchors_at(offset);
        self.anchor_offset = (!disable).then_some(offset);
        self.anchor = if disable { None } else { self.anchor_at(offset) };
        end = end.max(start);
        if committing {
            let scroll_filling = matches!(budget, SelectBudget::Scroll(_) | SelectBudget::InstantPose(_))
                && (continuing_fill || scroll_fill);
            let unpinned_first_deferred =
                matches!(budget, SelectBudget::UnpinnedFirst(_) | SelectBudget::LazyStationary(_)) && !instant_unpinned_first;
            let in_fill = pinned || unpinned_first_deferred || scroll_filling;
            let has_more = start > full_start || end < full_end;
            let can_expand = start < end && (start > 0 || (!pinned && end < self.logical_row_count()));
            self.overscan_fill = if in_fill && has_more {
                OverscanFill::Deferred { pinned }
            } else if can_expand
                && (matches!(
                    budget,
                    SelectBudget::PinnedFirst(_) | SelectBudget::PinnedFill(_)
                ) || unpinned_first_deferred
                    || scroll_filling
                    || verify_pose_fill)
            {
                OverscanFill::Verifying {
                    offset_bits: offset.to_bits(),
                    pinned,
                }
            } else {
                OverscanFill::Settled
            };
        }
        self.place(start..end);
    }

    #[allow(clippy::too_many_arguments)]
    fn select_viewport_first(
        &self,
        offset: f64,
        pinned: bool,
        full_start: usize,
        full_end: usize,
        pad: f64,
        gap: f64,
        vp: f64,
        est: f64,
        shown: &HashSet<RowKey>,
        stationary_lazy: bool,
    ) -> (usize, usize) {
        let first = self.extents.first_ending_after_with_pad(pad, offset).max(full_start);
        let last = self.extents.first_starting_at_or_after_with_pad(pad, offset + vp).max(first);
        let any_visible = !shown.is_empty() && (first..last).any(|r| self.row_shown(r, shown));
        if any_visible && self.fill_mode != VirtualFill::Lazy {
            (full_start, full_end)
        } else {
            let budget_px = if any_visible && stationary_lazy {
                0.0
            } else {
                vp * f64::from(PINNED_FIRST_GUARD.min(self.overscan_vp()))
            };
            let picked = self.select_budgeted(offset, full_start, full_end, pad, gap, vp, est, shown, budget_px);
            self.expand_for_undershoot(offset, pinned, pad, gap, vp, est, picked)
        }
    }

    /// When a retry pass sees already-measured rows inside the viewport whose average height
    /// undershoots `est`, `self.extents` still prices unmeasured rows at `est`, causing narrow
    /// retries that can overflow `Pass::Forced`. Project the remaining uncovered viewport using
    /// the measured average stride so fresh mounts converge in 2–3 passes.
    #[allow(clippy::too_many_arguments)]
    fn expand_for_undershoot(
        &self,
        offset: f64,
        pinned: bool,
        pad: f64,
        gap: f64,
        vp: f64,
        est: f64,
        (mut from, mut to): (usize, usize),
    ) -> (usize, usize) {
        let rows = self.row_count();
        if rows == 0 || vp <= 0.0 || est <= 0.0 {
            return (from, to);
        }
        let vis_start = self.extents.first_ending_after_with_pad(pad, offset).min(rows);
        let vis_end = self.extents.first_starting_at_or_after_with_pad(pad, offset + vp).max(vis_start).min(rows);
        let mut measured_count = 0usize;
        let mut measured_sum = 0.0_f64;
        let mut covered_vp = 0.0_f64;
        let mut first_measured: Option<usize> = None;
        let mut last_measured: Option<usize> = None;
        for r in vis_start..vis_end {
            let a = (pad + self.prefix(r)).max(offset);
            let b = (pad + self.prefix(r + 1)).min(offset + vp);
            let overlap = (b - a).max(0.0);
            if let Some(h) = self.measured.get(r).and_then(|m| m.to_option()) {
                measured_count += 1;
                measured_sum += f64::from(h);
                covered_vp += overlap;
                first_measured.get_or_insert(r);
                last_measured = Some(r);
            } else if self.known_height(r).is_some() {
                covered_vp += overlap;
            }
        }
        if measured_count == 0 {
            return (from, to);
        }
        let avg_measured = measured_sum / measured_count as f64;
        let remaining_vp = (vp - covered_vp).max(0.0);
        if remaining_vp > 0.5 && avg_measured < est {
            let avg_stride = (avg_measured + gap).max(4.0);
            let safety = if self.overscan_vp() > 0.0 { 2 } else { 0 };
            let need = ((remaining_vp / avg_stride).ceil() as usize + safety).min(256);
            let (Some(first_m), Some(last_m)) = (first_measured, last_measured) else {
                return (from, to);
            };
            if pinned {
                from = from.min(first_m.saturating_sub(need));
            } else {
                let next_to = (last_m + 1).saturating_add(need).min(rows);
                to = to.max(next_to);
                if to == rows && first_m > 0 {
                    let added_below = to.saturating_sub(last_m + 1);
                    let rem_above = need.saturating_sub(added_below);
                    if rem_above > 0 {
                        from = from.min(first_m.saturating_sub(rem_above));
                    }
                }
            }
        }
        // For VirtualFill::Eager, also project remaining offscreen overscan using measured row
        // heights so overestimated lists converge to their target window in ~2 passes instead of
        // creeping row-by-row into the measurement retry ceiling.
        if self.fill_mode == VirtualFill::Eager && self.overscan_vp() > 0.0 {
            let overscan_px = vp * f64::from(self.overscan_vp());
            let mut win_first_m = first_measured;
            let mut win_last_m = last_measured;
            let mut win_count = 0usize;
            let mut win_sum = 0.0_f64;
            for r in from.min(rows)..to.min(rows) {
                if let Some(h) = self.measured.get(r).and_then(|m| m.to_option()) {
                    win_count += 1;
                    win_sum += f64::from(h);
                    win_first_m = Some(win_first_m.map_or(r, |x| x.min(r)));
                    win_last_m = Some(win_last_m.map_or(r, |x| x.max(r)));
                }
            }
            let eager_avg = if win_count > 0 { win_sum / win_count as f64 } else { avg_measured };
            if eager_avg < est {
                let eager_stride = (eager_avg + gap).max(4.0);
                if let Some(first_m) = win_first_m
                    && first_m > 0
                {
                    let target_lo = (offset - overscan_px).max(pad);
                    let rem_above = (pad + self.prefix(first_m) - target_lo).max(0.0);
                    if rem_above > 0.5 {
                        let need = ((rem_above / eager_stride).ceil() as usize + 1).min(256);
                        from = from.min(first_m.saturating_sub(need));
                    }
                }
                if !pinned
                    && let Some(last_m) = win_last_m
                    && last_m + 1 < rows
                {
                    let target_hi = offset + vp + overscan_px;
                    let rem_below = (target_hi - (pad + self.row_end(last_m + 1))).max(0.0);
                    if rem_below > 0.5 {
                        let need = ((rem_below / eager_stride).ceil() as usize + 1).min(256);
                        to = to.max((last_m + 1).saturating_add(need).min(rows));
                    }
                }
            }
        }
        (from, to.max(from))
    }

    #[allow(clippy::too_many_arguments)]
    fn select_budgeted(
        &self,
        offset: f64,
        start: usize,
        end: usize,
        pad: f64,
        gap: f64,
        vp: f64,
        est: f64,
        shown: &HashSet<RowKey>,
        budget: f64,
    ) -> (usize, usize) {
        // The viewport's own rows always mount; above and below overscan share one `budget`,
        // expanding the leading scroll direction first. Checking `spent >= budget` before adding
        // `step` (and `spent + step > budget` once one row is mounted) guarantees >= 1 unmounted
        // row overall whenever `budget > 0.0` while keeping combined overscan within `budget`.
        let first = self.extents.first_ending_after_with_pad(pad, offset).max(start);
        let last = self.extents.first_starting_at_or_after_with_pad(pad, offset + vp).max(first);
        let (mut spent, mut mounted_new) = (0.0_f64, false);
        let mut take = |r: usize| -> bool {
            if self.row_shown(r, shown) { return true; }
            let step = self.extents.extent_of(r).unwrap_or(est) + gap;
            if budget <= 0.0 || spent >= budget || (mounted_new && spent + step > budget) {
                return false;
            }
            spent += step;
            mounted_new = true;
            true
        };
        let (mut from, mut to) = (first, last.min(end));
        let order = if self.last_scroll_vel > 0.0 { [true, false] } else { [false, true] };
        for below in order {
            if below {
                while to < end && take(to) { to += 1; }
            } else {
                while from > start && take(from - 1) { from -= 1; }
            }
        }
        (from, to.max(from))
    }

    /// Records the applied window, keeping the keys and table allocation for rows that stay.
    /// Compare by key, not by range: a reorder or replacement can keep the same indices.
    #[doc(hidden)] pub fn commit_mounted(&mut self) {
        let mut shown = std::mem::take(&mut self.shown);
        shown.retain(|key| self.index_of(key).is_some_and(|i| self.is_mounted(i)));
        let capacity = (self.mounted_item_count().saturating_add(1).saturating_mul(4)).max(64);
        if shown.capacity() > capacity { shown.shrink_to(capacity); }
        for i in self.mounted_indices() {
            let key = &self.keys[i];
            if !shown.contains(key) { shown.insert(key.clone()); }
        }
        self.shown = shown;
        let next_mounted = self.indexed.then(|| Mounted::of(self));
        let geom = (
            norm_f32_bits(self.viewport),
            norm_f64_bits(self.top),
            norm_f64_bits(self.tail),
            norm_f32_bits(self.viewport_end_inset),
            norm_f32_bits(self.pad_top),
            norm_f32_bits(self.pad_bottom),
        );
        if self.mounted != next_mounted || self.last_committed_geom != Some(geom) {
            self.layout_gen = self.layout_gen.wrapping_add(1);
            self.last_committed_geom = Some(geom);
        }
        self.mounted = next_mounted;
        if self.viewport.is_finite() && self.viewport > 0.0 {
            self.last_measured_viewport = self.viewport;
        }
        if let OverscanFill::Verifying { offset_bits, pinned } = self.overscan_fill {
            let check_offset = if pinned {
                self.camera_max_offset()
            } else {
                f64::from_bits(offset_bits)
            };
            self.overscan_fill = if self.viewport > 0.0 && self.unfilled(check_offset, pinned) > 0 {
                OverscanFill::Deferred { pinned }
            } else {
                OverscanFill::Settled
            };
        }
        self.heights_cache.commit_restored();
    }

    /// Scrubs all live-mount, closure, element, `Pixels` and scroll-anchor references before
    /// parking this table in `RecentVirtuals`, keeping only reusable `keys`, `places`,
    /// `measured`, `known`, `estimates`, `extents`, `row_no_anchor`, `born`,
    /// `last_measured_viewport` and `heights_cache`.
    #[doc(hidden)] pub fn prepare_for_park(&mut self) {
        self.keys_fresh = false;
        self.held = false;
        self.entering.clear();
        self.range = 0..0;
        self.before = 0.0;
        self.after = 0.0;
        self.before_f64 = 0.0;
        self.after_f64 = 0.0;
        self.sole_scroll_child = false;
        self.layout_origin = 0.0;
        self.tail_omitted = 0.0;
        self.grid_measured_width = None;
        self.grid_full_rows = None;
        self.grid_row_map.clear();
        self.grid_avail_w = 0.0;
        self.col_range = 0..0;
        (self.pad_left_grid, self.pad_right_grid, self.grid_viewport_w, self.grid_left) = (0.0, 0.0, 0.0, 0.0);
        self.grid_scroll_x_path = None;
        self.grid_col_window_ok = false;
        self.set_pos = None;
        self.row_labels = None;
        self.eager_set_items = None;
        self.shown.clear();
        self.drawn.clear();
        self.focused_row = None;
        self.selection = Default::default();
        self.selected_row = None;
        self.reveal_selected = None;
        if self.viewport.is_finite() && self.viewport > 0.0 {
            self.last_measured_viewport = self.viewport;
        }
        self.viewport = 0.0;
        self.viewport_end_inset = 0.0;
        self.top = 0.0;
        self.tail = 0.0;
        self.passed = false;
        self.sticky_headers = None;
        self.sticky_index = None;
        self.pinned_headers.clear();
        self.visible_inset = (0.0, 0.0);
        self.anchor = None;
        self.anchor_offset = None;
        self.clear_reported_visible();
        self.mounted = None;
        self.last_scroll_vel = 0.0;
        self.overscan_fill = OverscanFill::Settled;
        self.instant_pose_fill = false;
        self.keys_gen = self.keys_gen.wrapping_add(1);
        self.layout_gen = self.layout_gen.wrapping_add(1);
        self.last_committed_geom = None;
        self.row_reads = Default::default();
        self.rest();
        self.heights_cache.drop_reconcile_callbacks();
        self.heights_cache.commit_restored();
    }

    /// Estimates heap bytes owned by this [`VirtualList`] from actual table capacities, cached
    /// key string bytes (`O(1)` per row key), extent B-tree nodes, and offscreen selection pins,
    /// omitting shared `Rc<[usize]>` sticky headers already accounted elsewhere.
    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize {
        // Deduplicate spilled `Rc<str>` keys shared with `self.keys` (already counted in
        // `self.places.keys_heap_bytes()`) or across auxiliary sets/fields.
        let mut extra_seen: Option<HashSet<usize>> = None;
        let mut aux_key_heap = |k: &RowKey| -> usize {
            let Some(addr) = k.spilled_addr() else {
                return 0;
            };
            if self.index_of(k).is_some_and(|i| k.ptr_eq(&self.keys[i])) {
                return 0;
            }
            if extra_seen.get_or_insert_with(HashSet::default).insert(addr) {
                k.heap_bytes()
            } else {
                0
            }
        };
        let entering = self.entering.iter().fold(
            self.entering.capacity().saturating_mul(size_of::<RowKey>() + 1),
            |acc, k| acc.saturating_add(aux_key_heap(k)),
        );
        let shown = self.shown.iter().fold(
            self.shown.capacity().saturating_mul(size_of::<RowKey>() + 1),
            |acc, k| acc.saturating_add(aux_key_heap(k)),
        );
        let drawn = self.drawn.iter().fold(
            self.drawn.capacity().saturating_mul(size_of::<RowKey>()),
            |acc, k| acc.saturating_add(aux_key_heap(k)),
        );
        let strings = [
            self.scroll_path.capacity(),
            self.grid_scroll_x_path.as_ref().map_or(0, |s| s.len()),
            self.focused_row.as_ref().map_or(0, &mut aux_key_heap),
            self.selected_row.as_ref().map_or(0, &mut aux_key_heap),
            self.reveal_selected.as_ref().map_or(0, &mut aux_key_heap),
            self.anchor.as_ref().map_or(0, |(k, _)| aux_key_heap(k)),
        ]
        .into_iter()
        .fold(0usize, usize::saturating_add);
        let sticky = self
            .sticky_headers
            .as_ref()
            .filter(|h| Rc::strong_count(h) == 1)
            .map_or(0, |h| h.len().saturating_mul(size_of::<(usize, u8)>()))
            .saturating_add(
                self.sticky_index
                    .as_ref()
                    .filter(|m| Rc::strong_count(m) == 1)
                    .map_or(0, |m| m.heap_bytes()),
            )
            .saturating_add(self.pinned_headers.heap_bytes());
        let full_rows = self
            .grid_full_rows
            .as_ref()
            .filter(|f| Rc::strong_count(f) == 1)
            .map_or(0, |f| f.len().saturating_mul(size_of::<GridFullRow>()));
        [
            self.keys.capacity().saturating_mul(size_of::<RowKey>()),
            self.places.keys_heap_bytes(),
            self.places.estimated_bytes(),
            self.measured.capacity().saturating_mul(size_of::<OptExtent>()),
            self.known.capacity().saturating_mul(size_of::<OptExtent>()),
            self.estimates.capacity().saturating_mul(size_of::<OptExtent>()),
            self.row_no_anchor.capacity().saturating_mul(size_of::<bool>()),
            self.born.capacity().saturating_mul(size_of::<u64>()),
            self.extents.estimated_bytes(),
            entering,
            shown,
            drawn,
            strings,
            sticky,
            full_rows,
            self.grid_row_map.estimated_bytes(),
            self.selection.estimated_bytes(),
            self.splice_scratch.estimated_bytes(),
            self.grid_style_cache.estimated_bytes(),
            self.heights_cache.heap_bytes(),
            crate::memo::reads_heap_bytes(&self.row_reads),
        ]
        .into_iter()
        .fold(0usize, usize::saturating_add)
    }
}
