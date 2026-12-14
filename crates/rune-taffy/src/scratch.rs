//! Reusable stack-indexed scratch arenas and shared CSS alignment/overflow helpers for
//! [`crate::flex`] and [`crate::grid`], tracked on a `procwatch::Gauge::heap` lease.

#![forbid(unsafe_code)]

use core::fmt;
use core::mem::size_of;
use core::ops::Add;

use taffy::geometry::{AbsoluteAxis, AbstractAxis, Point, Rect, Size};
use taffy::style::{
    AlignContent, AlignContentKeyword, AlignItems, AlignItemsKeyword, AlignSelf, AlignmentSafety,
    AvailableSpace, BoxSizing, CompactLength, Contain, Dimension, FlexDirection, FlexWrap,
    LengthPercentage, LengthPercentageAuto, MaxTrackSizingFunction, MinTrackSizingFunction,
    Overflow, Position,
};
use taffy::tree::{NodeId, OofCandidates};

/// Rust-heap breakdown gauge for retained Flexbox and Grid solver scratch arenas.
pub(crate) static SCRATCH_GAUGE: procwatch::Gauge = procwatch::Gauge::heap("rune.taffy.scratch");

/// Intermediate state for one in-flow flex item inside [`SolverScratch::flex_items`].
#[derive(Debug)]
pub(crate) struct FlexItem {
    pub(crate) node: NodeId,
    pub(crate) order: u32,
    pub(crate) size: Size<Option<f32>>,
    pub(crate) size_style: Size<Dimension>,
    pub(crate) min_size: Size<Option<f32>>,
    pub(crate) max_size: Size<Option<f32>>,
    pub(crate) aspect_ratio: Option<f32>,
    pub(crate) align_self: AlignSelf,
    pub(crate) overflow: Point<Overflow>,
    pub(crate) contain: Contain,
    pub(crate) scrollbar_width: f32,
    pub(crate) flex_shrink: f32,
    pub(crate) flex_grow: f32,
    pub(crate) flex_basis_is_definite: bool,
    pub(crate) resolved_minimum_main_size: f32,
    pub(crate) relative_inset: Size<f32>,
    pub(crate) margin: Rect<f32>,
    pub(crate) margin_is_auto: Rect<bool>,
    pub(crate) padding: Rect<f32>,
    pub(crate) border: Rect<f32>,
    pub(crate) flex_basis: f32,
    pub(crate) inner_flex_basis: f32,
    pub(crate) violation: f32,
    pub(crate) frozen: bool,
    pub(crate) content_flex_fraction: f32,
    pub(crate) hypothetical_inner_size: Size<f32>,
    pub(crate) hypothetical_outer_size: Size<f32>,
    pub(crate) target_size: Size<f32>,
    pub(crate) outer_target_size: Size<f32>,
    pub(crate) baseline: f32,
    pub(crate) offset_main: f32,
    pub(crate) offset_cross: f32,
    pub(crate) oof_candidates: OofCandidates,
}

impl FlexItem {
    #[inline(always)]
    pub(crate) fn is_scroll_container(&self) -> bool {
        self.overflow.x.is_scroll_container() | self.overflow.y.is_scroll_container()
    }

    #[inline(always)]
    pub(crate) fn participates_in_baseline_alignment(&self, dir: FlexDirection) -> bool {
        self.align_self == AlignSelf::BASELINE
            && !self.margin_is_auto.cross_start(dir)
            && !self.margin_is_auto.cross_end(dir)
    }
}

/// Contiguous sub-range of [`SolverScratch::flex_items`] forming one flex line.
#[derive(Debug, Clone, Copy)]
pub(crate) struct FlexLineRange {
    pub(crate) start: u32,
    pub(crate) end: u32,
    pub(crate) cross_size: f32,
    pub(crate) offset_cross: f32,
}

