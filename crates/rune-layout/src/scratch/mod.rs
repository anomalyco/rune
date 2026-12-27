//! Reusable stack-indexed scratch arenas for iterative layout passes.

mod frames;
mod helpers;
pub(crate) use frames::{FlexFitMinState, FrameStacks};
pub(crate) use helpers::*;

use core::fmt;
use core::mem::size_of;
use std::sync::OnceLock;

use crate::flex::FastChild;
#[cfg(any(feature = "css-grid", test))]
use crate::geom::{AbstractAxis, Line};
use crate::geom::{Point, Rect, Size};
use crate::length::Dimension;
#[cfg(any(feature = "css-grid", test))]
use crate::length::{CompactLength, GridPlacement, LengthPercentage, LengthPercentageAuto};
#[cfg(any(feature = "block-layout", test))]
use crate::solver::block::DeferredAlignChild;
#[cfg(any(feature = "css-grid", test))]
use crate::types::{BoxSizing, Position};
use crate::types::{
    AlignItemsKeyword, AlignSelf, Contain, FlexDirection, NodeId, OofCandidate, OofCandidates,
    Overflow,
};

/// Bit mask covering the 6 packed `auto_height` memo bits (`0..2`: `def = false`,
/// `2..4`: `def = true`, `4..6`: `two_pass_kdef_invariant_row`) in [`SolverScratch::height_mono`].
pub(crate) const AUTO_HEIGHT_MASK: u8 = 0x3F;
/// Bit shift for the 2-bit `subtree_height_monotonic` memo in [`SolverScratch::height_mono`].
pub(crate) const HEIGHT_MONO_SHIFT: u8 = 6;
/// Bit mask covering the 2-bit `subtree_height_monotonic` memo (bits `6..8`).
pub(crate) const HEIGHT_MONO_MASK: u8 = !AUTO_HEIGHT_MASK;

const _: () = assert!(AUTO_HEIGHT_MASK == (1u8 << HEIGHT_MONO_SHIFT) - 1);

/// Callback receiving total retained heap bytes across a [`crate::LayoutStore`]'s scratch arenas.
pub type ScratchGaugeHook = fn(usize);

static SCRATCH_GAUGE_HOOK: OnceLock<ScratchGaugeHook> = OnceLock::new();

/// Registers an optional process-wide telemetry callback notified when scratch arena capacity changes.
pub fn set_scratch_gauge_hook(hook: ScratchGaugeHook) {
    SCRATCH_GAUGE_HOOK.set(hook).ok();
}

/// 4-byte NaN-boxed `Option<f32>` storing a non-canonical quiet NaN sentinel for `None`.
#[derive(Clone, Copy)]
#[repr(transparent)]
pub(crate) struct OptF32(u32);

impl OptF32 {
    pub(crate) const NONE_BITS: u32 = 0x7ff8_0001;
    pub(crate) const NONE: Self = Self(Self::NONE_BITS);
    #[inline] pub(crate) const fn from_option(v: Option<f32>) -> Self {
        match v {
            None => Self::NONE,
            Some(x) => Self(if x.to_bits() == Self::NONE_BITS { f32::NAN.to_bits() } else { x.to_bits() }),
        }
    }
    #[inline] pub(crate) const fn to_option(self) -> Option<f32> { if self.0 == Self::NONE_BITS { None } else { Some(f32::from_bits(self.0)) } }
    #[inline] pub(crate) const fn is_some(self) -> bool { !self.is_none() }
    #[inline] pub(crate) const fn is_none(self) -> bool { self.0 == Self::NONE_BITS }
    #[cfg(test)]
    #[inline] pub(crate) const fn unwrap_or(self, default: f32) -> f32 { if self.0 == Self::NONE_BITS { default } else { f32::from_bits(self.0) } }
}
impl fmt::Debug for OptF32 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result { fmt::Debug::fmt(&self.to_option(), f) }
}

