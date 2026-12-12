//! Applied-window membership, row-selection budgeting and parking cleanup.
use super::*;

/// Incremental fill phase for deferred offscreen overscan rows on pinned and unpinned lists.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum OverscanFill {
    #[default]
    Settled,
    /// Offscreen overscan rows outside `range` still need incremental fill commits.
    Deferred,
    /// The latest fill batch reached the pre-layout `(full_start, full_end)`; if layout measures
    /// any row shorter than estimated so another row now fits in the target window, re-arm
    /// [`Self::Deferred`] in [`VirtualList::commit_mounted`].
    Verifying { offset_bits: u64, pinned: bool },
}

/// Row-mounting budget policy for [`VirtualList::select_with`].
#[derive(Clone, Copy)]
pub(crate) enum SelectBudget<'a> {
    /// Mount the full target window (overscan plus any pixel-capped pinned-row floor).
    None,
    /// Unpinned scroll budget: pace proactive offscreen overscan refill to
    /// `INDEXED_PACED_BUDGET` per side while the viewport is already covered, and burst up to
    /// `INDEXED_BUDGET` per side whenever the viewport reaches unmounted rows; pinned lists stay
    /// unbudgeted on normal non-deferred commits.
    Scroll(&'a HashSet<String>),
    /// Freshly mounted, restored, or replaced bottom-pinned settle pass: mount 100% of visible
    /// rows plus `PINNED_FIRST_GUARD` above and mark [`OverscanFill::Deferred`] if any rows remain.
    PinnedFirst(&'a HashSet<String>),
    /// Freshly mounted, restored, or replaced unpinned pass (including instant/unprompted opens
    /// and early fresh-window retries) on anchored lists: mount 100% of visible rows plus
    /// `PINNED_FIRST_GUARD` around the viewport on Frame 0 and mark [`OverscanFill::Deferred`] so
    /// offscreen overscan hydrates progressively via `virtual_fill`.
    UnpinnedFirst(&'a HashSet<String>),
    /// Incremental bottom-pinned overscan fill: mount 100% of visible rows plus up to
    /// `INDEXED_BUDGET` (at least one unmounted row) above per frame while keeping
    /// [`OverscanFill::Deferred`] until `start == full_start`.
    PinnedFill(&'a HashSet<String>),
}

impl<'a> SelectBudget<'a> {
    /// Chooses the budgeting policy for a `window()` pass during layout measurement.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn for_window(
        indexed: bool,
        spreads: bool,
        budgets_fresh_retry: bool,
        rescaled: bool,
        pinned: bool,
        no_anchor: bool,
        lands: bool,
        committing: bool,
        force_all: bool,
        fresh_window: bool,
        deferred_overscan_fill: bool,
        shown: &'a HashSet<String>,
    ) -> Self {
        if !indexed || rescaled || force_all {
            return Self::None;
        }
        if (spreads || budgets_fresh_retry) && committing && fresh_window {
            if pinned && lands {
                return Self::PinnedFirst(shown);
            }
            if !pinned && !no_anchor {
                return Self::UnpinnedFirst(shown);
            }
        }
        if !spreads {
            Self::None
        } else if pinned && committing && deferred_overscan_fill {
            Self::PinnedFill(shown)
        } else if !pinned && committing && deferred_overscan_fill {
            Self::Scroll(shown)
        } else if !lands {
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
    pub(crate) fn has_deferred_overscan_fill(&self) -> bool {
        match self.overscan_fill {
            OverscanFill::Deferred => true,
            OverscanFill::Verifying { offset_bits, pinned } => {
                let offset = if pinned {
                    self.max_offset()
                } else {
                    f64::from_bits(offset_bits)
                };
                self.viewport > 0.0 && self.unfilled(offset, pinned) > 0
            }
            OverscanFill::Settled => false,
        }
    }

    #[inline]
    pub(crate) fn overscan_fill(&self) -> OverscanFill {
        self.overscan_fill
    }

    #[inline]
    pub(crate) fn set_overscan_fill(&mut self, fill: OverscanFill) {
        self.overscan_fill = fill;
    }

    /// Monotonic counter incremented whenever row keys change, append, splice, or park.
    #[inline]
    pub(crate) fn keys_gen(&self) -> u64 {
        self.keys_gen
    }

    /// Monotonic counter incremented whenever mounted window bounds, padding, viewport, top,
    /// cross-axis width, overscan policy, or sticky-header configuration changes.
    #[inline]
    pub(crate) fn layout_gen(&self) -> u64 {
        self.layout_gen
    }

    /// Monotonic counter incremented whenever row extents, gap, or default estimate change.
    #[inline]
    pub(crate) fn extents_gen(&self) -> u64 {
        self.extents.extents_gen()
    }

    /// Inter-row main-axis gap in logical points.
    #[inline]
    pub(crate) fn gap_pt(&self) -> f32 {
        self.gap
    }

    /// Extends a bottom-pinned list's `full_start` upward toward `full_end.saturating_sub(floor)`
    /// only while the mounted span `start..full_end` stays within
    /// `(viewport * (1.0 + overscan_vp())).max(PINNED_FLOOR_MIN_PX)`.
    ///
    /// Compact rows (up to 37.5 pt stride including gap) retain the full 32-row floor, whereas
    /// tall rows stop once the pixel ceiling is reached instead of forcing 32 off-screen rows mounted.
    pub(super) fn pinned_window_start(&self, full_start: usize, full_end: usize) -> usize {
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
    pub(crate) fn select_with(&mut self, offset: f64, pinned: bool, budget: SelectBudget<'_>, committing: bool) {
        let max = self.max_offset();
        let offset = if pinned { max } else { offset.min(max) };
        let (pad, gap, vp, est) = (self.pad_start_f64(), f64::from(self.gap), f64::from(self.viewport), f64::from(self.estimate));
        let (mut full_start, full_end) = self.overscan(offset);
        if pinned {
            full_start = self.pinned_window_start(full_start, full_end);
        }
        let (mut start, mut end) = match budget {
            SelectBudget::Scroll(shown) if !pinned => {
                let rows = self.row_count();
                let cur = self.mounted_row_range();
                let first = self.extents.first_ending_after_with_pad(pad, offset).max(full_start);
                let last = self.extents.first_starting_at_or_after_with_pad(pad, offset + vp).max(first);
                let uncovered = self.viewport_uncovered(offset, false)
                    || (first..last).any(|r| {
                        let first_k = self.first_item_of_row(r);
                        first_k < self.keys.len() && !shown.contains(self.keys[first_k].as_str())
                    });
                let buffer_floor = vp * f64::from((self.overscan_vp() * 0.5).min(1.0));
                let low_buffer = (full_start < cur.start
                    && (offset - (pad + self.row_end(cur.start.min(rows)))) < buffer_floor)
                    || (cur.end < full_end
                        && ((pad + self.prefix(cur.end.min(rows))) - (offset + vp)) < buffer_floor);
                let cap = if uncovered || low_buffer { INDEXED_BUDGET } else { INDEXED_PACED_BUDGET };
                let budget_px = vp * f64::from(cap.min(self.overscan_vp()));
                self.select_budgeted(offset, full_start, full_end, pad, gap, vp, est, shown, budget_px)
            }
            SelectBudget::PinnedFirst(shown) if pinned => {
                self.select_viewport_first(offset, full_start, full_end, pad, gap, vp, est, shown)
            }
            SelectBudget::UnpinnedFirst(shown) if !pinned => {
                self.select_viewport_first(offset, full_start, full_end, pad, gap, vp, est, shown)
            }
            SelectBudget::PinnedFill(shown) if pinned => {
                let budget_px = if vp > 0.0 && self.overscan_vp() > 0.0 {
                    (vp * f64::from(INDEXED_BUDGET.min(self.overscan_vp()))).max(PINNED_FILL_MIN_BUDGET_PX)
                } else {
                    0.0
                };
                self.select_budgeted(offset, full_start, full_end, pad, gap, vp, est, shown, budget_px)
            }
            _ => (full_start, full_end),
        };
        // Rows drawn in the viewport stay while motion still shows them where layout has moved
        // them out (rows below a fold gliding open), within an overscan of the window.
        let (mut lo, mut hi) = (start, end);
        let overscan_px = vp * f64::from(self.overscan_vp());
        for i in self.drawn.iter().filter_map(|k| self.index_of(k)) {
            if self.is_sticky_header(i) { continue; }
            let r = self.row_of_item(i);
            if r < start && self.prefix(start) - self.prefix(r) <= overscan_px { lo = lo.min(r); }
            if r >= end && self.row_end(r + 1) - self.row_end(end) <= overscan_px { hi = hi.max(r + 1); }
        }
        (start, end) = (lo, hi);
        // A row still at its estimate grows or shrinks once measured; anchoring to it would move
        // the measured rows below, such as the reader's row under a page that just landed.
        let disable = pinned || self.passed || self.no_anchor;
        self.anchor_offset = (!disable).then_some(offset);
        self.anchor = if disable { None } else { self.anchor_at(offset) };
        end = end.max(start);
        if committing {
            let in_fill = pinned
                || matches!(budget, SelectBudget::UnpinnedFirst(_))
                || (matches!(budget, SelectBudget::Scroll(_))
                    && self.overscan_fill != OverscanFill::Settled);
            let has_more = start > full_start || end < full_end;
            let can_expand = start > 0 || (!pinned && end < self.row_count());
            self.overscan_fill = if in_fill && has_more {
                OverscanFill::Deferred
            } else if can_expand
                && (matches!(
                    budget,
                    SelectBudget::PinnedFirst(_)
                        | SelectBudget::PinnedFill(_)
                        | SelectBudget::UnpinnedFirst(_)
                ) || (matches!(budget, SelectBudget::Scroll(_))
                    && self.overscan_fill != OverscanFill::Settled))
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
        full_start: usize,
        full_end: usize,
        pad: f64,
        gap: f64,
        vp: f64,
        est: f64,
        shown: &HashSet<String>,
    ) -> (usize, usize) {
        let first = self.extents.first_ending_after_with_pad(pad, offset).max(full_start);
        let last = self.extents.first_starting_at_or_after_with_pad(pad, offset + vp).max(first);
        let any_visible = !shown.is_empty()
            && (first..last).any(|r| {
                let first_k = self.first_item_of_row(r);
                first_k < self.keys.len() && shown.contains(self.keys[first_k].as_str())
            });
        if any_visible {
            (full_start, full_end)
        } else {
            let budget_px = vp * f64::from(PINNED_FIRST_GUARD.min(self.overscan_vp()));
            self.select_budgeted(offset, full_start, full_end, pad, gap, vp, est, shown, budget_px)
        }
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
        shown: &HashSet<String>,
        budget: f64,
    ) -> (usize, usize) {
        let row_mounted = |r: usize| {
            let first_k = self.first_item_of_row(r);
            first_k < self.keys.len() && shown.contains(self.keys[first_k].as_str())
        };
        // The viewport's own rows always mount; the overscan takes new rows up to `budget`.
        let first = self.extents.first_ending_after_with_pad(pad, offset).max(start);
        let last = self.extents.first_starting_at_or_after_with_pad(pad, offset + vp).max(first);
        // Checking `spent >= budget` before adding `step` (and `spent + step > budget` once one
        // unmounted row has been mounted) guarantees >= 1 unmounted row of forward progress per
        // frame whenever `budget > 0.0`, while stopping before a trailing tall row blows past
        // the frame budget after an earlier row already spent most of it.
        let mut spent = 0.0_f64;
        let mut mounted_new = false;
        let mut from = first;
        while from > start {
            let r = from - 1;
            if !row_mounted(r) {
                let step = self.extents.extent_of(r).unwrap_or(est) + gap;
                if budget <= 0.0 || spent >= budget || (mounted_new && spent + step > budget) {
                    break;
                }
                spent += step;
                mounted_new = true;
            }
            from = r;
        }
        let mut spent = 0.0_f64;
        let mut mounted_new = false;
        let mut to = last.min(end);
        while to < end {
            if !row_mounted(to) {
                let step = self.extents.extent_of(to).unwrap_or(est) + gap;
                if budget <= 0.0 || spent >= budget || (mounted_new && spent + step > budget) {
                    break;
                }
                spent += step;
                mounted_new = true;
            }
            to += 1;
        }
        (from, to.max(from))
    }

    /// Records the applied window, keeping the keys and table allocation for rows that stay.
    /// Compare by key, not by range: a reorder or replacement can keep the same indices.
    pub(crate) fn commit_mounted(&mut self) {
        let mut shown = std::mem::take(&mut self.shown);
        shown.retain(|key| self.index_of(key).is_some_and(|i| self.is_mounted(i)));
        let capacity = (self.range.len().saturating_add(1).saturating_mul(4)).max(64);
        if shown.capacity() > capacity { shown.shrink_to(capacity); }
        for i in self.mounted_indices() {
            let key = self.keys[i].as_str();
            if !shown.contains(key) { shown.insert(key.to_owned()); }
        }
        self.shown = shown;
        let next_mounted = self.indexed.then(|| Mounted::of(self));
        let geom = (
            norm_f32_bits(self.viewport),
            norm_f32_bits(self.top),
            norm_f32_bits(self.pad_top),
            norm_f32_bits(self.pad_bottom),
        );
        if self.mounted != next_mounted || self.last_committed_geom != Some(geom) {
            self.layout_gen = self.layout_gen.wrapping_add(1);
            self.last_committed_geom = Some(geom);
        }
        self.mounted = next_mounted;
        if let OverscanFill::Verifying { offset_bits, pinned } = self.overscan_fill {
            let check_offset = if pinned {
                self.max_offset()
            } else {
                f64::from_bits(offset_bits)
            };
            self.overscan_fill = if self.viewport > 0.0 && self.unfilled(check_offset, pinned) > 0 {
                OverscanFill::Deferred
            } else {
                OverscanFill::Settled
            };
        }
        self.heights_cache.commit_restored();
    }

    /// Scrubs all live-mount, closure, element, `Pixels` and scroll-anchor references before
    /// parking this table in `RecentVirtuals`, keeping only reusable `keys`, `places`,
    /// `measured`, `known`, `estimates`, `extents`, `row_no_anchor`, `born` and
    /// `heights_cache`.
    pub(crate) fn prepare_for_park(&mut self) {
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
        self.set_pos = None;
        self.row_labels = None;
        self.eager_set_items = None;
        self.shown.clear();
        self.drawn.clear();
        self.focused_row = None;
        self.selection = Default::default();
        self.selected_row = None;
        self.reveal_selected = None;
        self.viewport = 0.0;
        self.top = 0.0;
        self.tail = 0.0;
        self.passed = false;
        self.sticky_headers = None;
        self.pinned_header = None;
        self.visible_inset = (0.0, 0.0);
        self.anchor = None;
        self.anchor_offset = None;
        self.clear_reported_visible();
        self.mounted = None;
        self.overscan_fill = OverscanFill::Settled;
        self.keys_gen = self.keys_gen.wrapping_add(1);
        self.layout_gen = self.layout_gen.wrapping_add(1);
        self.last_committed_geom = None;
        self.row_reads = Default::default();
        self.heights_cache.drop_reconcile_callbacks();
        self.heights_cache.commit_restored();
    }

    /// Estimates heap bytes owned by this [`VirtualList`] from actual table capacities, cached
    /// key string bytes (`O(1)` per row key), extent B-tree nodes, and offscreen selection pins,
    /// omitting shared `Rc<[usize]>` sticky headers already accounted elsewhere.
    pub(crate) fn estimated_bytes(&self) -> usize {
        let entering = self.entering.iter().fold(
            self.entering.capacity().saturating_mul(size_of::<String>() + 1),
            |acc, s| acc.saturating_add(s.capacity()),
        );
        let shown = self.shown.iter().fold(
            self.shown.capacity().saturating_mul(size_of::<String>() + 1),
            |acc, s| acc.saturating_add(s.capacity()),
        );
        let drawn = self.drawn.iter().fold(
            self.drawn.capacity().saturating_mul(size_of::<String>()),
            |acc, s| acc.saturating_add(s.capacity()),
        );
        let strings = [
            self.scroll_path.capacity(),
            self.focused_row.as_ref().map_or(0, String::capacity),
            self.selected_row.as_ref().map_or(0, String::capacity),
            self.reveal_selected.as_ref().map_or(0, String::capacity),
            self.anchor.as_ref().map_or(0, |(k, _)| k.capacity()),
        ]
        .into_iter()
        .fold(0usize, usize::saturating_add);
        let sticky = self
            .sticky_headers
            .as_ref()
            .filter(|h| Rc::strong_count(h) == 1)
            .map_or(0, |h| h.len().saturating_mul(size_of::<usize>()));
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
        ]
        .into_iter()
        .fold(0usize, usize::saturating_add)
    }
}