/// Track entry (content track at odd indices, gutter at even indices) for [`crate::grid`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct FastTrack {
    pub(crate) min: MinTrackSizingFunction,
    pub(crate) max: MaxTrackSizingFunction,
    pub(crate) base_size: f32,
    pub(crate) growth_limit: f32,
    pub(crate) growth_limit_planned_increase: f32,
    pub(crate) item_incurred_increase: f32,
    pub(crate) offset: f32,
    pub(crate) is_gutter: bool,
}

impl FastTrack {
    #[inline(always)]
    pub(crate) fn gutter(size: LengthPercentage) -> Self {
        Self {
            min: MinTrackSizingFunction::from(size),
            max: MaxTrackSizingFunction::from(size),
            base_size: 0.0,
            growth_limit: 0.0,
            growth_limit_planned_increase: 0.0,
            item_incurred_increase: 0.0,
            offset: 0.0,
            is_gutter: true,
        }
    }

    #[inline(always)]
    pub(crate) fn track(min: MinTrackSizingFunction, max: MaxTrackSizingFunction) -> Self {
        Self {
            min,
            max,
            base_size: 0.0,
            growth_limit: 0.0,
            growth_limit_planned_increase: 0.0,
            item_incurred_increase: 0.0,
            offset: 0.0,
            is_gutter: false,
        }
    }

    #[inline(always)]
    pub(crate) fn is_flexible(&self) -> bool {
        self.max.is_fr()
    }

    #[inline(always)]
    pub(crate) fn flex_factor(&self) -> f32 {
        let raw = self.max.into_raw();
        if raw.is_fr() { raw.value() } else { 0.0 }
    }

    #[inline(always)]
    pub(crate) fn has_intrinsic_sizing_function(&self) -> bool {
        self.min.is_intrinsic() || self.max.is_intrinsic()
    }
}

/// Placed 1x1 grid item inside [`SolverScratch::grid_items`].
#[derive(Debug, Clone, Copy)]
pub(crate) struct FastGridItem {
    pub(crate) node: NodeId,
    pub(crate) order: u32,
    /// Content track index in `grid_cols` (odd index `2 * c + 1`).
    pub(crate) col_track: u32,
    /// Content track index in `grid_rows` (odd index `2 * r + 1`).
    pub(crate) row_track: u32,
    pub(crate) size: Size<Dimension>,
    pub(crate) min_size: Size<LengthPercentageAuto>,
    pub(crate) max_size: Size<LengthPercentageAuto>,
    pub(crate) padding: Rect<LengthPercentage>,
    pub(crate) border: Rect<LengthPercentage>,
    pub(crate) margin: Rect<LengthPercentageAuto>,
    pub(crate) overflow: Point<Overflow>,
    pub(crate) contain: Contain,
    pub(crate) scrollbar_width: f32,
    pub(crate) box_sizing: BoxSizing,
    pub(crate) position: Position,
    pub(crate) justify_self: AlignSelf,
    pub(crate) align_self: AlignSelf,
    pub(crate) min_content_cache: Size<Option<f32>>,
    pub(crate) max_content_cache: Size<Option<f32>>,
    pub(crate) minimum_cache: Size<Option<f32>>,
    pub(crate) known_dims_cache: Option<(Size<Option<f32>>, Size<Option<f32>>)>,
    pub(crate) y_position: f32,
    pub(crate) height: f32,
}

/// Stack-indexed scratch arenas shared across recursive Flexbox and Grid layout passes.
///
/// Each recursive container records `(base..)` on entry and truncates back to `base` before
/// returning, so warm resizes allocate zero heap memory. Retained capacity is tracked on
/// [`SCRATCH_GAUGE`] and released on `trim(idle_rest)`.
pub(crate) struct SolverScratch {
    pub(crate) flex_items: Vec<FlexItem>,
    pub(crate) flex_lines: Vec<FlexLineRange>,
    pub(crate) flex_unfrozen: Vec<u32>,
    pub(crate) grid_cols: Vec<FastTrack>,
    pub(crate) grid_rows: Vec<FastTrack>,
    pub(crate) grid_items: Vec<FastGridItem>,
    pub(crate) grid_occ: Vec<u64>,
    peak_flex_items: usize,
    peak_flex_lines: usize,
    pub(crate) peak_flex_unfrozen: usize,
    peak_grid_cols: usize,
    peak_grid_rows: usize,
    peak_grid_items: usize,
    peak_grid_occ: usize,
    lease: procwatch::Lease,
}

