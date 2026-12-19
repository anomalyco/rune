//! Virtual row bookkeeping. Only geometry outside the mounted window is estimated.

use std::collections::VecDeque;
use std::ops::Range;
use std::rc::Rc;

#[cfg(any(test, feature = "test-helpers"))]
use crate::El;
use rune_core::HashSet;

mod anchor;
mod anchoring;
mod append;
mod axis;
mod estimates;
mod extent_index;
#[doc(hidden)] pub mod heights;
mod mounted;
mod opt_extent;
mod places;
#[doc(hidden)] pub mod reconcile;
mod rekey;
#[doc(hidden)] pub mod row_key;
mod sections;
mod splice;
mod sticky;
mod undo;
mod window;
pub use anchor::ScrollAnchor;
#[doc(hidden)] pub use axis::{VirtualAxis, VirtualGridSpec, child_bounds, child_bounds_styles, child_bounds_x, child_bounds_x_styles, gap_x, gap_y, grid_col_window_style_ok, grid_gaps, height_bound, resolve_horizontal, width_bound};
pub use sections::{GridFullRow, GridRowMap};
#[doc(hidden)] pub use extent_index::RowExtentIndex;
pub use heights::{KnownHeightsKey, VirtualParkEnv, norm_f32_bits, norm_f64_bits};
#[doc(hidden)] pub use mounted::{OverscanFill, SelectBudget};
#[doc(hidden)] pub use opt_extent::OptExtent;
#[doc(hidden)] pub use places::Places;
#[doc(hidden)] pub use reconcile::{ExactNeed, SyncContext};
pub use row_key::{RowKey, RowKeySet};
pub use sticky::PinnedHeaders;
#[doc(hidden)] pub use sticky::{PinnedSlot, StickyIndex};
pub use undo::VirtualListUndo;

/// How an index-built virtual list ([`El::virtual_rows`](crate::El::virtual_rows),
/// [`El::virtual_cols`](crate::El::virtual_cols), or [`El::virtual_grid`](crate::El::virtual_grid))
/// fills its offscreen overscan window after mounting the visible viewport.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum VirtualFill {
    /// Mount the full target window (viewport plus overscan) in one commit with no follow-up
    /// fill frames. Best for short or inexpensive lists that should settle in a single frame.
    Eager,
    /// Mount the visible viewport plus a small guard on the first frame, then progressively fill
    /// offscreen overscan over follow-up frames until the target window is populated (default).
    #[default]
    Budgeted,
    /// Mount the visible viewport plus a small guard on the first frame and stop, scheduling zero
    /// idle fill frames. Offscreen overscan tops up within budget on subsequent scroll, input, or
    /// animation frames and commits whenever scrolling reaches the overscan edge.
    Lazy,
}

/// Logical offset / spacer threshold (points, `2^17`) beyond which non-nested vertical
/// growth-row virtual lists rebase Taffy padding to window-local coordinates and cancel wide
/// `f64` scroll origins before casting paint/hit coordinates to `f32`.
#[doc(hidden)] pub const VIRTUAL_REBASE_THRESHOLD: f64 = 131_072.0;

/// Logical span (points, `2^12`) between steps of [`VirtualList::scene_origin`].
///
/// A power of two so the origin lands on whole device pixels at any dyadic scale, and small
/// enough that a row's inherited `scene_origin - scroll_offset` stays under
/// `paint::shift::plan`'s `8,192` pt non-power-of-two magnitude limit even with default
/// overscan above the viewport.
#[doc(hidden)] pub const SCENE_ORIGIN_SPAN: f64 = 4_096.0;

/// Unhydrated tail metadata kept while a Frame-0 prefix-bootstrapped uniform virtual list or
/// grid holds `0..keys.len()` out of `total_items` pending full hydration.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct PrefixBootstrap {
    pub total_items: usize,
    #[doc(hidden)] pub tail_extent: f64,
    /// Snapshot of `(total_items / 2, total_items - 1)` keys taken when Frame-0 prefix bootstrap
    /// activates on an `append_only` list, so broken-promise mutations past `keys.len()` are
    /// detected with their original key even before full hydration runs.
    #[doc(hidden)] pub append_probes: Option<Box<[(usize, RowKey); 2]>>,
}

