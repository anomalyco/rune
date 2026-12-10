//! Virtual row bookkeeping. Only geometry outside the mounted window is estimated.

use std::ops::Range;
use std::rc::Rc;

#[cfg(test)]
use crate::El;
use crate::runtime::HashSet;

mod anchor;
mod append;
mod axis;
mod estimates;
mod extent_index;
mod heights;
mod mounted;
mod places;
mod reconcile;
pub use anchor::ScrollAnchor;
pub(crate) use axis::{VirtualAxis, VirtualGridSpec, child_bounds, child_bounds_x, gap_x, gap_y, grid_gaps, height_bound, resolve_horizontal, width_bound};
pub(crate) use extent_index::RowExtentIndex;
pub(crate) use heights::{KnownHeightsKey, VirtualParkEnv, norm_f32_bits};
pub(crate) use reconcile::{ExactNeed, SyncContext};
use places::Places;

/// Logical offset / spacer threshold (points, `2^17`) beyond which non-nested vertical
/// growth-row virtual lists rebase Taffy padding to window-local coordinates and cancel wide
/// `f64` scroll origins before casting paint/hit coordinates to `f32`.
pub(crate) const VIRTUAL_REBASE_THRESHOLD: f64 = 131_072.0;

#[derive(Debug, Default)]
pub(crate) struct VirtualList {
    /// Row keys in order; replace them with [`VirtualList::set_keys`].
    pub keys: Vec<String>,
    places: Places,
    /// Each row's measured height, once it has been laid out, in `keys` order.
    measured: Vec<Option<f32>>,
    /// Each row's app-supplied known height (`El::virtual_row_heights`), in `keys` order; stays
    /// empty (zero allocations) when no known heights are supplied.
    known: Vec<Option<f32>>,
    /// Unmeasured-only per-row estimates (`El::virtual_row_estimates`), in `keys` order; stays
    /// empty (zero allocations) when no unmeasured estimates are stored.
    estimates: Vec<Option<f32>>,
    heights_cache: heights::HeightsCache,
    /// Rows excluded from scroll anchoring (`El::no_scroll_anchor`), in `keys` order; stays empty
    /// (zero allocations) until a row opts out.
    row_no_anchor: Vec<bool>,
    /// The commit each row in `keys` first appeared in.
    born: Vec<u64>,
    /// `keys` changed since the frame began ([`VirtualList::frame_begins`]).
    keys_fresh: bool,
    /// The last change to `keys` kept a row the reader could see.
    held: bool,
    /// Rows mounted with their insertion transition and not yet drawn; the runtime lands the
    /// ones that drew nothing (`runtime/unseen_presence.rs`).
    pub entering: HashSet<String>,
    /// Chunked order-statistic B-tree storing per-row extents and exact `f64` cumulative sums.
    extents: RowExtentIndex,
    pub range: Range<usize>,
    pub before: f32,
    pub after: f32,
    pub(crate) before_f64: f64,
    pub(crate) after_f64: f64,
    /// True only when this list is the direct sole in-flow child of a non-reversed vertical
    /// scroll viewport (no sibling/footer elements, no second list, no enclosing wrapper).
    pub(crate) sole_scroll_child: bool,
    /// Leading extent omitted from Taffy `pad_top` when rebased (`0.0` below threshold, else `before_f64`).
    pub(crate) layout_origin: f64,
    /// Trailing extent omitted from Taffy `pad_bottom` when rebased (`0.0` below threshold, else `after_f64`).
    pub(crate) tail_omitted: f64,
    estimate: f32,
    /// Rows are built by index (`El::virtual_rows`, `El::virtual_cols`, `El::virtual_grid`),
    /// so a commit costs only the items it mounts.
    pub indexed: bool,
    /// True when this list windows horizontally along X (`El::virtual_cols` or horizontal `.virtualize`).
    pub horizontal: bool,
    /// Non-zero when this list is a 2D wrapped virtual grid (`El::virtual_grid`): columns per row.
    pub grid_cols: usize,
    /// Grid column width in points (`El::virtual_grid`).
    pub grid_cell_w: f32,
    /// Grid horizontal column gap in points (`El::virtual_grid`).
    pub grid_col_gap: f32,
    /// Fixed column count override (`El::virtual_grid_cols`).
    pub grid_fixed_cols: Option<usize>,
    /// Actual laid-out container width recorded by `measure_virtuals` when a grid retry is needed.
    pub grid_measured_width: Option<f32>,
    /// Opt-in `(overscan, edge)` in viewports (`El::virtual_overscan`), already clamped;
    /// `None` keeps `OVERSCAN` and `INDEXED_EDGE` (or `EAGER_EDGE` for `virtualize`).
    overscan_override: Option<(f32, f32)>,
    /// App-supplied accessibility set position callback (`El::virtual_row_set_pos`), invoked
    /// only for mounted rows during a11y passes.
    pub(crate) set_pos: Option<crate::el::virtual_rows::RowSetPos>,
    /// Ordered-set item counts across all eager `El::virtualize` children (when `set_pos` is
    /// unset), computed before offscreen rows are culled.
    pub(crate) eager_set_items: Option<crate::el::virtual_rows::EagerSetItems>,
    /// The rows the last applied commit mounted. Every measurement of a commit compares with
    /// these, not with the pass before it.
    pub shown: HashSet<String>,
    /// The rows drawn inside the viewport on the last frame (`Runtime::note_drawn_rows`).
    pub drawn: Vec<String>,
    /// The row holding the focused element, kept while that row is scrolled out.
    pub focused_row: Option<String>,
    /// Offscreen row state for text selection: the rows its anchor and focus pin, their texts
    /// and their row source, plus the kept rows a stored list builds from.
    pub selection: crate::runtime::selectable::virtual_selection::PinnedSelection,
    /// The selected row on the last commit of an `El::reveal_selected(true)` stack.
    pub selected_row: Option<String>,
    pub reveal_selected: Option<String>,
    pub scroll_path: String,
    pub viewport: f32,
    pub top: f32,
    /// The list lies in a row of another virtual list with the same scroll viewport (an open
    /// section of a long list, itself long): it windows against that viewport where the row
    /// places it ([`VirtualList::top`]), and only that viewport, not this list, is pinned to its
    /// end ([`VirtualList::locate`]).
    pub nested: bool,
    /// How far the viewport's content runs on under a nested list, as last laid out: where its
    /// window stands while the viewport is pinned to its end.
    pub tail: f32,
    /// A nested list wholly above the viewport's top holds no reader, so it anchors nothing:
    /// its rows changing height move the rows under it, which the list around it anchors.
    passed: bool,
    pub pad_top: f32,
    pub pad_bottom: f32,
    pub pad_left: f32,
    pub pad_right: f32,
    /// Sorted, deduplicated row indices of sticky section headers (`El::virtual_sticky_headers`).
    pub sticky_headers: Option<Rc<[usize]>>,
    /// The out-of-window sticky header row mounted alongside `range` (always `< range.start`),
    /// if any.
    pub pinned_header: Option<usize>,
    gap: f32,
    /// `El::no_scroll_anchor` on the virtual list or its scroll viewport: disables anchoring.
    pub no_anchor: bool,
    pub anchor: Option<(String, f64)>,
    pub(crate) anchor_offset: Option<f64>,
    /// The `El::virtual_rows_version` that `keys` came with.
    pub keys_version: Option<u64>,
    /// The visible row range last sent to `El::on_visible_rows`.
    pub reported_visible: Option<Range<usize>>,
    /// What the last applied commit mounted, for a memo holding this list to keep its nodes.
    pub mounted: Option<Mounted>,
    /// What the last pass that built the rows read building them.
    pub row_reads: crate::memo::Reads,
    /// Debug-only: this list took the `virtual_rows_append_only` fast path since its last full
    /// rekey, so newly mounted old rows check their key against `RowSource::key`.
    #[cfg(debug_assertions)]
    pub append_only_fast: bool,
    /// Debug-only: call site of `El::virtual_rows_append_only`.
    #[cfg(debug_assertions)]
    pub append_source: Option<&'static std::panic::Location<'static>>,
}