impl Default for SolverScratch {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Clone for SolverScratch {
    #[inline]
    fn clone(&self) -> Self {
        // Scratch buffers are always empty between layout passes; cloning starts empty with 0 bytes.
        Self::new()
    }
}

impl fmt::Debug for SolverScratch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SolverScratch")
            .field("flex_items_cap", &self.flex_items.capacity())
            .field("flex_lines_cap", &self.flex_lines.capacity())
            .field("flex_unfrozen_cap", &self.flex_unfrozen.capacity())
            .field("grid_cols_cap", &self.grid_cols.capacity())
            .field("grid_rows_cap", &self.grid_rows.capacity())
            .field("grid_items_cap", &self.grid_items.capacity())
            .field("grid_occ_cap", &self.grid_occ.capacity())
            .field("leased_bytes", &self.lease.bytes())
            .finish()
    }
}

#[inline]
fn shrink_scratch_vec<T>(vec: &mut Vec<T>, peak: &mut usize, active_floor: usize) {
    vec.clear();
    let keep = if *peak == 0 {
        0
    } else {
        peak.saturating_mul(2).max(active_floor)
    };
    if keep == 0 {
        if vec.capacity() > 0 {
            *vec = Vec::new();
        }
    } else if vec.capacity() > keep {
        vec.shrink_to(keep);
    }
    *peak = 0;
}

impl SolverScratch {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            flex_items: Vec::new(),
            flex_lines: Vec::new(),
            flex_unfrozen: Vec::new(),
            grid_cols: Vec::new(),
            grid_rows: Vec::new(),
            grid_items: Vec::new(),
            grid_occ: Vec::new(),
            peak_flex_items: 0,
            peak_flex_lines: 0,
            peak_flex_unfrozen: 0,
            peak_grid_cols: 0,
            peak_grid_rows: 0,
            peak_grid_items: 0,
            peak_grid_occ: 0,
            lease: procwatch::Lease::empty(&SCRATCH_GAUGE),
        }
    }

    #[inline(always)]
    pub(crate) fn note_flex_peaks(&mut self) {
        self.peak_flex_items = self.peak_flex_items.max(self.flex_items.len());
        self.peak_flex_lines = self.peak_flex_lines.max(self.flex_lines.len());
        self.peak_flex_unfrozen = self.peak_flex_unfrozen.max(self.flex_unfrozen.len());
    }

    #[inline(always)]
    pub(crate) fn note_grid_peaks(&mut self) {
        self.peak_grid_cols = self.peak_grid_cols.max(self.grid_cols.len());
        self.peak_grid_rows = self.peak_grid_rows.max(self.grid_rows.len());
        self.peak_grid_items = self.peak_grid_items.max(self.grid_items.len());
        self.peak_grid_occ = self.peak_grid_occ.max(self.grid_occ.len());
    }

    /// Total allocated Rust-heap capacity held by all scratch arenas in bytes.
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        self.flex_items.capacity() * size_of::<FlexItem>()
            + self.flex_lines.capacity() * size_of::<FlexLineRange>()
            + self.flex_unfrozen.capacity() * size_of::<u32>()
            + (self.grid_cols.capacity() + self.grid_rows.capacity()) * size_of::<FastTrack>()
            + self.grid_items.capacity() * size_of::<FastGridItem>()
            + self.grid_occ.capacity() * size_of::<u64>()
    }

    /// Synchronizes the `rune.taffy.scratch` `procwatch::Gauge::heap` lease with current capacity.
    #[inline]
    pub(crate) fn sync_gauge(&mut self) {
        let bytes = self.heap_bytes();
        self.lease.set(bytes);
    }

    /// Releases excess capacity (`idle_rest = false`) or drops every arena to 0 bytes
    /// (`idle_rest = true`) and updates the heap gauge lease.
    pub(crate) fn trim(&mut self, idle_rest: bool) {
        if idle_rest {
            self.flex_items = Vec::new();
            self.flex_lines = Vec::new();
            self.flex_unfrozen = Vec::new();
            self.grid_cols = Vec::new();
            self.grid_rows = Vec::new();
            self.grid_items = Vec::new();
            self.grid_occ = Vec::new();
            self.peak_flex_items = 0;
            self.peak_flex_lines = 0;
            self.peak_flex_unfrozen = 0;
            self.peak_grid_cols = 0;
            self.peak_grid_rows = 0;
            self.peak_grid_items = 0;
            self.peak_grid_occ = 0;
        } else {
            shrink_scratch_vec(&mut self.flex_items, &mut self.peak_flex_items, 64);
            shrink_scratch_vec(&mut self.flex_lines, &mut self.peak_flex_lines, 16);
            shrink_scratch_vec(&mut self.flex_unfrozen, &mut self.peak_flex_unfrozen, 32);
            shrink_scratch_vec(&mut self.grid_cols, &mut self.peak_grid_cols, 32);
            shrink_scratch_vec(&mut self.grid_rows, &mut self.peak_grid_rows, 32);
            shrink_scratch_vec(&mut self.grid_items, &mut self.peak_grid_items, 64);
            shrink_scratch_vec(&mut self.grid_occ, &mut self.peak_grid_occ, 16);
        }
        self.sync_gauge();
    }
}