#[derive(Clone, Debug, Default)]
#[doc(hidden)] pub struct VirtualList {
    /// Row keys in order; replace them with [`VirtualList::set_keys_deduping`].
    pub keys: VecDeque<RowKey>,
    #[doc(hidden)] pub places: Places,
    /// Each row's measured height, once it has been laid out, in `keys` order.
    #[doc(hidden)] pub measured: VecDeque<OptExtent>,
    /// Each row's app-supplied known height (`El::virtual_row_heights`), in `keys` order; stays
    /// empty (zero allocations) when no known heights are supplied.
    #[doc(hidden)] pub known: Vec<OptExtent>,
    /// Unmeasured-only per-row estimates (`El::virtual_row_estimates`), in `keys` order; stays
    /// empty (zero allocations) when no unmeasured estimates are stored.
    #[doc(hidden)] pub estimates: Vec<OptExtent>,
    #[doc(hidden)] pub heights_cache: heights::HeightsCache,
    /// Rows excluded from scroll anchoring (`El::no_scroll_anchor`), in `keys` order; stays empty
    /// (zero allocations) until a row opts out.
    #[doc(hidden)] pub row_no_anchor: Vec<bool>,
    /// The commit each row in `keys` first appeared in.
    #[doc(hidden)] pub born: VecDeque<u64>,
    /// Pooled scratch buffers for bounded [`Self::try_splice_rekey`] edits.
    #[doc(hidden)] pub splice_scratch: splice::SpliceScratch,
    /// `keys` changed since the frame began ([`VirtualList::frame_begins`]).
    #[doc(hidden)] pub keys_fresh: bool,
    /// The last change to `keys` kept a row the reader could see.
    #[doc(hidden)] pub held: bool,
    /// Rows mounted with their insertion transition and not yet drawn; the runtime lands the
    /// ones that drew nothing (`runtime/unseen_presence.rs`).
    pub entering: RowKeySet,
    /// Chunked order-statistic B-tree storing per-row extents and exact `f64` cumulative sums.
    #[doc(hidden)] pub extents: RowExtentIndex,
    pub range: Range<usize>,
    pub before: f32,
    pub after: f32,
    #[doc(hidden)] pub before_f64: f64,
    pub after_f64: f64,
    /// True only when this list is the direct sole in-flow child of a non-reversed vertical
    /// scroll viewport (no sibling/footer elements, no second list, no enclosing wrapper).
    #[doc(hidden)] pub sole_scroll_child: bool,
    /// Leading extent omitted from Taffy `pad_top` when rebased (`0.0` below threshold, else `before_f64`).
    #[doc(hidden)] pub layout_origin: f64,
    /// Trailing extent omitted from Taffy `pad_bottom` when rebased (`0.0` below threshold, else `after_f64`).
    #[doc(hidden)] pub tail_omitted: f64,
    #[doc(hidden)] pub estimate: f32,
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
    /// Sorted, deduplicated full-width row entries (`El::virtual_grid_full_rows` /
    /// `El::virtual_grid_sections`) for a 2D wrapped virtual grid.
    pub grid_full_rows: Option<Rc<[GridFullRow]>>,
    /// Precomputed `O(log S)` item <-> row mapping for sectioned 2D virtual grids; empty for
    /// flat grids and 1D virtual lists.
    #[doc(hidden)] pub grid_row_map: GridRowMap,
    /// Available outer container width (points) used for full-width grid headers on the last pass.
    pub grid_avail_w: f32,
    /// Mounted column range (`0..grid_cols` when un-windowed, `0..0` before first selection or
    /// when `grid_cols == 0`). Non-empty strict subset of `0..grid_cols` while 2D column
    /// windowing is active.
    pub col_range: Range<usize>,
    /// Extra leading horizontal padding (points) representing unmounted columns `0..col_range.start`.
    pub pad_left_grid: f32,
    /// Extra trailing horizontal padding (points) representing unmounted columns `col_range.end..grid_cols`.
    pub pad_right_grid: f32,
    /// Last horizontal viewport/clip width (points) used for 2D column windowing (`0.0` when inactive).
    #[doc(hidden)] pub grid_viewport_w: f32,
    /// Horizontal offset (points) of the grid container inside its horizontal scroll/clip viewport.
    #[doc(hidden)] pub grid_left: f64,
    /// Enclosing horizontal scroll viewport path when it differs from `scroll_path` (e.g. an inner
    /// `.scroll_x()` inside an outer `.scroll(..)`); `None` when `scroll_path` itself is used.
    #[doc(hidden)] pub grid_scroll_x_path: Option<Box<str>>,
    /// Whether the grid's authored layout style and enclosing viewport permit 2D column windowing.
    #[doc(hidden)] pub grid_col_window_ok: bool,
    /// Cached `Display::Grid` `CompactStyle` keyed by `(base_style, cols, cell_w_bits, pad_start_bits, pad_end_bits, pad_x_bits)`.
    #[doc(hidden)] pub grid_style_cache: GridStyleCacheSlot,
    /// Opt-in `(overscan, edge)` in viewports (`El::virtual_overscan`), already clamped;
    /// `None` keeps `OVERSCAN` and `INDEXED_EDGE` (or `EAGER_EDGE` for `virtualize`).
    #[doc(hidden)] pub overscan_override: Option<(f32, f32)>,
    /// Last sampled main-axis scroll velocity (points/second; positive increases offset), reset to
    /// `0.0` once stationary. Only shifts default overscan when `overscan_override` is `None`.
    #[doc(hidden)] pub last_scroll_vel: f32,
    /// Opt-in item count cap (`El::virtual_keep_mounted_up_to`); `0` disables keep-mounted.
    #[doc(hidden)] pub keep_mounted_up_to: u32,
    /// Offscreen overscan fill policy (`El::virtual_fill`); defaults to [`VirtualFill::Budgeted`].
    #[doc(hidden)] pub fill_mode: VirtualFill,
    /// App-supplied accessibility set position callback (`El::virtual_row_set_pos`), invoked
    /// only for mounted rows during a11y passes.
    #[doc(hidden)] pub set_pos: Option<crate::el::virtual_rows::RowSetPos>,
    /// App-supplied searchable label callback (`El::virtual_row_labels`), queried on demand by
    /// `focus_group` type-select across mounted and unmounted rows.
    #[doc(hidden)] pub row_labels: Option<crate::el::virtual_rows::RowLabels>,
    /// Ordered-set item counts across all eager `El::virtualize` children (when `set_pos` is
    /// unset), computed before offscreen rows are culled.
    #[doc(hidden)] pub eager_set_items: Option<crate::el::virtual_rows::EagerSetItems>,
    /// The rows the last applied commit mounted. Every measurement of a commit compares with
    /// these, not with the pass before it.
    pub shown: HashSet<RowKey>,
    /// The rows drawn inside the viewport on the last frame (`Runtime::note_drawn_rows`).
    pub drawn: Vec<RowKey>,
    /// The row holding the focused element, kept while that row is scrolled out.
    pub focused_row: Option<RowKey>,
    /// Offscreen row state for text selection: the rows its anchor and focus pin, their texts
    /// and their row source, plus the kept rows a stored list builds from.
    pub selection: crate::runtime::selectable::virtual_selection::PinnedSelection,
    /// The selected row on the last commit of an `El::reveal_selected(true)` stack.
    pub selected_row: Option<RowKey>,
    pub reveal_selected: Option<RowKey>,
    pub scroll_path: String,
    pub viewport: f32,
    /// Last committed non-zero scroll viewport main-axis extent (points), preserved across
    /// [`VirtualList::prepare_for_park`] alongside `heights_cache.measured_env` so returning to
    /// a parked tab seeds the scrollport extent before layout instead of the full window extent.
    #[doc(hidden)] pub last_measured_viewport: f32,
    pub top: f64,
    /// The list lies in a row of another virtual list with the same scroll viewport (an open
    /// section of a long list, itself long): it windows against that viewport where the row
    /// places it ([`VirtualList::top`]), and only that viewport, not this list, is pinned to its
    /// end ([`VirtualList::locate`]).
    pub nested: bool,
    /// How far the viewport's content runs on under a nested list, as last laid out: where its
    /// window stands while the viewport is pinned to its end.
    pub tail: f64,
    /// End-edge padding + laid-out border inset of this list's scroll viewport along its axis
    /// (points, clamped at 0): physical bottom vertically, physical right in LTR / physical left
    /// in RTL horizontally.
    #[doc(hidden)] pub viewport_end_inset: f32,
    /// A nested list wholly above the viewport's top holds no reader, so it anchors nothing:
    /// its rows changing height move the rows under it, which the list around it anchors.
    #[doc(hidden)] pub passed: bool,
    pub pad_top: f32,
    pub pad_bottom: f32,
    pub pad_left: f32,
    pub pad_right: f32,
    /// Sorted, row-deduplicated `(row_index, depth)` entries of sticky section headers
    /// (`El::virtual_sticky_headers` / `El::virtual_sticky_header_levels`, depth `0` = outermost).
    pub sticky_headers: Option<Rc<[(usize, u8)]>>,
    /// Precomputed `O(1)` parent/section-end metadata and non-sticky grid breaks.
    #[doc(hidden)] pub sticky_index: Option<Rc<StickyIndex>>,
    /// Out-of-flow rows: ancestor headers above the window, then any launch
    /// destinations below it. The first two entries are stored inline.
    pub pinned_headers: PinnedHeaders,
    #[doc(hidden)] pub gap: f32,
    /// `El::no_scroll_anchor` on the virtual list or its scroll viewport: disables anchoring.
    pub no_anchor: bool,
    /// `El::scroll_anchor_off_top` on the virtual list or its scroll viewport: anchors only when
    /// scrolled past the start edge (`offset > 0.5`).
    pub anchor_off_top: bool,
    pub anchor: Option<(RowKey, f64)>,
    #[doc(hidden)] pub anchor_offset: Option<f64>,
    /// The `El::virtual_rows_version` that `keys` came with.
    pub keys_version: Option<u64>,
    /// The `El::virtual_rows_prefix_version` that `keys` came with.
    pub keys_prefix_version: Option<u64>,
    /// Explicit `(start, end)` occlusion inset in points (`El::visible_rows_inset`).
    #[doc(hidden)] pub visible_inset: (f32, f32),
    /// The visible row range last sent to `El::on_visible_rows`.
    pub reported_visible: Option<Range<usize>>,
    /// The fully-visible row range last sent to `El::on_fully_visible_rows`.
    pub reported_fully_visible: Option<Range<usize>>,
    /// The detailed visible row ranges last sent to `El::on_visible_rows_detail`.
    pub reported_visible_detail: Option<crate::el::VisibleRows>,
    /// What the last applied commit mounted, for a memo holding this list to keep its nodes.
    pub mounted: Option<Mounted>,
    /// Incremental fill phase for deferred offscreen overscan rows (pinned and unpinned).
    #[doc(hidden)] pub overscan_fill: OverscanFill,
    /// Unhydrated Frame-0 prefix tail metadata (`None` once all `rows.count` keys are hydrated).
    #[doc(hidden)] pub prefix_bootstrap: Option<PrefixBootstrap>,
    /// Per-list one-shot hint set by `scroll_to_offsets` on the jumped viewport's virtual list(s)
    /// so `remount` can fill small indexed overscans without overriding unrelated sibling lists.
    #[doc(hidden)] pub instant_pose_fill: bool,
    #[doc(hidden)] pub keys_gen: u64,
    #[doc(hidden)] pub layout_gen: u64,
    #[doc(hidden)] pub last_committed_geom: Option<(u32, u64, u64, u32, u32, u32)>,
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
#[doc(hidden)] pub struct Mounted {
    range: Range<usize>,
    col_range: Range<usize>,
    pad_left_grid_bits: u32,
    pad_right_grid_bits: u32,
    pinned_headers: PinnedHeaders,
    pinned_tops: PinnedSlot<f64>,
    before: f64,
    after: f64,
    layout_origin: f64,
    tail_omitted: f64,
    pad_start: f32,
    pad_end: f32,
    horizontal: bool,
    grid_cols: usize,
    grid_full_row_w_bits: u32,
}