/// 8-byte NaN-boxed `Size<Option<f32>>`.
pub(crate) type OptSize = Size<OptF32>;
impl Size<OptF32> {
    #[inline] pub(crate) const fn from_option(s: Size<Option<f32>>) -> Self { Self { width: OptF32::from_option(s.width), height: OptF32::from_option(s.height) } }
    #[inline] pub(crate) const fn to_option(self) -> Size<Option<f32>> { Size { width: self.width.to_option(), height: self.height.to_option() } }
}

/// Intermediate state for one in-flow flex item inside [`SolverScratch::flex_items`].
#[derive(Debug)]
pub(crate) struct FlexItem {
    pub(crate) node: NodeId,
    pub(crate) order: u32,
    pub(crate) css_order: i32,
    pub(crate) size: OptSize,
    pub(crate) size_style: Size<Dimension>,
    pub(crate) flex_basis_style: Dimension,
    pub(crate) min_size: OptSize,
    pub(crate) max_size: OptSize,
    pub(crate) aspect_ratio: OptF32,
    pub(crate) align_self: AlignSelf,
    pub(crate) overflow: Point<Overflow>,
    pub(crate) contain: Contain,
    pub(crate) flags: u8,
    pub(crate) scrollbar_width: f32,
    pub(crate) flex_shrink: f32,
    pub(crate) flex_grow: f32,
    pub(crate) resolved_minimum_main_size: f32,
    pub(crate) relative_inset: Size<f32>,
    pub(crate) margin: Rect<f32>,
    pub(crate) padding: Rect<f32>,
    pub(crate) border: Rect<f32>,
    pub(crate) flex_basis: f32,
    pub(crate) inner_flex_basis: f32,
    pub(crate) violation: f32,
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
    pub(crate) const MARGIN_TOP: u8 = 1 << 0;
    pub(crate) const MARGIN_RIGHT: u8 = 1 << 1;
    pub(crate) const MARGIN_BOTTOM: u8 = 1 << 2;
    pub(crate) const MARGIN_LEFT: u8 = 1 << 3;
    pub(crate) const FLEX_BASIS_DEFINITE: u8 = 1 << 4;
    pub(crate) const FROZEN: u8 = 1 << 5;
    pub(crate) const CONTENT_BOX: u8 = 1 << 6;