// ---------------------------------------------------------------------------
// Shared CSS Flexbox & Grid math / alignment / overflow helpers
// (Mirrors taffy 0.15.0 `compute::common::*` using only public Taffy APIs.)
// ---------------------------------------------------------------------------

#[inline(always)]
pub(crate) fn no_calc(_val: *const (), _basis: f32) -> f32 {
    0.0
}

#[inline(always)]
pub(crate) fn dir_is_row(dir: FlexDirection) -> bool {
    matches!(dir, FlexDirection::Row | FlexDirection::RowReverse)
}

#[inline(always)]
pub(crate) fn dir_is_column(dir: FlexDirection) -> bool {
    matches!(dir, FlexDirection::Column | FlexDirection::ColumnReverse)
}

#[inline(always)]
pub(crate) fn dir_is_reverse(dir: FlexDirection) -> bool {
    matches!(dir, FlexDirection::RowReverse | FlexDirection::ColumnReverse)
}

#[inline(always)]
pub(crate) fn dir_main_axis(dir: FlexDirection) -> AbsoluteAxis {
    if dir_is_row(dir) {
        AbsoluteAxis::Horizontal
    } else {
        AbsoluteAxis::Vertical
    }
}

#[inline(always)]
pub(crate) fn dir_cross_axis(dir: FlexDirection) -> AbsoluteAxis {
    if dir_is_row(dir) {
        AbsoluteAxis::Vertical
    } else {
        AbsoluteAxis::Horizontal
    }
}

#[inline(always)]
pub(crate) fn wrap_is_multi_line(wrap: FlexWrap) -> bool {
    wrap != FlexWrap::NoWrap
}

#[inline(always)]
pub(crate) fn wrap_is_reverse(wrap: FlexWrap) -> bool {
    matches!(wrap, FlexWrap::WrapReverse)
}

#[inline(always)]
pub(crate) fn overflow_auto_min(overflow: Overflow) -> Option<f32> {
    if overflow.is_scroll_container() {
        Some(0.0)
    } else {
        None
    }
}

#[inline(always)]
pub(crate) fn sum_axis_gaps(gap: f32, num_items: usize) -> f32 {
    if num_items <= 1 {
        0.0
    } else {
        gap * (num_items - 1) as f32
    }
}