impl Mounted {
    #[doc(hidden)] pub fn of(v: &VirtualList) -> Self {
        Mounted {
            range: v.range.clone(),
            col_range: v.col_range.clone(),
            pad_left_grid_bits: norm_f32_bits(v.pad_left_grid),
            pad_right_grid_bits: norm_f32_bits(v.pad_right_grid),
            pinned_headers: v.pinned_headers.clone(),
            pinned_tops: v.pinned_headers.map(|&h| f64::from(v.pad_top) + v.item_offset(h)),
            before: v.before_f64,
            after: v.after_f64,
            layout_origin: v.layout_origin,
            tail_omitted: v.tail_omitted,
            pad_start: v.pad_start(),
            pad_end: v.pad_end(),
            horizontal: v.horizontal,
            grid_cols: v.grid_cols,
            grid_full_row_w_bits: norm_f32_bits(v.grid_full_row_width()),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn matches_col_window(&self, v: &VirtualList) -> bool {
        self.grid_cols == v.grid_cols
            && self.col_range == v.col_range
            && self.pad_left_grid_bits == norm_f32_bits(v.pad_left_grid)
            && self.pad_right_grid_bits == norm_f32_bits(v.pad_right_grid)
    }

    #[inline]
    #[doc(hidden)] pub fn mounted_grid_cols(&self) -> usize {
        if self.grid_cols > 1
            && self.pinned_headers.is_empty()
            && !self.col_range.is_empty()
            && self.col_range.end <= self.grid_cols
            && (self.col_range.start > 0 || self.col_range.end < self.grid_cols)
        {
            self.col_range.len()
        } else {
            self.grid_cols.max(1)
        }
    }
}