    #[inline] pub(crate) const fn pack_flags(m: Rect<bool>, content_box: bool) -> u8 {
        (m.top as u8) | ((m.right as u8) << 1) | ((m.bottom as u8) << 2) | ((m.left as u8) << 3) | ((content_box as u8) << 6)
    }
    #[inline] fn set_flag(&mut self, bit: u8, v: bool) { if v { self.flags |= bit; } else { self.flags &= !bit; } }
    #[inline] pub(crate) const fn margin_is_auto(&self) -> Rect<bool> {
        Rect { left: self.flags & Self::MARGIN_LEFT != 0, right: self.flags & Self::MARGIN_RIGHT != 0, top: self.flags & Self::MARGIN_TOP != 0, bottom: self.flags & Self::MARGIN_BOTTOM != 0 }
    }
    #[inline] pub(crate) const fn flex_basis_is_definite(&self) -> bool { (self.flags & Self::FLEX_BASIS_DEFINITE) != 0 }
    #[inline] pub(crate) fn set_flex_basis_is_definite(&mut self, v: bool) { self.set_flag(Self::FLEX_BASIS_DEFINITE, v); }
    #[inline] pub(crate) const fn is_frozen(&self) -> bool { (self.flags & Self::FROZEN) != 0 }
    #[inline] pub(crate) fn set_frozen(&mut self, v: bool) { self.set_flag(Self::FROZEN, v); }
    #[inline] pub(crate) const fn is_content_box(&self) -> bool { (self.flags & Self::CONTENT_BOX) != 0 }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn is_scroll_container(&self) -> bool {
        self.overflow.x.is_scroll_container() | self.overflow.y.is_scroll_container()
    }
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn participates_in_baseline_alignment(&self, dir: FlexDirection) -> bool {
        let m = self.margin_is_auto();
        self.align_self.keyword == AlignItemsKeyword::Baseline && !m.cross_start(dir) && !m.cross_end(dir)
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

/// Resolved grid track entry (gutter at even indices, content track at odd indices).
#[cfg(any(feature = "css-grid", test))]
#[derive(Debug, Clone, Copy)]
pub(crate) struct GridTrackState {
    pub(crate) min: CompactLength,
    pub(crate) max: CompactLength,
    pub(crate) base_size: f32,
    pub(crate) growth_limit: f32,
    pub(crate) planned_increase: f32,
    pub(crate) incurred_increase: f32,
    pub(crate) infinitely_growable: bool,
    pub(crate) is_gutter: bool,
    pub(crate) is_collapsed: bool,
    pub(crate) offset: f32,
}

#[cfg(any(feature = "css-grid", test))]
impl GridTrackState {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn gutter(size: LengthPercentage) -> Self {
        let raw = size.into_raw();
        Self {
            min: raw,
            max: raw,
            base_size: 0.0,
            growth_limit: 0.0,
            planned_increase: 0.0,
            incurred_increase: 0.0,
            infinitely_growable: false,
            is_gutter: true,
            is_collapsed: false,
            offset: 0.0,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn track(min: CompactLength, max: CompactLength) -> Self {
        Self {
            min,
            max,
            base_size: 0.0,
            growth_limit: f32::INFINITY,
            planned_increase: 0.0,
            incurred_increase: 0.0,
            infinitely_growable: false,
            is_gutter: false,
            is_collapsed: false,
            offset: 0.0,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn is_flexible(&self) -> bool {
        self.max.is_fr()
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn flex_factor(&self) -> f32 {
        if self.max.is_fr() { self.max.value().max(0.0) } else { 0.0 }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn has_intrinsic_min(&self) -> bool {
        !self.is_gutter && self.min.is_intrinsic()
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn has_intrinsic_max(&self) -> bool {
        !self.is_gutter && self.max.is_intrinsic()
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn has_intrinsic(&self) -> bool {
        self.has_intrinsic_min() || self.has_intrinsic_max()
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn fit_content_limit(&self, axis_inner: Option<f32>) -> Option<f32> {
        match self.max.tag() {
            CompactLength::FIT_CONTENT_PX_TAG => Some(self.max.value().max(0.0)),
            CompactLength::FIT_CONTENT_PERCENT_TAG => {
                axis_inner.map(|s| (self.max.value() * s).max(0.0))
            }
            _ => None,
        }
    }
}

/// Placed CSS Grid item inside [`SolverScratch::grid_items`] (supports arbitrary multi-spans).
#[cfg(any(feature = "css-grid", test))]
#[derive(Debug, Clone, Copy)]
pub(crate) struct GridItemState {
    pub(crate) node: NodeId,
    pub(crate) order: u32,
    pub(crate) css_order: i32,
    /// 0-based inclusive start and exclusive end **cell** indices in `0..col_count`.
    pub(crate) col_start: u16,
    pub(crate) col_end: u16,
    /// 0-based inclusive start and exclusive end **cell** indices in `0..row_count`.
    pub(crate) row_start: u16,
    pub(crate) row_end: u16,
    /// Raw grid placement for deferred auto-placement.
    pub(crate) row_place: Line<GridPlacement>,
    pub(crate) col_place: Line<GridPlacement>,
    pub(crate) size: Size<Dimension>,
    pub(crate) min_size: Size<LengthPercentageAuto>,
    pub(crate) max_size: Size<LengthPercentageAuto>,
    pub(crate) aspect_ratio: Option<f32>,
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
    pub(crate) cache_other_size: Size<Option<f32>>,
    pub(crate) baseline: Option<f32>,
    pub(crate) y_position: f32,
}

#[cfg(any(feature = "css-grid", test))]
impl GridItemState {
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn col_span(&self) -> u16 {
        self.col_end.saturating_sub(self.col_start).max(1)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn row_span(&self) -> u16 {
        self.row_end.saturating_sub(self.row_start).max(1)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn span_on(&self, axis: AbstractAxis) -> u16 {
        match axis {
            AbstractAxis::Inline => self.col_span(),
            AbstractAxis::Block => self.row_span(),
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn cell_range(&self, axis: AbstractAxis) -> (usize, usize) {
        match axis {
            AbstractAxis::Inline => (self.col_start as usize, self.col_end as usize),
            AbstractAxis::Block => (self.row_start as usize, self.row_end as usize),
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn invalidate_axis_cache(&mut self, axis: AbstractAxis, other_size: Option<f32>) {
        if self.cache_other_size.get(axis).map(f32::to_bits) != other_size.map(f32::to_bits) {
            self.cache_other_size.set(axis, other_size);
            self.min_content_cache.set(axis, None);
            self.max_content_cache.set(axis, None);
            self.minimum_cache.set(axis, None);
        }
    }
}

/// Stack-indexed scratch arenas shared across iterative layout passes.
pub(crate) struct SolverScratch {
    pub(crate) frames: FrameStacks,
    /// Nesting depth of baseline probes running inside a `RunMode::ComputeSize` query.
    /// While non-zero, temporary `PerformLayout` passes must not publish boxes or final cache entries.
    pub(crate) baseline_probe_depth: u32,
    pub(crate) hidden_stack: Vec<u32>,
    pub(crate) flex_items: Vec<FlexItem>,
    pub(crate) flex_lines: Vec<FlexLineRange>,
    pub(crate) flex_unfrozen: Vec<u32>,
    /// LIFO stack of validated `FastChild` records shared across nested `fast_col` / `fast_row` frames.
    pub(crate) fast_children: Vec<FastChild>,
    pub(crate) order_keys: Vec<(u64, u32)>,
    /// Persistent packed per-slot memo, invalidated on store mutations and cleared on
    /// clear/compaction/idle trim (`0 = unknown, 1 = ok/monotonic, 2 = no/non-monotonic`):
    /// - bits `0..2`: `auto_height_container_safe(_, false)`
    /// - bits `2..4`: `auto_height_container_safe(_, true)`
    /// - bits `4..6`: `two_pass_kdef_invariant_row`
    /// - bits `6..8`: `subtree_height_monotonic`
    ///
    /// `scroll_cull_targets` changes clear only bits `0..6` ([`AUTO_HEIGHT_MASK`]) on affected
    /// slots and ancestors, preserving bits `6..8`.
    pub(crate) height_mono: Vec<u8>,
    pub(crate) height_mono_stack: Vec<(u32, u32)>,
    pub(crate) auto_height_stack: Vec<(u32, u32)>,
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) grid_cols: Vec<GridTrackState>,
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) grid_rows: Vec<GridTrackState>,
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) grid_items: Vec<GridItemState>,
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) grid_occ: Vec<u64>,
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) grid_defs: Vec<(Option<(i32, i32)>, Option<(i32, i32)>)>,
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) grid_cursors: Vec<usize>,
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) grid_baselines: Vec<f32>,
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) grid_frozen: Vec<u8>,
    /// LIFO stack of `(sort_key, item_idx)` pairs grouping intrinsic grid items by span, also
    /// reused transiently by `find_fr_size` during non-yielding track finalization.
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) grid_span_order: Vec<(u64, u32)>,
    pub(crate) oof_list: Vec<OofCandidate>,
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) uniform_contribs: Vec<(u32, Rect<f32>)>,
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) uniform_dirty_indices: Vec<u32>,
    #[cfg(any(feature = "block-layout", test))]
    pub(crate) block_deferred_align: Vec<DeferredAlignChild>,
    #[cfg(any(feature = "block-layout", test))]
    pub(crate) block_oof_indices: Vec<u32>,
    peak_flex_items: usize,
    peak_flex_lines: usize,
    pub(crate) peak_flex_unfrozen: usize,
    peak_fast_children: usize,
    pub(crate) peak_order_keys: usize,
    pub(crate) peak_height_mono: usize,
    #[cfg(any(feature = "css-grid", test))]
    peak_grid_cols: usize,
    #[cfg(any(feature = "css-grid", test))]
    peak_grid_rows: usize,
    #[cfg(any(feature = "css-grid", test))]
    peak_grid_items: usize,
    #[cfg(any(feature = "css-grid", test))]
    peak_grid_occ: usize,
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) peak_grid_defs: usize,
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) peak_grid_cursors: usize,
    #[cfg(any(feature = "css-grid", test))]
    pub(crate) peak_grid_span_order: usize,
    peak_oof: usize,
    #[cfg(any(feature = "block-layout", test))]
    peak_block_deferred_align: usize,
    #[cfg(any(feature = "block-layout", test))]
    peak_block_oof_indices: usize,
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
        Self::new()
    }
}

impl fmt::Debug for SolverScratch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut dbg = f.debug_struct("SolverScratch");
        dbg.field("work_stack_cap", &self.frames.work.capacity())
            .field("flex_items_cap", &self.flex_items.capacity())
            .field("flex_lines_cap", &self.flex_lines.capacity());
        #[cfg(any(feature = "css-grid", test))]
        dbg.field("grid_cols_cap", &self.grid_cols.capacity())
            .field("grid_rows_cap", &self.grid_rows.capacity())
            .field("grid_items_cap", &self.grid_items.capacity());
        #[cfg(any(feature = "block-layout", test))]
        dbg.field("block_deferred_align_cap", &self.block_deferred_align.capacity())
            .field("block_oof_indices_cap", &self.block_oof_indices.capacity());
        dbg.field("oof_list_cap", &self.oof_list.capacity())
            .field("heap_bytes", &self.heap_bytes())
            .finish()
    }
}