pub(crate) trait SizeAxisExt<T> {
    fn main_axis(self, dir: FlexDirection) -> T;
    fn cross_axis(self, dir: FlexDirection) -> T;
    fn set_main_axis(&mut self, dir: FlexDirection, value: T);
    fn set_cross_axis(&mut self, dir: FlexDirection, value: T);
    fn with_main_axis(self, dir: FlexDirection, value: T) -> Self;
    fn with_cross_axis(self, dir: FlexDirection, value: T) -> Self;
    fn get_abstract(self, axis: AbstractAxis) -> T;
    fn set_abstract(&mut self, axis: AbstractAxis, value: T);
    fn with_abstract(self, axis: AbstractAxis, value: T) -> Self;
}

impl<T> SizeAxisExt<T> for Size<T> {
    #[inline(always)]
    fn main_axis(self, dir: FlexDirection) -> T {
        if dir_is_row(dir) { self.width } else { self.height }
    }
    #[inline(always)]
    fn cross_axis(self, dir: FlexDirection) -> T {
        if dir_is_row(dir) { self.height } else { self.width }
    }
    #[inline(always)]
    fn set_main_axis(&mut self, dir: FlexDirection, value: T) {
        if dir_is_row(dir) { self.width = value; } else { self.height = value; }
    }
    #[inline(always)]
    fn set_cross_axis(&mut self, dir: FlexDirection, value: T) {
        if dir_is_row(dir) { self.height = value; } else { self.width = value; }
    }
    #[inline(always)]
    fn with_main_axis(mut self, dir: FlexDirection, value: T) -> Self {
        self.set_main_axis(dir, value);
        self
    }
    #[inline(always)]
    fn with_cross_axis(mut self, dir: FlexDirection, value: T) -> Self {
        self.set_cross_axis(dir, value);
        self
    }
    #[inline(always)]
    fn get_abstract(self, axis: AbstractAxis) -> T {
        match axis {
            AbstractAxis::Inline => self.width,
            AbstractAxis::Block => self.height,
        }
    }
    #[inline(always)]
    fn set_abstract(&mut self, axis: AbstractAxis, value: T) {
        match axis {
            AbstractAxis::Inline => self.width = value,
            AbstractAxis::Block => self.height = value,
        }
    }
    #[inline(always)]
    fn with_abstract(mut self, axis: AbstractAxis, value: T) -> Self {
        self.set_abstract(axis, value);
        self
    }
}

pub(crate) trait RectAxisExt<T> {
    fn main_start(&self, dir: FlexDirection) -> T;
    fn main_end(&self, dir: FlexDirection) -> T;
    fn cross_start(&self, dir: FlexDirection) -> T;
    fn cross_end(&self, dir: FlexDirection) -> T;
    fn zip_with_size<R, U>(self, size: Size<U>, f: impl Fn(T, U) -> R) -> Rect<R>
    where
        U: Copy;
}

impl<T: Copy> RectAxisExt<T> for Rect<T> {
    #[inline(always)]
    fn main_start(&self, dir: FlexDirection) -> T {
        if dir_is_row(dir) { self.left } else { self.top }
    }
    #[inline(always)]
    fn main_end(&self, dir: FlexDirection) -> T {
        if dir_is_row(dir) { self.right } else { self.bottom }
    }
    #[inline(always)]
    fn cross_start(&self, dir: FlexDirection) -> T {
        if dir_is_row(dir) { self.top } else { self.left }
    }
    #[inline(always)]
    fn cross_end(&self, dir: FlexDirection) -> T {
        if dir_is_row(dir) { self.bottom } else { self.right }
    }
    #[inline(always)]
    fn zip_with_size<R, U>(self, size: Size<U>, f: impl Fn(T, U) -> R) -> Rect<R>
    where
        U: Copy,
    {
        Rect {
            left: f(self.left, size.width),
            right: f(self.right, size.width),
            top: f(self.top, size.height),
            bottom: f(self.bottom, size.height),
        }
    }
}