/// How far ahead a virtual list keeps rows mounted by default, in viewports either side.
const OVERSCAN: f32 = 0.75;
/// Immediate overscan band (in viewports either side) hydrated before deferring the remaining
/// default tail (`IDLE_OVERSCAN..OVERSCAN`, or `IDLE_OVERSCAN..FAST_SCROLL_OVERSCAN` leading) on
/// un-overridden lists.
const IDLE_OVERSCAN: f32 = 0.5;
/// Leading-side overscan (in viewports) for un-overridden lists scrolling faster than
/// [`FAST_SCROLL_VEL_VP`] viewports per second.
const FAST_SCROLL_OVERSCAN: f32 = 1.0;
/// Trailing-side overscan (in viewports) kept behind an un-overridden fast-scrolling list.
const FAST_SCROLL_TRAILING: f32 = 0.25;
/// Trailing-side window-move edge (in viewports) while fast-scrolling, strictly below
/// [`FAST_SCROLL_TRAILING`] so `needs_mounted_window` cannot oscillate against the trailing edge.
const FAST_SCROLL_TRAILING_EDGE: f32 = 0.125;
/// Speed threshold (in viewports per second) above which un-overridden overscan shifts forward.
const FAST_SCROLL_VEL_VP: f32 = 2.5;
/// Maximum opt-in overscan (`El::virtual_overscan`), in viewports either side.
#[doc(hidden)] pub const MAX_OVERSCAN: f32 = 8.0;
/// An index-built list moves its window once the viewport comes this close to its edge.
const INDEXED_EDGE: f32 = 0.35;
/// An eager `El::virtualize` list moves its window once the viewport comes this close to its edge.
const EAGER_EDGE: f32 = 0.25;
/// Default horizontal overscan (in viewports either side) for 2D column-windowed grids.
const COL_OVERSCAN: f32 = 0.5;
/// Default horizontal window-move edge (in viewports either side) for 2D column-windowed grids.
const COL_EDGE: f32 = 0.25;
/// How much of an index-built list's overscan, in viewports per side, may be new in one commit
/// when the viewport reaches unmounted rows (fast drags, PageDown, jumps) or while a deferred
/// overscan fill (pinned or unpinned) is still completing. Rows past it mount over the next
/// frames, so a jump or a prepended page doesn't shape it all in one frame.
const INDEXED_BUDGET: f32 = 0.5;
/// Paced overscan budget, in viewports per side, for [`SelectBudget::Scroll`] when an already
/// settled list has every visible row covered (`!viewport_uncovered`) and ample buffer ahead:
/// spreads steady-state proactive lookahead refill across frames (~1–2 rows/frame).
const INDEXED_PACED_BUDGET: f32 = 0.15;
/// Initial offscreen overscan guard above the viewport (in viewports) on a freshly mounted or
/// restored bottom-pinned indexed list; remaining overscan fills on subsequent frames.
const PINNED_FIRST_GUARD: f32 = 0.05;
/// The fewest rows a list pinned to its end keeps mounted above the end when `El::virtual_overscan` is unset.
const PINNED_ROWS: usize = 32;
/// Minimum mounted content extent ceiling (points) for the default [`PINNED_ROWS`] floor.
/// Compact rows (up to 37.5 pt stride including gap) retain the full 32-row floor
/// (`32 * 37.5 = 1200 pt`), while taller rows stop once the mounted span reaches
/// `(viewport * (1.0 + overscan_vp())).max(1200.0)`.
const PINNED_FLOOR_MIN_PX: f64 = 1200.0;
/// Minimum per-frame point budget for [`SelectBudget::PinnedFill`] so tiny viewports still fill
/// their pixel-capped floor within `FILL_FRAMES` (12) without pausing for a resume timer.
const PINNED_FILL_MIN_BUDGET_PX: f64 = PINNED_FLOOR_MIN_PX / 8.0;