#[inline]
pub(super) fn shrink_scratch_vec<T>(vec: &mut Vec<T>, peak: &mut usize, active_floor: usize) {
    vec.clear();
    let keep = if *peak == 0 { 0 } else { peak.saturating_mul(2).max(active_floor) };
    if keep == 0 {
        if vec.capacity() > 0 {
            *vec = Vec::new();
        }
    } else if vec.capacity() > keep {
        vec.shrink_to(keep);
    }
    *peak = 0;
}

/// Maximum item count whose CSS `order` sort keys stay on the stack without touching `order_keys`.
pub(crate) const STACK_ORDER_KEYS: usize = 32;

/// Populates `(key, original_index)` pairs on the stack for `items.len() <= 32` or in `order_keys`
/// otherwise, invokes `sort`, records peak scratch usage, and clears `order_keys`.
#[inline]
pub(crate) fn sort_by_order_keys<T>(
    items: &mut [T],
    order_keys: &mut Vec<(u64, u32)>,
    peak: &mut usize,
    mut key_of: impl FnMut(&T) -> u64,
    sort: fn(&mut [T], &mut [(u64, u32)]),
) {
    assert!(items.len() < u32::MAX as usize);
    let len = items.len();
    if len <= STACK_ORDER_KEYS {
        let mut stack = [(0u64, 0u32); STACK_ORDER_KEYS];
        let keys = &mut stack[..len];
        for (i, (dst, item)) in keys.iter_mut().zip(items.iter()).enumerate() {
            *dst = (key_of(item), i as u32);
        }
        sort(items, keys);
    } else {
        order_keys.clear();
        order_keys.reserve(len);
        order_keys.extend(items.iter().enumerate().map(|(i, item)| (key_of(item), i as u32)));
        *peak = (*peak).max(order_keys.len());
        sort(items, order_keys.as_mut_slice());
        order_keys.clear();
    }
}