pub(crate) trait RectAxisSumExt<U> {
    fn main_axis_sum(&self, dir: FlexDirection) -> U;
    fn cross_axis_sum(&self, dir: FlexDirection) -> U;
}

impl<T: Copy + Add<Output = U>, U> RectAxisSumExt<U> for Rect<T> {
    #[inline(always)]
    fn main_axis_sum(&self, dir: FlexDirection) -> U {
        if dir_is_row(dir) {
            self.horizontal_axis_sum()
        } else {
            self.vertical_axis_sum()
        }
    }
    #[inline(always)]
    fn cross_axis_sum(&self, dir: FlexDirection) -> U {
        if dir_is_row(dir) {
            self.vertical_axis_sum()
        } else {
            self.horizontal_axis_sum()
        }
    }
}

pub(crate) trait PointAxisExt<T> {
    fn main_axis(self, dir: FlexDirection) -> T;
    fn cross_axis(self, dir: FlexDirection) -> T;
}

impl<T> PointAxisExt<T> for Point<T> {
    #[inline(always)]
    fn main_axis(self, dir: FlexDirection) -> T {
        if dir_is_row(dir) { self.x } else { self.y }
    }
    #[inline(always)]
    fn cross_axis(self, dir: FlexDirection) -> T {
        if dir_is_row(dir) { self.y } else { self.x }
    }
}

pub(crate) enum SizingKeywordResolution {
    Measure(AvailableSpace),
    Exact(f32),
}

#[inline]
pub(crate) fn resolve_sizing_keyword(
    style: Dimension,
    stretch_size: Option<f32>,
    percent_resolution_basis: Option<f32>,
) -> Option<SizingKeywordResolution> {
    match style.tag() {
        CompactLength::MIN_CONTENT_TAG => {
            Some(SizingKeywordResolution::Measure(AvailableSpace::MinContent))
        }
        CompactLength::MAX_CONTENT_TAG => {
            Some(SizingKeywordResolution::Measure(AvailableSpace::MaxContent))
        }
        CompactLength::FIT_CONTENT_PX_TAG => Some(SizingKeywordResolution::Measure(
            AvailableSpace::Definite(style.value()),
        )),
        CompactLength::FIT_CONTENT_PERCENT_TAG => percent_resolution_basis.map(|basis| {
            SizingKeywordResolution::Measure(AvailableSpace::Definite(basis * style.value()))
        }),
        CompactLength::FIT_CONTENT_KEYWORD_TAG => stretch_size
            .map(|size| SizingKeywordResolution::Measure(AvailableSpace::Definite(size))),
        CompactLength::STRETCH_TAG => stretch_size.map(SizingKeywordResolution::Exact),
        _ => None,
    }
}

#[inline]
pub(crate) fn resolve_self_alignment_safety(
    alignment: AlignItems,
    overflows: bool,
) -> AlignItemsKeyword {
    if matches!(alignment.safety, AlignmentSafety::Safe) && overflows {
        AlignItemsKeyword::Start
    } else {
        alignment.keyword
    }
}

#[inline]
pub(crate) fn apply_alignment_fallback(
    free_space: f32,
    num_items: usize,
    alignment_mode: AlignContent,
) -> AlignContentKeyword {
    debug_assert!(
        alignment_mode.keyword != AlignContentKeyword::Normal,
        "normal must be resolved before computing content alignment"
    );
    let mut keyword = match alignment_mode.keyword {
        AlignContentKeyword::Normal => AlignContentKeyword::Stretch,
        keyword => keyword,
    };
    let mut is_safe = matches!(alignment_mode.safety, AlignmentSafety::Safe);

    if num_items <= 1 || free_space <= 0.0 {
        (keyword, is_safe) = match keyword {
            AlignContentKeyword::Stretch | AlignContentKeyword::SpaceBetween => {
                (AlignContentKeyword::FlexStart, true)
            }
            AlignContentKeyword::SpaceAround | AlignContentKeyword::SpaceEvenly => {
                (AlignContentKeyword::Center, true)
            }
            other => (other, is_safe),
        };
    }

    if free_space <= 0.0 && is_safe {
        keyword = AlignContentKeyword::Start;
    }

    keyword
}