/// Clamps `(overscan, edge)` for `El::virtual_overscan`: returns `None` when either argument is
/// non-finite, clamps `overscan` to `0.0..=MAX_OVERSCAN`, and keeps `edge` strictly below
/// `overscan` when `overscan > 0.0` (or `0.0` when `overscan == 0.0`) so `needs_window` cannot
/// oscillate on consecutive frames.
#[doc(hidden)] pub fn clamp_virtual_overscan(overscan: f32, edge: f32) -> Option<(f32, f32)> {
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

/// Clamps `(start, end)` occlusion inset in points for `El::visible_rows_inset`: returns `None`
/// when either argument is non-finite, and clamps negative finite values (and `-0.0`) to `0.0`.
#[doc(hidden)] pub fn clamp_visible_rows_inset(start: f32, end: f32) -> Option<(f32, f32)> {
    if !start.is_finite() || !end.is_finite() {
        return None;
    }
    Some((if start <= 0.0 { 0.0 } else { start }, if end <= 0.0 { 0.0 } else { end }))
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

    /// Whether this list still holds a Frame-0 prefix subset of keys awaiting full hydration.
    #[inline]
    #[doc(hidden)] pub fn has_unhydrated_prefix(&self) -> bool {
        self.prefix_bootstrap.is_some()
    }

    /// Full logical item count, preserving the true `rows.count` during Frame-0 prefix bootstrap.
    #[inline]
    #[doc(hidden)] pub fn logical_item_count(&self) -> usize {
        self.prefix_bootstrap.as_ref().map_or(self.keys.len(), |p| p.total_items)
    }

    /// The rows' extent, their padding (and any unhydrated Frame-0 uniform tail) included.
    #[doc(hidden)] pub fn extent(&self) -> f64 {
        let tail = self.prefix_bootstrap.as_ref().map_or(0.0, |p| p.tail_extent);
        f64::from(self.pad_start()) + self.prefix(self.row_count()) + tail + f64::from(self.pad_end())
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

    #[doc(hidden)] pub fn set_overscan(&mut self, override_vp: Option<(f32, f32)>) -> bool {
        let changed = self.overscan_override != override_vp;
        self.overscan_override = override_vp;
        if changed { self.layout_gen = self.layout_gen.wrapping_add(1); }
        changed
    }

    /// Updates [`Self::last_scroll_vel`] (mapping non-finite values to `0.0`) and bumps
    /// `layout_gen` only when an un-overridden list changes its active directional overscan band.
    #[inline]
    #[doc(hidden)] pub fn set_scroll_vel(&mut self, vel: f32) {
        let next = if vel.is_finite() { vel } else { 0.0 };
        let prev = self.overscan_sides_vp();
        self.last_scroll_vel = next;
        if self.overscan_override.is_none() && self.overscan_sides_vp() != prev {
            self.layout_gen = self.layout_gen.wrapping_add(1);
        }
    }

    #[inline(always)]
    #[doc(hidden)]
    pub fn set_keep_mounted_up_to(&mut self, cap: u32) -> bool {
        if self.keep_mounted_up_to == cap {
            return false;
        }
        self.keep_mounted_up_to = cap;
        self.layout_gen = self.layout_gen.wrapping_add(1);
        true
    }

    /// Whether `keep_mounted_up_to` is active for this list (`cap > 0 && logical_items <= cap`).
    #[inline(always)]
    #[doc(hidden)]
    pub fn keeps_all_mounted(&self) -> bool {
        let cap = self.keep_mounted_up_to;
        cap != 0 && self.logical_item_count() <= cap as usize
    }

    /// Whether `keep_mounted_up_to` applies to `total_items` (`cap > 0 && total_items <= cap`).
    #[inline(always)]
    #[doc(hidden)]
    pub fn keeps_all_mounted_for(&self, total_items: usize) -> bool {
        let cap = self.keep_mounted_up_to;
        cap != 0 && total_items <= cap as usize
    }

    #[doc(hidden)] pub fn set_fill_mode(&mut self, mode: VirtualFill) -> bool {
        let changed = self.fill_mode != mode;
        self.fill_mode = mode;
        if changed { self.layout_gen = self.layout_gen.wrapping_add(1); }
        changed
    }

    #[inline]
    #[doc(hidden)] pub fn fill_mode(&self) -> VirtualFill {
        self.fill_mode
    }

    #[doc(hidden)] pub fn set_visible_inset(&mut self, inset: Option<(f32, f32)>) {
        let next = inset.unwrap_or((0.0, 0.0));
        if self.visible_inset.0.to_bits() != next.0.to_bits()
            || self.visible_inset.1.to_bits() != next.1.to_bits()
        {
            self.visible_inset = next;
            self.layout_gen = self.layout_gen.wrapping_add(1);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn clear_reported_visible(&mut self) {
        self.reported_visible = None;
        self.reported_fully_visible = None;
        self.reported_visible_detail = None;
    }

    #[inline]
    #[doc(hidden)] pub fn is_mounted(&self, index: usize) -> bool {
        if self.range.contains(&index) {
            return !self.is_col_windowed() || self.col_range.contains(&(index % self.grid_cols));
        }
        self.pinned_headers.contains(index)
    }

    /// Every mounted row in document order.
    #[inline]
    #[doc(hidden)] pub fn mounted_indices(&self) -> impl Iterator<Item = usize> + Clone + use<> {
        let cols = if self.is_col_windowed() { self.grid_cols } else { 0 };
        Self::mounted_indices_of(&self.pinned_headers, self.range.clone(), cols, self.col_range.clone())
    }

    #[inline]
    #[doc(hidden)] pub fn overscan_vp(&self) -> f32 {
        self.overscan_override.map_or(OVERSCAN, |(o, _)| o)
    }

    #[inline]
    #[doc(hidden)] pub fn edge_vp(&self) -> f32 {
        self.overscan_override.map_or(if self.indexed { INDEXED_EDGE } else { EAGER_EDGE }, |(_, e)| e)
    }

    #[inline]
    #[doc(hidden)] pub fn pinned_rows(&self) -> usize {
        if self.overscan_override.is_some() { 0 } else { PINNED_ROWS }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    pub fn set_height(&mut self, key: &str, height: f32) {
        let Some(i) = self.index_of(key) else { return };
        self.set_measured_slot(i, Some(height));
        if height.is_finite() {
            self.extents.set_extent(i, f64::from(height));
        } else {
            self.sync_row_extent(i);
        }
        self.finish_reconcile_if_clean();
    }

    /// The furthest the rows can scroll: their extent less the viewport.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn max_offset(&self) -> f64 {
        (self.extent() - f64::from(self.viewport)).max(0.0)
    }

    /// The furthest camera offset along this list's axis that keeps content in view: includes
    /// trailing scrollport content (`self.tail`) for nested or shared-viewport lists so window
    /// queries and anchors do not clamp short nested lists to `0.0`.
    #[inline]
    #[doc(hidden)] pub fn camera_max_offset(&self) -> f64 {
        let tail = if self.nested || !self.sole_scroll_child { self.tail } else { 0.0 };
        let end_inset = f64::from(self.viewport_end_inset.max(0.0));
        (self.extent() + tail + end_inset - f64::from(self.viewport)).max(0.0)
    }

    /// The item index whose row span contains `pos_in_list` (points from the list's start,
    /// including `pad_start`), clamped to `0..keys.len()`. `None` when the list is empty.
    pub fn row_at(&self, pos_in_list: f64) -> Option<usize> {
        if self.row_count() == 0 { return None; }
        let (idx, _) = self.extents.index_at_offset_with_pad(self.pad_start_f64(), pos_in_list);
        Some(self.first_item_of_row(idx).min(self.keys.len() - 1))
    }

    /// Releases pooled splice scratch buffers, the cached grid style, and `row_reads` slack
    /// while idle or parked.
    #[doc(hidden)] pub fn rest(&mut self) {
        self.splice_scratch.rest();
        self.grid_style_cache.0 = None;
        self.row_reads.shrink_to_fit();
    }

    /// Applies `Display::Grid` column tracks and vertical window padding to `style`, reusing the
    /// cached `Rc<ColdStyle::Full>` across frames whenever `(base_style, cols, cell_w, pad_start,
    /// pad_end)` matches so `LayoutStore::sync_node` hits `Rc::ptr_eq` with zero allocation.
    #[doc(hidden)] pub fn apply_grid_style(
        &mut self,
        style: &mut rune_layout::CompactStyle,
        cols: usize,
        cell_w: f32,
        pad_start: f32,
        pad_end: f32,
    ) {
        let cell_w_bits = cell_w.to_bits();
        let pad_start_bits = pad_start.to_bits();
        let pad_end_bits = pad_end.to_bits();
        let pad_x = (self.pad_left_grid != 0.0 || self.pad_right_grid != 0.0).then(|| {
            let pl = self.pad_left + self.pad_left_grid;
            let pr = self.pad_right + self.pad_right_grid;
            (pl, pr, pl.to_bits(), pr.to_bits())
        });
        let pad_x_bits = pad_x.map(|(_, _, l, r)| (l, r));
        if let Some(cache) = self.grid_style_cache.0.as_mut()
            && cache.cols == cols
            && cache.cell_w_bits == cell_w_bits
            && cache.pad_x_bits.is_some() == pad_x_bits.is_some()
            && cache.base == *style
        {
            if cache.pad_start_bits != pad_start_bits || cache.pad_end_bits != pad_end_bits {
                cache.resolved.set_pad_top(pad_start);
                cache.resolved.set_pad_bottom(pad_end);
                cache.pad_start_bits = pad_start_bits;
                cache.pad_end_bits = pad_end_bits;
            }
            if let Some((pl, pr, pl_bits, pr_bits)) = pad_x
                && cache.pad_x_bits != Some((pl_bits, pr_bits))
            {
                cache.resolved.set_pad_left(pl);
                cache.resolved.set_pad_right(pr);
                cache.pad_x_bits = Some((pl_bits, pr_bits));
            }
            *style = cache.resolved.clone();
            return;
        }
        let base = style.clone();
        let tracks = vec![(cell_w, 0.0); cols];
        style.set_grid_columns(&tracks);
        style.set_pad_top(pad_start);
        style.set_pad_bottom(pad_end);
        if let Some((pl, pr, _, _)) = pad_x {
            style.set_pad_left(pl);
            style.set_pad_right(pr);
        }
        self.grid_style_cache.0 = Some(Box::new(GridStyleCache {
            base,
            cols,
            cell_w_bits,
            pad_start_bits,
            pad_end_bits,
            pad_x_bits,
            resolved: style.clone(),
        }));
    }

    /// Hashes `self.keys[range]` identically to `<[RowKey] as Hash>::hash`.
    #[inline]
    #[doc(hidden)] pub fn hash_key_range(
        &self,
        range: std::ops::RangeInclusive<usize>,
        hasher: &mut impl std::hash::Hasher,
    ) {
        use std::hash::Hash as _;
        let (start, end) = (*range.start(), *range.end());
        if start > end {
            hasher.write_usize(0);
            return;
        }
        hasher.write_usize(end - start + 1);
        for i in start..=end {
            self.keys[i].hash(hasher);
        }
    }

    /// Computes an `FxHasher` digest of `self.keys[range]`, matching `hash_keys(&keys[range])`.
    #[inline]
    #[doc(hidden)] pub fn hash_keys_range(&self, range: std::ops::RangeInclusive<usize>) -> u64 {
        use std::hash::Hasher as _;
        let mut h = rune_core::fx::FxHasher::default();
        self.hash_key_range(range, &mut h);
        h.finish()
    }

    #[inline]
    #[doc(hidden)] pub fn take_splice_mid_keys(&mut self) -> Vec<RowKey> {
        let mut buf = std::mem::take(&mut self.splice_scratch.mid_keys);
        buf.clear();
        buf
    }

    #[inline]
    #[doc(hidden)] pub fn return_splice_mid_keys(&mut self, mut buf: Vec<RowKey>) {
        buf.clear();
        if buf.capacity() > 4096 {
            buf.shrink_to(256);
        }
        self.splice_scratch.mid_keys = buf;
    }
}