/// The rows a virtual list mounted and the padding standing in for the rest.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Mounted {
    range: Range<usize>,
    pinned_header: Option<usize>,
    pinned_top: Option<f64>,
    before: f64,
    after: f64,
    layout_origin: f64,
    tail_omitted: f64,
    pad_start: f32,
    pad_end: f32,
    horizontal: bool,
    grid_cols: usize,
}

impl Mounted {
    pub(crate) fn of(v: &VirtualList) -> Self {
        Mounted {
            range: v.range.clone(),
            pinned_header: v.pinned_header,
            pinned_top: v.pinned_header.map(|h| f64::from(v.pad_top) + v.prefix(h)),
            before: v.before_f64,
            after: v.after_f64,
            layout_origin: v.layout_origin,
            tail_omitted: v.tail_omitted,
            pad_start: v.pad_start(),
            pad_end: v.pad_end(),
            horizontal: v.horizontal,
            grid_cols: v.grid_cols,
        }
    }
}


/// How far ahead a virtual list keeps rows mounted by default, in viewports either side.
const OVERSCAN: f32 = 2.0;
/// Maximum opt-in overscan (`El::virtual_overscan`), in viewports either side.
pub(crate) const MAX_OVERSCAN: f32 = 8.0;
/// An index-built list moves its window once the viewport comes this close to its edge.
const INDEXED_EDGE: f32 = 1.75;
/// An eager `El::virtualize` list moves its window once the viewport comes this close to its edge.
const EAGER_EDGE: f32 = 0.5;
/// How much of an index-built list's overscan, in viewports per side, may be new in one commit.
/// Rows past it mount over the next frames, so a jump or a prepended page doesn't shape it all
/// in one frame.
const INDEXED_BUDGET: f32 = 0.5;
/// Initial offscreen overscan guard above the viewport (in viewports) on a freshly mounted or
/// restored bottom-pinned indexed list; remaining overscan fills on subsequent frames.
const PINNED_FIRST_GUARD: f32 = 0.05;
/// The fewest rows a list pinned to its end keeps mounted above the end when `El::virtual_overscan` is unset.
const PINNED_ROWS: usize = 32;

/// Clamps `(overscan, edge)` for `El::virtual_overscan`: returns `None` when either argument is
/// non-finite, clamps `overscan` to `0.0..=MAX_OVERSCAN`, and keeps `edge` strictly below
/// `overscan` when `overscan > 0.0` (or `0.0` when `overscan == 0.0`) so `needs_window` cannot
/// oscillate on consecutive frames.
pub(crate) fn clamp_virtual_overscan(overscan: f32, edge: f32) -> Option<(f32, f32)> {
    if !overscan.is_finite() || !edge.is_finite() {
        return None;
    }
    let overscan = if overscan <= 0.0 { 0.0 } else { overscan.min(MAX_OVERSCAN) };
    let edge = if overscan == 0.0 {
        0.0
    } else {
        let max_edge = (overscan - 0.05).min(overscan * 0.95).max(0.0);
        if edge <= 0.0 { 0.0 } else { edge.min(max_edge) }
    };
    Some((overscan, edge))
}

impl VirtualList {
    pub fn height(&self, key: &str) -> f32 {
        self.index_of(key).map_or(self.estimate, |i| self.item_extent(i))
    }

    pub fn index_of(&self, key: &str) -> Option<usize> {
        self.places.get(&self.keys, key)
    }