impl SolverScratch {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self {
            frames: FrameStacks::new(),
            baseline_probe_depth: 0,
            hidden_stack: Vec::new(),
            flex_items: Vec::new(),
            flex_lines: Vec::new(),
            flex_unfrozen: Vec::new(),
            fast_children: Vec::new(),
            order_keys: Vec::new(),
            height_mono: Vec::new(),
            height_mono_stack: Vec::new(),
            auto_height_stack: Vec::new(),
            #[cfg(any(feature = "css-grid", test))]
            grid_cols: Vec::new(),
            #[cfg(any(feature = "css-grid", test))]
            grid_rows: Vec::new(),
            #[cfg(any(feature = "css-grid", test))]
            grid_items: Vec::new(),
            #[cfg(any(feature = "css-grid", test))]
            grid_occ: Vec::new(),
            #[cfg(any(feature = "css-grid", test))]
            grid_defs: Vec::new(),
            #[cfg(any(feature = "css-grid", test))]
            grid_cursors: Vec::new(),
            #[cfg(any(feature = "css-grid", test))]
            grid_baselines: Vec::new(),
            #[cfg(any(feature = "css-grid", test))]
            grid_frozen: Vec::new(),
            #[cfg(any(feature = "css-grid", test))]
            grid_span_order: Vec::new(),
            oof_list: Vec::new(),
            #[cfg(any(feature = "css-grid", test))]
            uniform_contribs: Vec::new(),
            #[cfg(any(feature = "css-grid", test))]
            uniform_dirty_indices: Vec::new(),
            #[cfg(any(feature = "block-layout", test))]
            block_deferred_align: Vec::new(),
            #[cfg(any(feature = "block-layout", test))]
            block_oof_indices: Vec::new(),
            peak_flex_items: 0,
            peak_flex_lines: 0,
            peak_flex_unfrozen: 0,
            peak_fast_children: 0,
            peak_order_keys: 0,
            peak_height_mono: 0,
            #[cfg(any(feature = "css-grid", test))]
            peak_grid_cols: 0,
            #[cfg(any(feature = "css-grid", test))]
            peak_grid_rows: 0,
            #[cfg(any(feature = "css-grid", test))]
            peak_grid_items: 0,
            #[cfg(any(feature = "css-grid", test))]
            peak_grid_occ: 0,
            #[cfg(any(feature = "css-grid", test))]
            peak_grid_defs: 0,
            #[cfg(any(feature = "css-grid", test))]
            peak_grid_cursors: 0,
            #[cfg(any(feature = "css-grid", test))]
            peak_grid_span_order: 0,
            peak_oof: 0,
            #[cfg(any(feature = "block-layout", test))]
            peak_block_deferred_align: 0,
            #[cfg(any(feature = "block-layout", test))]
            peak_block_oof_indices: 0,
        }
    }

    #[inline]
    pub(crate) fn clear_transient(&mut self) {
        self.frames.clear();
        self.baseline_probe_depth = 0;
        self.hidden_stack.clear();
        self.flex_items.clear();
        self.flex_lines.clear();
        self.flex_unfrozen.clear();
        self.fast_children.clear();
        self.order_keys.clear();
        self.height_mono_stack.clear();
        self.auto_height_stack.clear();
        #[cfg(any(feature = "css-grid", test))]
        {
            self.grid_cols.clear();
            self.grid_rows.clear();
            self.grid_items.clear();
            self.grid_occ.clear();
            self.grid_defs.clear();
            self.grid_cursors.clear();
            self.grid_baselines.clear();
            self.grid_frozen.clear();
            self.grid_span_order.clear();
            self.uniform_contribs.clear();
            self.uniform_dirty_indices.clear();
        }
        self.oof_list.clear();
        #[cfg(any(feature = "block-layout", test))]
        {
            self.block_deferred_align.clear();
            self.block_oof_indices.clear();
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn note_flex_peaks(&mut self) {
        self.peak_flex_items = self.peak_flex_items.max(self.flex_items.len());
        self.peak_flex_lines = self.peak_flex_lines.max(self.flex_lines.len());
        self.peak_flex_unfrozen = self.peak_flex_unfrozen.max(self.flex_unfrozen.len());
        self.peak_order_keys = self.peak_order_keys.max(self.order_keys.len());
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn note_fast_children_peak(&mut self) {
        self.peak_fast_children = self.peak_fast_children.max(self.fast_children.len());
    }

    #[cfg(any(feature = "css-grid", test))]
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn note_grid_peaks(&mut self) {
        self.peak_grid_cols = self.peak_grid_cols.max(self.grid_cols.len());
        self.peak_grid_rows = self.peak_grid_rows.max(self.grid_rows.len());
        self.peak_grid_items = self.peak_grid_items.max(self.grid_items.len());
        self.peak_grid_occ = self.peak_grid_occ.max(self.grid_occ.len());
        self.peak_grid_defs = self.peak_grid_defs.max(self.grid_defs.len());
        self.peak_grid_cursors = self.peak_grid_cursors.max(self.grid_cursors.len());
        self.peak_grid_span_order = self.peak_grid_span_order.max(self.grid_span_order.len());
        self.peak_order_keys = self.peak_order_keys.max(self.order_keys.len());
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn note_oof_peak(&mut self) {
        self.peak_oof = self.peak_oof.max(self.oof_list.len());
    }

    #[cfg(any(feature = "block-layout", test))]
    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn note_block_peaks(&mut self) {
        self.peak_block_deferred_align =
            self.peak_block_deferred_align.max(self.block_deferred_align.len());
        self.peak_block_oof_indices =
            self.peak_block_oof_indices.max(self.block_oof_indices.len());
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        #[cfg(any(feature = "css-grid", test))]
        let grid_bytes = (self.grid_cols.capacity() + self.grid_rows.capacity())
            * size_of::<GridTrackState>()
            + self.grid_items.capacity() * size_of::<GridItemState>()
            + self.grid_occ.capacity() * size_of::<u64>()
            + self.grid_defs.capacity() * size_of::<(Option<(i32, i32)>, Option<(i32, i32)>)>()
            + self.grid_cursors.capacity() * size_of::<usize>()
            + self.grid_baselines.capacity() * size_of::<f32>()
            + self.grid_frozen.capacity() * size_of::<u8>()
            + self.grid_span_order.capacity() * size_of::<(u64, u32)>()
            + self.uniform_contribs.capacity() * size_of::<(u32, Rect<f32>)>()
            + self.uniform_dirty_indices.capacity() * size_of::<u32>();
        #[cfg(not(any(feature = "css-grid", test)))]
        let grid_bytes = 0;
        #[cfg(any(feature = "block-layout", test))]
        let block_bytes = self.block_deferred_align.capacity() * size_of::<DeferredAlignChild>()
            + self.block_oof_indices.capacity() * size_of::<u32>();
        #[cfg(not(any(feature = "block-layout", test)))]
        let block_bytes = 0;
        self.frames.heap_bytes()
            + self.hidden_stack.capacity() * size_of::<u32>()
            + self.flex_items.capacity() * size_of::<FlexItem>()
            + self.flex_lines.capacity() * size_of::<FlexLineRange>()
            + self.flex_unfrozen.capacity() * size_of::<u32>()
            + self.fast_children.capacity() * size_of::<FastChild>()
            + self.order_keys.capacity() * size_of::<(u64, u32)>()
            + self.height_mono.capacity() * size_of::<u8>()
            + self.height_mono_stack.capacity() * size_of::<(u32, u32)>()
            + self.auto_height_stack.capacity() * size_of::<(u32, u32)>()
            + grid_bytes
            + self.oof_list.capacity() * size_of::<OofCandidate>()
            + block_bytes
    }

    #[inline]
    pub(crate) fn sync_gauge(&self) {
        if let Some(hook) = SCRATCH_GAUGE_HOOK.get() {
            hook(self.heap_bytes());
        }
    }

    pub(crate) fn trim(&mut self, idle_rest: bool) {
        if idle_rest {
            *self = Self::new();
        } else {
            self.frames.trim();
            self.hidden_stack.clear();
            if self.hidden_stack.capacity() > 64 {
                self.hidden_stack.shrink_to(64);
            }
            shrink_scratch_vec(&mut self.flex_items, &mut self.peak_flex_items, 64);
            shrink_scratch_vec(&mut self.flex_lines, &mut self.peak_flex_lines, 16);
            shrink_scratch_vec(&mut self.flex_unfrozen, &mut self.peak_flex_unfrozen, 32);
            shrink_scratch_vec(&mut self.fast_children, &mut self.peak_fast_children, 64);
            shrink_scratch_vec(&mut self.order_keys, &mut self.peak_order_keys, 16);
            if self.height_mono.is_empty() {
                shrink_scratch_vec(&mut self.height_mono, &mut self.peak_height_mono, 64);
            } else {
                let keep = self.height_mono.len().saturating_mul(2).max(64);
                if self.height_mono.capacity() > keep {
                    self.height_mono.shrink_to(keep);
                }
            }
            self.height_mono_stack.clear();
            if self.height_mono_stack.capacity() > 64 {
                self.height_mono_stack.shrink_to(64);
            }
            self.auto_height_stack.clear();
            if self.auto_height_stack.capacity() > 64 {
                self.auto_height_stack.shrink_to(64);
            }
            #[cfg(any(feature = "css-grid", test))]
            {
                shrink_scratch_vec(&mut self.grid_cols, &mut self.peak_grid_cols, 32);
                shrink_scratch_vec(&mut self.grid_rows, &mut self.peak_grid_rows, 32);
                shrink_scratch_vec(&mut self.grid_items, &mut self.peak_grid_items, 64);
                shrink_scratch_vec(&mut self.grid_occ, &mut self.peak_grid_occ, 16);
                shrink_scratch_vec(&mut self.grid_defs, &mut self.peak_grid_defs, 64);
                shrink_scratch_vec(&mut self.grid_cursors, &mut self.peak_grid_cursors, 32);
                shrink_scratch_vec(&mut self.grid_span_order, &mut self.peak_grid_span_order, 32);
                self.grid_baselines.clear();
                if self.grid_baselines.capacity() > 32 {
                    self.grid_baselines.shrink_to(32);
                }
                self.grid_frozen.clear();
                if self.grid_frozen.capacity() > 32 {
                    self.grid_frozen.shrink_to(32);
                }
                self.uniform_contribs.clear();
                if self.uniform_contribs.capacity() > 64 {
                    self.uniform_contribs.shrink_to(64);
                }
                self.uniform_dirty_indices.clear();
                if self.uniform_dirty_indices.capacity() > 64 {
                    self.uniform_dirty_indices.shrink_to(64);
                }
            }
            shrink_scratch_vec(&mut self.oof_list, &mut self.peak_oof, 16);
            #[cfg(any(feature = "block-layout", test))]
            {
                shrink_scratch_vec(
                    &mut self.block_deferred_align,
                    &mut self.peak_block_deferred_align,
                    16,
                );
                shrink_scratch_vec(
                    &mut self.block_oof_indices,
                    &mut self.peak_block_oof_indices,
                    16,
                );
            }
        }
        self.sync_gauge();
    }
}