#[derive(Debug)]
struct GridStyleCache {
    base: rune_layout::CompactStyle,
    cols: usize,
    cell_w_bits: u32,
    pad_start_bits: u32,
    pad_end_bits: u32,
    pad_x_bits: Option<(u32, u32)>,
    resolved: rune_layout::CompactStyle,
}

#[derive(Debug, Default)]
#[doc(hidden)] pub struct GridStyleCacheSlot(Option<Box<GridStyleCache>>);

impl Clone for GridStyleCacheSlot {
    #[inline]
    fn clone(&self) -> Self {
        Self(None)
    }
}

impl GridStyleCacheSlot {
    /// Counts only the uniquely owned `Box<GridStyleCache>` wrapper: `resolved`'s shared
    /// `Rc<ColdStyle>` is already accounted by `LayoutStore::storage_stats` (`rune.runtime.layout`),
    /// and `base` is either inline or shared with the originating element/memo.
    #[inline]
    #[doc(hidden)] pub fn estimated_bytes(&self) -> usize {
        self.0.as_ref().map_or(0, |_| size_of::<GridStyleCache>())
    }
}



#[cfg(test)]
mod extent_index_tests;

#[cfg(test)]
mod heights_tests;
#[cfg(test)]
mod keep_mounted_tests;



#[cfg(test)]
mod overscan_tests;





#[cfg(test)]
mod precision_tests;



#[cfg(test)]
mod tests;