    /// Whether row `i`, mounting in `commit`, skips its insertion transition. A row scrolled into
    /// view, or pulled into the window by a change that kept the reader's view, was there all
    /// along, so it does. One new to the rows enters as an insertion, and so does one that a
    /// view-replacing change this frame (`replaced_view`, such as a filter) mounts: the rows it
    /// replaces leave with their exits. Rows mounting with their transition are noted in
    /// `entering`, and the runtime lands the ones that drew out of view, so only what shows fades.
    pub fn mounts_quietly(&mut self, i: usize, commit: u64) -> bool {
        let quiet = self.born[i] < commit && !(self.replaced_view() && !self.shown.contains(&self.keys[i]));
        if !quiet { self.entering.insert(self.keys[i].clone()); }
        quiet
    }

    /// The rows changed this frame and none the reader could see stayed (a filter): the rows
    /// that leave hold no place, so what comes in shows where they stood.
    pub fn replaced_view(&self) -> bool {
        self.keys_fresh && !self.held
    }

    /// A new frame: what changed the keys before it has been drawn. Within a frame a scroll the
    /// change asks for (`Tx::scroll_into_view`) commits again, and the rows it brings in are
    /// still the change's.
    pub fn frame_begins(&mut self) {
        self.keys_fresh = false;
    }