#[inline]
pub(crate) fn compute_alignment_offset(
    free_space: f32,
    num_items: usize,
    gap: f32,
    alignment_mode: AlignContentKeyword,
    layout_is_flex_reversed: bool,
    is_first: bool,
) -> f32 {
    if is_first {
        match alignment_mode {
            AlignContentKeyword::Start => 0.0,
            AlignContentKeyword::FlexStart => {
                if layout_is_flex_reversed {
                    free_space
                } else {
                    0.0
                }
            }
            AlignContentKeyword::End => free_space,
            AlignContentKeyword::FlexEnd => {
                if layout_is_flex_reversed {
                    0.0
                } else {
                    free_space
                }
            }
            AlignContentKeyword::Center => free_space / 2.0,
            AlignContentKeyword::Normal | AlignContentKeyword::Stretch => 0.0,
            AlignContentKeyword::SpaceBetween => 0.0,
            AlignContentKeyword::SpaceAround => {
                if free_space >= 0.0 {
                    (free_space / num_items as f32) / 2.0
                } else {
                    free_space / 2.0
                }
            }
            AlignContentKeyword::SpaceEvenly => {
                if free_space >= 0.0 {
                    free_space / (num_items + 1) as f32
                } else {
                    free_space / 2.0
                }
            }
        }
    } else {
        let free_space = free_space.max(0.0);
        gap + match alignment_mode {
            AlignContentKeyword::Start
            | AlignContentKeyword::FlexStart
            | AlignContentKeyword::End
            | AlignContentKeyword::FlexEnd
            | AlignContentKeyword::Center
            | AlignContentKeyword::Normal
            | AlignContentKeyword::Stretch => 0.0,
            AlignContentKeyword::SpaceBetween => free_space / (num_items - 1) as f32,
            AlignContentKeyword::SpaceAround => free_space / num_items as f32,
            AlignContentKeyword::SpaceEvenly => free_space / (num_items + 1) as f32,
        }
    }
}

#[inline(always)]
pub(crate) fn compute_scrollable_overflow_contribution(
    location: Point<f32>,
    size: Size<f32>,
    scrollable_overflow_rect: Rect<f32>,
    overflow: Point<Overflow>,
    contain: Contain,
    parent_is_scroll_container: bool,
) -> Rect<f32> {
    let is_scroll_container = overflow.x.is_scroll_container() || overflow.y.is_scroll_container();
    let overflow_is_contained = contain.contains_scrollable_overflow();
    let propagates = Point {
        x: !is_scroll_container && !overflow_is_contained && overflow.x == Overflow::Visible,
        y: !is_scroll_container && !overflow_is_contained && overflow.y == Overflow::Visible,
    };
    let end_extent = Size {
        width: if propagates.x {
            size.width.max(scrollable_overflow_rect.right)
        } else {
            size.width
        },
        height: if propagates.y {
            size.height.max(scrollable_overflow_rect.bottom)
        } else {
            size.height
        },
    };
    if end_extent.width <= 0.0 || end_extent.height <= 0.0 {
        return Rect::ZERO;
    }
    let start_extent = Point {
        x: if propagates.x {
            0.0_f32.min(scrollable_overflow_rect.left)
        } else {
            0.0
        },
        y: if propagates.y {
            0.0_f32.min(scrollable_overflow_rect.top)
        } else {
            0.0
        },
    };
    let contribution = Rect {
        left: location.x + start_extent.x,
        right: location.x + end_extent.width,
        top: location.y + start_extent.y,
        bottom: location.y + end_extent.height,
    };
    let is_wholly_unreachable = contribution.right <= 0.0 || contribution.bottom <= 0.0;
    if parent_is_scroll_container && is_wholly_unreachable {
        Rect::ZERO
    } else {
        contribution
    }
}