    /// Whether the rows are exactly `keys`, in order.
    pub fn same_keys<'a>(&self, keys: impl ExactSizeIterator<Item = Option<&'a str>>) -> bool {
        keys.len() == self.keys.len() && keys.zip(&self.keys).all(|(a, b)| a == Some(b.as_str()))
    }

    /// Replaces the rows. Keys that stay keep their measured height and birth; new ones are born
    /// at `commit`. Returns the first row visible at `offset` (when given) that stays, with its
    /// top before the change, to anchor the reader to: none when no row in view stays.
    #[cfg(test)]
    pub fn set_keys(&mut self, keys: Vec<String>, commit: u64, offset: Option<f64>) -> Option<(String, f64)> {
        let (anchor, renamed) = self.set_keys_deduping(keys, commit, offset, false);
        assert!(renamed.is_empty(), "virtual row keys must be unique");
        anchor
    }

    /// Replaces the rows while deduplicating repeated keys in place (`key#dup1`, `key#dup2`, ...)
    /// and building `Places` in a single pass. Skips empty-list probes on initial load, tracks
    /// order equality and reorder membership inline, and bounds anchor lookup to the viewport.
    #[allow(clippy::type_complexity)]
    pub(crate) fn set_keys_deduping(
        &mut self,
        mut keys: Vec<String>,
        commit: u64,
        offset: Option<f64>,
        skip_anchor_on_reorder: bool,
    ) -> (Option<(String, f64)>, Vec<(usize, String)>) {
        let n = keys.len();
        let grid_cols = self.grid_cols;
        let row_len = if grid_cols > 0 { n.div_ceil(grid_cols) } else { n };
        if self.keys.is_empty() {
            let (places, renamed) = Places::from_keys_deduping(&mut keys);
            if n > 0 { self.keys_fresh = true; self.held = false; }
            let extents = RowExtentIndex::with_gap(row_len, f64::from(self.estimate), f64::from(self.gap));
            self.finish_rekey(keys, places, vec![None; row_len], Vec::new(), Vec::new(), Vec::new(), vec![commit; n], extents);
            return (None, renamed);
        }
        self.materialize_pending();
        let mut places = Places::with_capacity(n);
        let (track_known, track_est, track_no_anchor) = (grid_cols == 0 && !self.known.is_empty(), grid_cols == 0 && !self.estimates.is_empty(), !self.row_no_anchor.is_empty());
        let (mut born, mut extents_builder, mut measured, mut known, mut estimates, mut row_no_anchor) = (
            Vec::with_capacity(n),
            extent_index::ExtentBuilder::new(),
            if grid_cols == 0 { Vec::with_capacity(n) } else { Vec::new() },
            if track_known { Vec::with_capacity(n) } else { Vec::new() },
            if track_est { Vec::with_capacity(n) } else { Vec::new() },
            if track_no_anchor { Vec::with_capacity(n) } else { Vec::new() },
        );
        let (mut all_existed, mut same_order, mut any_stayed) = (n == self.keys.len(), n == self.keys.len(), false);
        let mut dups = Vec::new();
        for (idx, key) in keys.iter().enumerate() {
            let hash = Places::hash(key);
            if !places.insert_or_dup(&keys, key, hash, idx) { dups.push(idx); continue; }
            if !dups.is_empty() { continue; }
            self.carry_row(idx, self.places.get_hashed(&self.keys, key, hash), commit, &mut born, &mut extents_builder, &mut measured, track_known.then_some(&mut known), track_est.then_some(&mut estimates), track_no_anchor.then_some(&mut row_no_anchor), &mut all_existed, &mut same_order, &mut any_stayed);
        }
        let renamed = if dups.is_empty() {
            Vec::new()
        } else {
            let renamed = places.finish_deduping(&mut keys, &dups, Places::hash);
            born.clear(); extents_builder.clear(); measured.clear(); known.clear(); estimates.clear(); row_no_anchor.clear();
            all_existed = n == self.keys.len(); same_order = all_existed; any_stayed = false;
            for (idx, key) in keys.iter().enumerate() {
                self.carry_row(idx, self.index_of(key), commit, &mut born, &mut extents_builder, &mut measured, track_known.then_some(&mut known), track_est.then_some(&mut estimates), track_no_anchor.then_some(&mut row_no_anchor), &mut all_existed, &mut same_order, &mut any_stayed);
            }
            renamed
        };
        if !known.iter().any(Option::is_some) { known = Vec::new(); }
        if !estimates.iter().any(Option::is_some) { estimates = Vec::new(); }
        if !row_no_anchor.iter().any(|&v| v) { row_no_anchor = Vec::new(); }
        let effective_offset = (!(skip_anchor_on_reorder && all_existed)).then_some(offset).flatten();
        // A change that keeps none of the rows in view (a filter) leaves nothing to hold.
        let anchor = if any_stayed && !self.no_anchor {
            effective_offset.and_then(|o| self.first_visible_in_viewport(o, |k| places.get(&keys, k).is_some()))
        } else { None };
        if !same_order {
            self.keys_fresh = true;
            self.held = if let Some(o) = effective_offset {
                anchor.is_some() || (any_stayed && self.any_visible_in_viewport(o, |k| places.get(&keys, k).is_some()))
            } else {
                any_stayed
            };
        }
        let extents = if grid_cols > 0 {
            measured = vec![None; row_len];
            known = Vec::new();
            estimates = Vec::new();
            RowExtentIndex::with_gap(row_len, f64::from(self.estimate), f64::from(self.gap))
        } else {
            extents_builder.finish(f64::from(self.estimate), f64::from(self.gap))
        };
        self.finish_rekey(keys, places, measured, known, estimates, row_no_anchor, born, extents);
        (anchor, renamed)
    }

    #[allow(clippy::too_many_arguments)]
    fn carry_row(
        &self, idx: usize, old: Option<usize>, commit: u64,
        born: &mut Vec<u64>, extents: &mut extent_index::ExtentBuilder, measured: &mut Vec<Option<f32>>, known: Option<&mut Vec<Option<f32>>>, estimates: Option<&mut Vec<Option<f32>>>, row_no_anchor: Option<&mut Vec<bool>>,
        all_existed: &mut bool, same_order: &mut bool, any_stayed: &mut bool,
    ) {
        match old {
            Some(i) => {
                *any_stayed = true; *same_order &= i == idx;
                born.push(self.born[i]);
                if self.grid_cols == 0 {
                    let (height, k, e) = (self.measured[i], self.known_height(i), self.row_estimate(i));
                    extents.push(height.or(k).or(e).map(f64::from));
                    measured.push(height);
                    if let Some(ks) = known { ks.push(k); }
                    if let Some(es) = estimates { es.push(e); }
                }
                if let Some(flags) = row_no_anchor { flags.push(self.is_row_no_anchor(i)); }
            }
            None => {
                *all_existed = false; *same_order = false;
                born.push(commit);
                if self.grid_cols == 0 {
                    extents.push(None);
                    measured.push(None);
                    if let Some(ks) = known { ks.push(None); }
                    if let Some(es) = estimates { es.push(None); }
                }
                if let Some(flags) = row_no_anchor { flags.push(false); }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_rekey(&mut self, keys: Vec<String>, places: Places, measured: Vec<Option<f32>>, known: Vec<Option<f32>>, estimates: Vec<Option<f32>>, row_no_anchor: Vec<bool>, born: Vec<u64>, extents: RowExtentIndex) {
        self.places = places; self.measured = measured; self.known = known; self.estimates = estimates; self.row_no_anchor = row_no_anchor; self.born = born;
        self.keys = keys; self.extents = extents;
        self.heights_cache.clear_stamp(); self.heights_cache.clear_reconcile(); self.recount_height_layers(); self.reported_visible = None;
        #[cfg(debug_assertions)]
        { self.append_only_fast = false; }
    }

    /// The rows' extent, their padding included.
    pub(crate) fn extent(&self) -> f64 {
        f64::from(self.pad_start()) + self.prefix(self.row_count()) + f64::from(self.pad_end())
    }

    pub fn set_estimate(&mut self, estimate: f32) {
        if estimate != self.estimate {
            self.estimate = estimate;
            self.extents.set_default_extent(f64::from(estimate));
        }
    }

    pub fn set_gap(&mut self, gap: f32) {
        if gap != self.gap {
            self.gap = gap;
            self.extents.set_gap(f64::from(gap));
        }
    }

    pub(crate) fn set_overscan(&mut self, override_vp: Option<(f32, f32)>) -> bool {
        let changed = self.overscan_override != override_vp;
        self.overscan_override = override_vp;
        changed
    }

    pub(crate) fn set_sticky_headers(&mut self, headers: Option<Rc<[usize]>>) -> bool {
        let changed = self.sticky_headers != headers;
        self.sticky_headers = headers;
        changed
    }

    #[inline]
    pub(crate) fn is_sticky_header(&self, index: usize) -> bool {
        self.sticky_headers.as_deref().is_some_and(|hs| hs.binary_search(&index).is_ok())
    }

    /// Logical bottom (in list content coordinates, without `pad_top`) of the section started by
    /// sticky header `header_index`: the bottom of the last row before the next sticky header, or
    /// the bottom of the entire list for the final section. `None` when `header_index` is not a
    /// registered sticky header.
    pub(crate) fn section_end(&self, header_index: usize) -> Option<f64> {
        let hs = self.sticky_headers.as_deref()?;
        if header_index >= self.keys.len() {
            return None;
        }
        let pos = hs.binary_search(&header_index).ok()?;
        let end_row = hs.get(pos + 1).copied().filter(|&nh| nh < self.keys.len()).unwrap_or(self.keys.len());
        Some(self.row_end(end_row))
    }

    /// The single sticky section header strictly above `self.range.start` that must stay mounted
    /// out of flow so the active section header remains visible and pinned at the top of the
    /// viewport (or ready to slide back in on upward scroll). `None` when `range.start` itself
    /// begins a section or precedes the first header.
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
        Some(h)
    }

    #[inline]
    pub(crate) fn is_mounted(&self, index: usize) -> bool {
        self.range.contains(&index) || self.pinned_header == Some(index)
    }

    /// Every mounted row index in strictly ascending order (`pinned_header` first if present,
    /// followed by `range`).
    #[inline]
    pub(crate) fn mounted_indices(&self) -> impl Iterator<Item = usize> + Clone + use<> {
        self.pinned_header.into_iter().chain(self.range.clone())
    }

    #[inline]
    pub(crate) fn overscan_vp(&self) -> f32 {
        self.overscan_override.map_or(OVERSCAN, |(o, _)| o)
    }

    #[inline]
    pub(crate) fn edge_vp(&self) -> f32 {
        self.overscan_override.map_or(if self.indexed { INDEXED_EDGE } else { EAGER_EDGE }, |(_, e)| e)
    }

    #[inline]
    pub(crate) fn pinned_rows(&self) -> usize {
        if self.overscan_override.is_some() { 0 } else { PINNED_ROWS }
    }

    pub fn set_height(&mut self, key: &str, height: f32) {
        let Some(i) = self.index_of(key) else { return };
        self.set_measured_slot(i, Some(height));
        self.extents.set_extent(i, f64::from(height));
        self.finish_reconcile_if_clean();
    }

    #[inline]
    pub(super) fn is_row_no_anchor(&self, index: usize) -> bool {
        self.row_no_anchor.get(index).copied().unwrap_or(false)
    }

    pub fn set_row_no_anchor(&mut self, index: usize, excluded: bool) {
        if index >= self.keys.len() { return; }
        if excluded {
            if self.row_no_anchor.len() < self.keys.len() {
                self.row_no_anchor.resize(self.keys.len(), false);
            }
            self.row_no_anchor[index] = true;
        } else if let Some(slot) = self.row_no_anchor.get_mut(index) {
            *slot = false;
        }
    }

    pub fn set_no_anchor(&mut self, key: &str, excluded: bool) {
        if let Some(i) = self.index_of(key) { self.set_row_no_anchor(i, excluded); }
    }

    /// Re-picks `anchor` against pre-layout heights if the row chosen by `select`/`hold`
    /// turned out to carry `El::no_scroll_anchor` once built.
    pub fn reanchor_if_excluded(&mut self) {
        let Some((key, _)) = &self.anchor else { return };
        let excluded = self.no_anchor || self.index_of(key).is_some_and(|i| self.is_row_no_anchor(i));
        if excluded {
            self.anchor = if self.no_anchor { None } else { self.anchor_offset.and_then(|o| self.anchor_at(o)) };
        }
    }

    pub fn prefix(&self, end: usize) -> f64 {
        self.extents.offset_of(end)
    }

    /// The end of the first `end` rows (without the gap after row `end - 1`).
    pub fn row_end(&self, end: usize) -> f64 {
        self.extents.row_end(end)
    }

    /// The first anchor-eligible item still visible at `offset`, among those `keep` accepts, and its row start.
    pub fn first_visible(&self, offset: f64, keep: impl Fn(&str) -> bool) -> Option<(String, f64)> {
        if self.no_anchor { return None; }
        let pad = self.pad_start_f64();
        let rows = self.row_count();
        let first_row = self.extents.first_ending_after_with_pad(pad, offset);
        let cols = self.grid_cols.max(1);
        for r in first_row..rows {
            let lo = r * cols;
            let hi = (lo + cols).min(self.keys.len());
            if let Some(i) = (lo..hi).find(|&i| !self.is_row_no_anchor(i) && keep(&self.keys[i])) {
                return Some((self.keys[i].clone(), pad + self.prefix(r)));
            }
        }
        None
    }

    /// Like `first_visible`, stopping once rows start at or past `offset + self.viewport`.
    pub(super) fn first_visible_in_viewport(&self, offset: f64, keep: impl Fn(&str) -> bool) -> Option<(String, f64)> {
        if self.no_anchor { return None; }
        let pad = self.pad_start_f64();
        let rows = self.row_count();
        let first_row = self.extents.first_ending_after_with_pad(pad, offset);
        let limit = offset + f64::from(self.viewport);
        let cols = self.grid_cols.max(1);
        for r in first_row..rows {
            let row_start = pad + self.prefix(r);
            if !(row_start < limit) { break; }
            let lo = r * cols;
            let hi = (lo + cols).min(self.keys.len());
            if let Some(i) = (lo..hi).find(|&i| !self.is_row_no_anchor(i) && keep(&self.keys[i])) {
                return Some((self.keys[i].clone(), row_start));
            }
        }
        None
    }

    /// Whether any visible item in the viewport satisfies `keep`, regardless of `no_anchor`.
    pub(super) fn any_visible_in_viewport(&self, offset: f64, keep: impl Fn(&str) -> bool) -> bool {
        let pad = self.pad_start_f64();
        let rows = self.row_count();
        let first_row = self.extents.first_ending_after_with_pad(pad, offset);
        let limit = offset + f64::from(self.viewport);
        let cols = self.grid_cols.max(1);
        for r in first_row..rows {
            if !(pad + self.prefix(r) < limit) { break; }
            let lo = r * cols;
            let hi = (lo + cols).min(self.keys.len());
            if (lo..hi).any(|i| keep(&self.keys[i])) {
                return true;
            }
        }
        false
    }

    /// The furthest the rows can scroll: their extent less the viewport.
    pub fn max_offset(&self) -> f64 {
        (self.extent() - f64::from(self.viewport)).max(0.0)
    }

    /// The item index whose row span contains `pos_in_list` (points from the list's start,
    /// including `pad_start`), clamped to `0..keys.len()`. `None` when the list is empty.
    pub fn row_at(&self, pos_in_list: f64) -> Option<usize> {
        if self.row_count() == 0 { return None; }
        let (idx, _) = self.extents.index_at_offset_with_pad(self.pad_start_f64(), pos_in_list);
        Some((idx * self.grid_cols.max(1)).min(self.keys.len() - 1))
    }

    /// The item index range intersecting the scroll viewport (`offset .. offset + viewport`).
    pub fn visible_range(&self, offset: f64, pinned: bool) -> Range<usize> {
        if self.row_count() == 0 { return 0..0; }
        let max = self.max_offset();
        let offset = if pinned { max } else { offset.clamp(0.0, max) };
        let pad = self.pad_start_f64();
        let start = self.extents.first_ending_after_with_pad(pad, offset);
        let end = self.extents.first_starting_at_or_after_with_pad(pad, offset + f64::from(self.viewport)).max(start);
        self.item_range_of_rows(start..end)
    }

    /// Picks the items to mount for `offset`, clamped to the list's extent. With `budget` (the
    /// keys shown last commit), at most [`INDEXED_BUDGET`] of rows not among them mount per
    /// side beyond the viewport.
    pub fn select(&mut self, offset: f64, pinned: bool, budget: Option<&HashSet<String>>) {
        let max = self.max_offset();
        let offset = if pinned { max } else { offset.min(max) };
        let cols = self.grid_cols.max(1);
        let (pad, gap, vp, est) = (self.pad_start_f64(), f64::from(self.gap), f64::from(self.viewport), f64::from(self.estimate));
        let (mut start, end) = self.overscan(offset);
        if pinned {
            let floor = self.pinned_rows();
            if floor > 0 { start = start.min(end.saturating_sub(floor)); }
        }
        let (mut start, mut end) = if let Some(shown) = budget {
            let row_mounted = |r: usize| {
                let first_k = r * cols;
                first_k < self.keys.len() && shown.contains(&self.keys[first_k])
            };
            // The viewport's own rows always mount; the overscan takes new rows up to a budget.
            // A freshly mounted/restored pinned list mounts visible rows plus a tight guard above
            // and lets `virtual_fill` mount the remaining offscreen overscan on the next frame.
            let first = self.extents.first_ending_after_with_pad(pad, offset).max(start);
            let last = self.extents.first_starting_at_or_after_with_pad(pad, offset + vp).max(first);
            let budget_vp = if pinned && (shown.is_empty() || !(first..last).any(&row_mounted)) { PINNED_FIRST_GUARD } else { INDEXED_BUDGET };
            let budget = vp * f64::from(budget_vp.min(self.overscan_vp()));
            let mut spent = 0.0_f64;
            let mut from = first;
            while from > start {
                let r = from - 1;
                if !row_mounted(r) {
                    if spent >= budget { break; }
                    spent += self.extents.extent_of(r).unwrap_or(est) + gap;
                }
                from = r;
            }
            let mut spent = 0.0_f64;
            let mut to = last.min(end);
            while to < end {
                if !row_mounted(to) {
                    if spent >= budget { break; }
                    spent += self.extents.extent_of(to).unwrap_or(est) + gap;
                }
                to += 1;
            }
            (from, to.max(from))
        } else {
            (start, end)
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
        self.place(start..end);
    }

    /// Keeps the items mounted now (clamped to the list), sets the anchor for `offset` as
    /// [`select`](Self::select) does, and re-derives the space before and after them.
    pub fn hold(&mut self, offset: f64, pinned: bool) {
        let max = self.max_offset();
        let offset = if pinned { max } else { offset.min(max) };
        let disable = pinned || self.passed || self.no_anchor;
        self.anchor_offset = (!disable).then_some(offset);
        self.anchor = if disable { None } else { self.anchor_at(offset) };
        let rows = self.row_count();
        let cur = self.mounted_row_range();
        self.place(cur.start.min(rows)..cur.end.min(rows));
    }

    fn place(&mut self, row_range: Range<usize>) {
        let rows = self.row_count();
        let total = self.prefix(rows);
        let (start, end) = (row_range.start.min(rows), row_range.end.max(row_range.start).min(rows));
        self.range = self.item_range_of_rows(start..end);
        self.before_f64 = self.prefix(start);
        self.after_f64 = if start < end { (total - self.row_end(end)).max(0.0) } else { (total - self.before_f64).max(0.0) };
        (self.before, self.after) = (self.before_f64 as f32, self.after_f64 as f32);
        if self.should_rebase() {
            self.layout_origin = self.before_f64;
            self.tail_omitted = self.after_f64;
        } else {
            self.layout_origin = 0.0;
            self.tail_omitted = 0.0;
        }
        self.pinned_header = if self.uses_growth_rows() { self.compute_pinned_header() } else { None };
    }

    fn anchor_at(&self, offset: f64) -> Option<(String, f64)> {
        if self.no_anchor { return None; }
        let pad = self.pad_start_f64();
        let range = self.visible_range(offset, false);
        range.clone().find(|&i| !self.is_row_no_anchor(i) && self.measured[self.row_of_item(i)].is_some())
            .or_else(|| (!self.known.is_empty()).then(|| range.into_iter().find(|&i| !self.is_row_no_anchor(i) && self.known_height(self.row_of_item(i)).is_some())).flatten())
            .map(|i| (self.keys[i].clone(), pad + self.prefix(self.row_of_item(i))))
            .or_else(|| self.first_visible(offset, |_| true))
    }

    /// The rows within the overscan around `offset`: rows ending at or before its start go,
    /// rows starting before its end stay.
    fn overscan(&self, offset: f64) -> (usize, usize) {
        let (pad, vp) = (self.pad_start_f64(), f64::from(self.viewport));
        let overscan = f64::from(self.overscan_vp());
        let lo = offset - vp * overscan;
        let hi = offset + vp * (1.0 + overscan);
        let start = self.extents.first_ending_after_with_pad(pad, lo);
        (start, self.extents.first_starting_at_or_after_with_pad(pad, hi))
    }

    /// How much mounted content lies outside the overscan around `offset`: rows that grew since
    /// the window was picked and lay out for nothing.
    pub(crate) fn spare(&self, offset: f64, pinned: bool) -> f32 {
        if pinned || self.keys.is_empty() { return 0.0; }
        let cur = self.mounted_row_range();
        let (start, end) = self.overscan(offset.min(self.max_offset()));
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
        let cur = self.mounted_row_range();
        let (pad, vp) = (f64::from(self.pad_start()), f64::from(self.viewport));
        let edge = vp * f64::from(self.edge_vp());
        let top = pad + self.row_end(cur.start.min(rows));
        if pinned {
            return cur.end != rows || (cur.start > 0 && self.max_offset() < top + edge);
        }
        (cur.start > 0 && offset < top + edge)
            || (cur.end < rows && offset + vp > pad + self.prefix(cur.end) - edge)
    }

    /// Whether the viewport at `offset` (or the end when `pinned`) reaches an unmounted row,
    /// leaving part of it blank. An edge inside the inter-row gap immediately before `range.start`
    /// or after `range.end - 1` belongs to no row and is covered.
    pub fn viewport_uncovered(&self, offset: f64, pinned: bool) -> bool {
        let rows = self.row_count();
        if rows == 0 { return false; }
        let cur = self.mounted_row_range();
        let offset = if pinned { self.max_offset() } else { offset.min(self.max_offset()) };
        let (pad, vp) = (f64::from(self.pad_start()), f64::from(self.viewport));
        let prev_end = pad + self.row_end(cur.start.min(rows));
        (cur.start > 0 && offset < prev_end)
            || (cur.end < rows && offset + vp > pad + self.prefix(cur.end))
    }

    /// How many rows of the overscan around `offset` are still unmounted: zero when the window
    /// is filled. The fill measures this at its bound to tell a list that is still making
    /// progress from one whose heights keep changing under it. Only the overscan's own rows
    /// count: after a jump the mounted window may lie wholly above or below it, and the rows
    /// between the two are wanted by neither. A pinned list wants the overscan at its end, and
    /// at least [`Self::pinned_rows`] rows, as [`select`](Self::select) mounts them.
    pub(crate) fn unfilled(&self, offset: f64, pinned: bool) -> usize {
        if self.keys.is_empty() { return 0; }
        let cur = self.mounted_row_range();
        let (start, end) = if pinned {
            let (start, end) = self.overscan(self.max_offset());
            let floor = self.pinned_rows();
            (if floor > 0 { start.min(end.saturating_sub(floor)) } else { start }, end)
        } else {
            self.overscan(offset.min(self.max_offset()))
        };
        let mounted = cur.end.min(end).saturating_sub(cur.start.max(start));
        end.saturating_sub(start) - mounted
    }
}

#[cfg(test)]
mod anchor_tests;
#[cfg(test)]
mod axis_tests;
#[cfg(test)]
mod extent_index_tests;
#[cfg(test)]
mod heights_tests;
#[cfg(test)]
mod lazy_resize_edge_tests;
#[cfg(test)]
mod lazy_resize_tests;
#[cfg(test)]
mod mounted_tests;
#[cfg(test)]
mod overscan_tests;
#[cfg(test)]
mod precision_tests;
#[cfg(test)]
mod rebase_tests;
#[cfg(test)]
mod rekey_tests;
#[cfg(test)]
mod sticky_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{col, el};

    #[test]
    fn gaps_surround_a_virtual_window_without_a_trailing_gap() {
        let mut v = VirtualList::default();
        v.set_estimate(20.0);
        v.set_gap(7.0);
        v.set_keys((0..100).map(|i| format!("r{i}")).collect(), 0, None);
        v.viewport = 40.0;
        assert_eq!(v.prefix(100), 2693.0);
        assert_eq!(v.prefix(50), 1350.0);
        assert_eq!(v.row_end(50), 1343.0);
        // In a gap the next row is the first visible row, not the one above it.
        assert_eq!(v.first_visible(21.0, |_| true), Some(("r1".into(), 27.0)));
        v.select(1350.0, false, None);
        let n = v.range.len();
        let mounted = n as f32 * 20.0 + n.saturating_sub(1) as f32 * 7.0;
        assert_eq!(v.before + mounted + v.after, 2693.0);
        assert_eq!(v.before, v.range.start as f32 * 27.0);
        v.set_height("r0", 35.0);
        assert_eq!(v.prefix(50), 1365.0, "measured heights replace only the estimate, not the gap");
        v.set_gap(3.0);
        assert_eq!(v.prefix(100), 2312.0, "a changed gap invalidates prefix sums");
        v.set_keys(Vec::new(), 1, None);
        assert_eq!(v.prefix(0), 0.0);
    }

    #[test]
    fn growth_gap_uses_the_vertical_axis_only() {
        assert_eq!(gap_y(&col().gaps(7.0, 19.0).style), 7.0);
        assert_eq!(gap_y(&crate::row().gaps(7.0, 19.0).style), 0.0);
    }

    #[test]
    fn an_absolute_child_is_bounded_only_when_pinned_top_and_bottom() {
        let children = [
            el().pin(Some(0.0), Some(10.0), Some(0.0), Some(20.0)),
            el().absolute(0.0, 10.0),
            el().h(40.0),
            el(),
        ];
        let parent = col().h(100.0).pt(5.0);
        let bounds = child_bounds(&parent.style, false, 100.0, &children);
        assert_eq!(bounds.of(&children[0]), 70.0, "between its insets in the padding box");
        assert_eq!(bounds.of(&children[1]), f32::INFINITY, "free to grow past its parent");
        assert_eq!(bounds.of(&children[3]), 55.0, "in flow, what padding and the fixed sibling leave");
    }

    /// The unfilled count is the overscan's rows the window doesn't hold, wherever the window
    /// sits: a window wholly above or below the overscan after a jump leaves exactly the
    /// overscan to fill, not the rows between them, and no row counts twice.
    #[test]
    fn unfilled_counts_only_the_overscan_rows_the_window_lacks() {
        let mut v = VirtualList::default();
        v.set_estimate(20.0);
        v.set_keys((0..100).map(|i| format!("r{i}")).collect(), 0, None);
        v.viewport = 40.0;
        // At 1080 the overscan runs from 1000 to 1200: rows 50 to 59.
        let (offset, wanted) = (1080.0, 50..60);
        for a in 0..=100 {
            for b in a..=100 {
                v.range = a..b;
                let missing = wanted.clone().filter(|i| !(a..b).contains(i)).count();
                assert_eq!(v.unfilled(offset, false), missing, "window {a}..{b}");
            }
        }
        v.range = 0..10;
        assert_eq!(v.unfilled(offset, false), 10, "a window above the overscan after a jump");
        v.range = 90..100;
        assert_eq!(v.unfilled(offset, false), 10, "a window below the overscan after a jump");
    }

    /// A list pinned to its end counts the rows of its end window the mounted ones don't hold:
    /// the overscan at the end, or the last 32 rows when that is fewer. A window left far above
    /// it after many rows land counts that end window alone, and rows above the window count too.
    #[test]
    fn pinned_unfilled_counts_only_the_end_window_rows_the_window_lacks() {
        let mut v = VirtualList::default();
        v.set_estimate(20.0);
        v.set_keys((0..100).map(|i| format!("r{i}")).collect(), 0, None);
        // A 40 tall viewport ends at 2000, its overscan from 1880: six rows, fewer than 32.
        // A 300 tall one's overscan runs from 1100: rows 55 on.
        for (viewport, wanted) in [(40.0, 68..100), (300.0, 55..100)] {
            v.viewport = viewport;
            for a in 0..=100 {
                for b in a..=100 {
                    v.range = a..b;
                    let missing = wanted.clone().filter(|i| !(a..b).contains(i)).count();
                    // The offset passed is ignored: a pinned list sits at its end.
                    assert_eq!(v.unfilled(0.0, true), missing, "viewport {viewport}, window {a}..{b}");
                }
            }
        }
        v.viewport = 40.0;
        v.range = 0..10;
        assert_eq!(v.unfilled(0.0, true), 32, "a window left at the top after rows landed below it");
    }

    #[test]
    fn set_estimate_after_anchor_compensates_only_unmeasured_rows_above() {
        let mut v = VirtualList { viewport: 200.0, ..Default::default() };
        v.set_keys((0..50).map(|i| format!("r{i}")).collect(), 0, None);
        v.set_estimate(100.0);
        // Measure rows 20..30 at 100 pt; rows 0..20 stay unmeasured.
        for i in 20..30 { v.set_height(&format!("r{i}"), 100.0); }
        // Anchor at r25 (offset 2500) before applying a smaller estimate.
        v.anchor = v.first_visible(2500.0, |_| true);
        v.set_estimate(95.0);
        // 20 unmeasured rows above r25 shrank by 5 pt each; the 5 measured rows kept 100 pt.
        assert_eq!(v.anchor_delta(), -100.0);
        // Removing r25 while changing estimate keeps surviving r26 anchored against old heights.
        let keys: Vec<_> = (0..50).filter(|&i| i != 25).map(|i| format!("r{i}")).collect();
        v.anchor = v.set_keys(keys, 1, Some(2400.0));
        v.set_estimate(105.0);
        // r26 was at 2500 (20*95 + 6*100); now at index 25 with 20*105 + 5*100 = 2600 -> delta +100.
        assert_eq!(v.anchor_delta(), 100.0);
    }

    #[test]
    fn append_keys_matches_set_keys_prefix_sums_and_heights() {
        let mut fast = VirtualList::default();
        let mut full = VirtualList::default();
        for v in [&mut fast, &mut full] {
            v.viewport = 80.0;
            v.set_estimate(20.0);
            v.set_gap(5.0);
            v.set_keys((0..10).map(|i| format!("r{i}")).collect(), 0, None);
            v.set_height("r2", 35.0);
            v.set_height("r7", 12.0);
            let _ = v.prefix(10); // warm sums before appending
        }
        // Duplicate against existing or within new returns None and mutates nothing.
        assert_eq!(fast.append_keys(vec!["r2".into()], 1, Some(50.0)), None);
        assert_eq!(fast.append_keys(vec!["r10".into(), "r10".into()], 1, Some(50.0)), None);
        assert_eq!(fast.keys.len(), 10);

        let fast_anchor = fast.append_keys((10..15).map(|i| format!("r{i}")).collect(), 1, Some(50.0)).expect("unique");
        let full_anchor = full.set_keys((0..15).map(|i| format!("r{i}")).collect(), 1, Some(50.0));
        assert_eq!(fast_anchor, full_anchor);
        assert_eq!(fast.keys, full.keys);
        assert_eq!(fast.max_offset(), full.max_offset());
        for i in 0..=15 {
            assert_eq!(fast.prefix(i), full.prefix(i), "prefix({i})");
            assert_eq!(fast.row_end(i), full.row_end(i), "row_end({i})");
        }
        for i in 0..15 {
            let k = format!("r{i}");
            assert_eq!(fast.index_of(&k), Some(i));
            assert_eq!(fast.height(&k), full.height(&k));
        }
    }

    #[test]
    fn no_anchor_rows_are_preserved_across_rekey_and_skipped_for_anchoring() {
        let mut v = VirtualList { viewport: 100.0, ..Default::default() };
        v.set_estimate(20.0);
        v.set_keys(vec!["loading".into(), "m0".into(), "m1".into(), "m2".into()], 0, None);
        v.set_no_anchor("loading", true);
        v.set_height("loading", 20.0);
        v.set_height("m0", 20.0);
        // Skipping "loading" anchors to "m0" at offset 0.
        assert_eq!(v.first_visible(0.0, |_| true), Some(("m0".into(), 20.0)));
        v.select(0.0, false, None);
        assert_eq!(v.anchor, Some(("m0".into(), 20.0)));
        // Prepending rows beneath "loading" anchors to "m0" and preserves "loading"'s opt-out.
        let anchor = v.set_keys(
            vec!["loading".into(), "old0".into(), "old1".into(), "m0".into(), "m1".into(), "m2".into()],
            1,
            Some(0.0),
        );
        assert_eq!(anchor, Some(("m0".into(), 20.0)));
        v.anchor = anchor;
        assert_eq!(v.anchor_delta(), 40.0);
        assert_eq!(v.first_visible(0.0, |_| true), Some(("old0".into(), 20.0)));
        // List-level no_anchor disables anchoring without falsely marking replaced_view.
        v.no_anchor = true;
        assert_eq!(v.first_visible(0.0, |_| true), None);
        let anchor = v.set_keys(
            vec!["new0".into(), "loading".into(), "old0".into(), "old1".into(), "m0".into(), "m1".into(), "m2".into()],
            2,
            Some(0.0),
        );
        assert_eq!(anchor, None);
        assert!(!v.replaced_view(), "visible rows survived even with list-level no_anchor");
    }
}
