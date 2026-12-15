//! Incremental `O(dirty)` uniform fixed-track CSS Grid cache for [`super::LayoutStore`].
//!
//! Tracks exact container geometry signatures, precomputed track offsets, 4-edge scrollable
//! overflow witnesses, and an explicit bounded dirty-child state machine (`Clean` / `Dirty` /
//! `Overflowed`) so uniform grids with `<= MAX_UNIFORM_GRID_DIRTY` mutated children validate and
//! re-place only the mutated cells while maintaining 0-ULP bit-exact parity with a full solve.

#![forbid(unsafe_code)]

use taffy::geometry::{Rect, Size};
use taffy::style::{AlignContent, AlignItems, Contain, JustifyItems};

/// Maximum number of dirty child indices tracked inline for `O(dirty)` uniform-grid re-solves.
/// Mutations beyond this cap transition to [`UniformDirtyState::Overflowed`] and fall back to a
/// full uniform-grid solve.
pub(crate) const MAX_UNIFORM_GRID_DIRTY: usize = 64;

/// Explicit state machine tracking which direct child indices of a cached uniform grid container
/// have been dirtied since its last completed `PerformLayout` solve.
#[derive(Debug, Clone, Default)]
pub(crate) enum UniformDirtyState {
    #[default]
    Clean,
    Dirty {
        indices: [u32; MAX_UNIFORM_GRID_DIRTY],
        len: u8,
    },
    Overflowed,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum UniformDirtyEvent {
    MarkChild(u32),
    Overflow,
    Solved,
}

impl UniformDirtyState {
    #[inline]
    pub(crate) fn step(&mut self, event: UniformDirtyEvent) {
        match event {
            UniformDirtyEvent::Solved => *self = Self::Clean,
            UniformDirtyEvent::Overflow => *self = Self::Overflowed,
            UniformDirtyEvent::MarkChild(idx) => match self {
                Self::Clean => {
                    let mut indices = [0u32; MAX_UNIFORM_GRID_DIRTY];
                    indices[0] = idx;
                    *self = Self::Dirty { indices, len: 1 };
                }
                Self::Dirty { indices, len } => {
                    let cur_len = *len as usize;
                    if indices[..cur_len].contains(&idx) {
                        return;
                    }
                    if cur_len < MAX_UNIFORM_GRID_DIRTY {
                        indices[cur_len] = idx;
                        *len = (cur_len + 1) as u8;
                    } else {
                        *self = Self::Overflowed;
                    }
                }
                Self::Overflowed => {}
            },
        }
    }

    #[inline]
    pub(crate) fn dirty_slice(&self) -> Option<&[u32]> {
        match self {
            Self::Clean => Some(&[]),
            Self::Dirty { indices, len } => Some(&indices[..*len as usize]),
            Self::Overflowed => None,
        }
    }
}

/// Bit-exact container and layout-input signature for a cached uniform-grid `PerformLayout` solve.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UniformGridSig {
    pub(crate) cols: usize,
    pub(crate) rows: usize,
    pub(crate) child_count: usize,
    pub(crate) col_w: u32,
    pub(crate) row_h: u32,
    pub(crate) col_gap: u32,
    pub(crate) row_gap: u32,
    pub(crate) rows_are_auto: bool,
    pub(crate) known_w: Option<u32>,
    pub(crate) known_h: Option<u32>,
    pub(crate) preferred_w: Option<u32>,
    pub(crate) preferred_h: Option<u32>,
    pub(crate) min_w: Option<u32>,
    pub(crate) min_h: Option<u32>,
    pub(crate) max_w: Option<u32>,
    pub(crate) max_h: Option<u32>,
    pub(crate) inner_min_h: Option<u32>,
    pub(crate) inner_node_h: Option<u32>,
    pub(crate) padding: [u32; 4],
    pub(crate) border: [u32; 4],
    pub(crate) padding_border_size: [u32; 2],
    pub(crate) content_box_inset: [u32; 4],
    pub(crate) scrollbar_gutter: [u32; 2],
    pub(crate) is_scroll_container: bool,
    pub(crate) contain: Contain,
    pub(crate) align_content: AlignContent,
    pub(crate) justify_content: AlignContent,
    pub(crate) align_items: AlignItems,
    pub(crate) justify_items: JustifyItems,
}

/// Exact 4-edge scrollable-overflow bounding rect with lower-bound edge multiplicities and a
/// witness child index per edge so `O(dirty)` updates stay bit-exact without per-child storage.
///
/// Invariant for each edge `e in 0..4` (`left`, `top`, `right`, `bottom`):
/// - `count[e] == u32::MAX` means the edge is pinned at `+0.0` by the initial `Rect::ZERO` union.
/// - Otherwise `1 <= count[e] <= |H(e)|`, where `H(e)` is the set of children achieving `edge[e]`,
///   and whenever `holder[e] == Some(h)`, child `h` is guaranteed to belong to `H(e)`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct OverflowEdges {
    pub(crate) rect: Rect<f32>,
    count: [u32; 4],
    holder: [Option<u32>; 4],
    pub(crate) finite: bool,
}

impl OverflowEdges {
    #[inline]
    pub(crate) fn new() -> Self {
        Self {
            rect: Rect::ZERO,
            count: [u32::MAX; 4],
            holder: [None; 4],
            finite: true,
        }
    }

    #[inline]
    pub(crate) fn push_full(&mut self, order: u32, contrib: Rect<f32>) {
        if !contrib.left.is_finite()
            || !contrib.top.is_finite()
            || !contrib.right.is_finite()
            || !contrib.bottom.is_finite()
        {
            self.rect = self.rect.union(contrib);
            self.finite = false;
            return;
        }
        self.record_min_edge(0, order, contrib.left);
        self.record_min_edge(1, order, contrib.top);
        self.record_max_edge(2, order, contrib.right);
        self.record_max_edge(3, order, contrib.bottom);
    }

    #[inline]
    fn edge_value(&self, e: usize) -> f32 {
        match e {
            0 => self.rect.left,
            1 => self.rect.top,
            2 => self.rect.right,
            _ => self.rect.bottom,
        }
    }

    #[inline]
    fn set_edge_value(&mut self, e: usize, v: f32) {
        match e {
            0 => self.rect.left = v,
            1 => self.rect.top = v,
            2 => self.rect.right = v,
            _ => self.rect.bottom = v,
        }
    }

    #[inline]
    fn record_min_edge(&mut self, e: usize, order: u32, val: f32) {
        let cur = self.edge_value(e);
        if val < cur {
            self.set_edge_value(e, val);
            self.count[e] = 1;
            self.holder[e] = Some(order);
        } else if val.to_bits() == cur.to_bits() && self.count[e] != u32::MAX {
            self.count[e] = self.count[e].saturating_add(1);
            if self.holder[e].is_none() {
                self.holder[e] = Some(order);
            }
        }
    }

    #[inline]
    fn record_max_edge(&mut self, e: usize, order: u32, val: f32) {
        let cur = self.edge_value(e);
        if val > cur {
            self.set_edge_value(e, val);
            self.count[e] = 1;
            self.holder[e] = Some(order);
        } else if val.to_bits() == cur.to_bits() && self.count[e] != u32::MAX {
            self.count[e] = self.count[e].saturating_add(1);
            if self.holder[e].is_none() {
                self.holder[e] = Some(order);
            }
        }
    }

    /// Updates all four edges from a deduplicated slice of `(child_order, new_contrib)`.
    /// Returns `false` (leaving `self` unmodified) if any edge cannot be proven not to have
    /// shrunk or became non-finite, signalling the caller to fall back to a full scan.
    pub(crate) fn apply_incremental(&mut self, dirty: &[(u32, Rect<f32>)]) -> bool {
        if dirty.is_empty() {
            return true;
        }
        let mut next = *self;
        for e in 0..4 {
            let is_min = e < 2;
            let cur = next.edge_value(e);
            let cur_bits = cur.to_bits();
            let mut best_val = 0.0f32;
            let mut best_count = 0u32;
            let mut best_first = 0u32;
            let mut misses = 0u32;
            let mut dirty_match: Option<u32> = None;
            let mut holder_hit = false;
            let mut holder_touched = false;

            for &(ord, contrib) in dirty {
                let val = match e {
                    0 => contrib.left,
                    1 => contrib.top,
                    2 => contrib.right,
                    _ => contrib.bottom,
                };
                if !val.is_finite() {
                    return false;
                }
                if next.holder[e] == Some(ord) {
                    holder_touched = true;
                    if val.to_bits() == cur_bits {
                        holder_hit = true;
                    }
                }
                let more_extreme = if is_min { val < cur } else { val > cur };
                if more_extreme {
                    let beats_best = best_count == 0
                        || if is_min {
                            val < best_val
                        } else {
                            val > best_val
                        };
                    if beats_best {
                        best_val = val;
                        best_count = 1;
                        best_first = ord;
                    } else if val.to_bits() == best_val.to_bits() {
                        best_count = best_count.saturating_add(1);
                    }
                } else if val.to_bits() == cur_bits {
                    if dirty_match.is_none() {
                        dirty_match = Some(ord);
                    }
                } else {
                    misses = misses.saturating_add(1);
                }
            }

            if best_count > 0 {
                next.set_edge_value(e, best_val);
                next.count[e] = best_count;
                next.holder[e] = Some(best_first);
            } else if next.count[e] == u32::MAX {
                // Pinned at `+0.0` by `Rect::ZERO`.
            } else if next.holder[e].is_some() && (!holder_touched || holder_hit) {
                next.count[e] = next.count[e].saturating_sub(misses).max(1);
            } else if let Some(dm) = dirty_match {
                next.count[e] = next.count[e].saturating_sub(misses).max(1);
                next.holder[e] = Some(dm);
            } else {
                let rem = next.count[e].saturating_sub(misses);
                if rem == 0 {
                    return false;
                }
                next.count[e] = rem;
                next.holder[e] = None;
            }
        }
        *self = next;
        true
    }
}

/// Side-table cache entry for a uniform fixed-track `Display::Grid` container slot.
#[derive(Debug, Clone)]
pub(crate) struct UniformGridCache {
    pub(crate) sig: UniformGridSig,
    pub(crate) container_border_box: Size<f32>,
    pub(crate) col_offsets: Vec<f32>,
    pub(crate) row_offsets: Vec<f32>,
    pub(crate) first_y: f32,
    pub(crate) first_h: f32,
    pub(crate) overflow: OverflowEdges,
    pub(crate) dirty: UniformDirtyState,
}

impl UniformGridCache {
    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        (self.col_offsets.capacity() + self.row_offsets.capacity()) * core::mem::size_of::<f32>()
    }
}

use crate::scratch::resolve_self_alignment_safety;
use crate::style::CompactStyle;
use taffy::geometry::Line;
use taffy::style::{
    AlignItemsKeyword, AlignSelf, BoxGenerationMode, BoxSizing, CompactLength, CoreStyle,
    Direction, GenericGridTemplateComponent, GenericRepetition, GridContainerStyle, GridItemStyle,
    GridPlacement, Position, RepetitionCount, TrackSizingFunction,
};

#[inline(always)]
pub(crate) fn rect_bits(r: Rect<f32>) -> [u32; 4] {
    [
        r.left.to_bits(),
        r.right.to_bits(),
        r.top.to_bits(),
        r.bottom.to_bits(),
    ]
}

#[inline(always)]
pub(crate) fn fixed_track_length(t: TrackSizingFunction) -> Option<f32> {
    let min_raw = t.min.into_raw();
    let max_raw = t.max.into_raw();
    if min_raw.tag() == CompactLength::LENGTH_TAG && max_raw.tag() == CompactLength::LENGTH_TAG {
        let min_v = min_raw.value();
        let max_v = max_raw.value();
        if min_v >= 0.0
            && !min_v.is_sign_negative()
            && min_v.is_finite()
            && min_v.to_bits() == max_v.to_bits()
        {
            return Some(min_v);
        }
    }
    None
}

#[inline(always)]
pub(crate) fn non_neg_length(raw: CompactLength) -> Option<f32> {
    if raw.tag() == CompactLength::LENGTH_TAG {
        let v = raw.value();
        if v >= 0.0 && !v.is_sign_negative() && v.is_finite() {
            return Some(v);
        }
    }
    None
}

pub(crate) fn inspect_uniform_explicit_axis(
    style: &CompactStyle,
    is_col: bool,
    max_tracks: usize,
) -> Option<(usize, Option<f32>)> {
    let list = if is_col {
        style.grid_template_columns()
    } else {
        style.grid_template_rows()
    };
    let mut count = 0usize;
    let mut uniform: Option<f32> = None;
    if let Some(list) = list {
        for comp in list {
            match comp {
                GenericGridTemplateComponent::Single(t) => {
                    let v = fixed_track_length(t)?;
                    match uniform {
                        Some(prev) if prev.to_bits() != v.to_bits() => return None,
                        None => uniform = Some(v),
                        _ => {}
                    }
                    count = count.checked_add(1)?;
                    if count > max_tracks {
                        return None;
                    }
                }
                GenericGridTemplateComponent::Repeat(rep) => {
                    let RepetitionCount::Count(n) = rep.count() else {
                        return None;
                    };
                    if n == 0 || rep.lines_names().any(|mut names| names.next().is_some()) {
                        return None;
                    }
                    let rep_len = rep.tracks().len();
                    if rep_len == 0 {
                        return None;
                    }
                    for t in rep.tracks() {
                        let v = fixed_track_length(t)?;
                        match uniform {
                            Some(prev) if prev.to_bits() != v.to_bits() => return None,
                            None => uniform = Some(v),
                            _ => {}
                        }
                    }
                    let added = (n as usize).checked_mul(rep_len)?;
                    count = count.checked_add(added)?;
                    if count > max_tracks {
                        return None;
                    }
                }
            }
        }
    }
    Some((count, uniform))
}

/// Sums `[0.0, track_sz, gap, track_sz, gap, ..., track_sz, 0.0]` in the exact left-associative
/// order used by `grid_cols.iter().map(|t| t.base_size).sum()` for 0-ULP parity.
#[inline]
pub(crate) fn uniform_track_sum(count: usize, track_sz: f32, gap: f32) -> f32 {
    let mut sum = 0.0f32;
    for i in 0..count {
        if i > 0 {
            sum += gap;
        }
        sum += track_sz;
    }
    sum
}

#[inline]
pub(crate) fn align_uniform_item_axis_pair(
    area: Line<f32>,
    align: AlignSelf,
    resolved_size: f32,
    position: Position,
    inset: Line<Option<f32>>,
    margin: Line<f32>,
) -> (f32, f32) {
    let area_size = (area.end - area.start).max(0.0);
    let overflows = resolved_size + margin.sum() > area_size;
    let kw = resolve_self_alignment_safety(align, overflows);
    let offset = match kw {
        AlignItemsKeyword::Start
        | AlignItemsKeyword::FlexStart
        | AlignItemsKeyword::Baseline
        | AlignItemsKeyword::Stretch => margin.start,
        AlignItemsKeyword::End | AlignItemsKeyword::FlexEnd => {
            area_size - resolved_size - margin.end
        }
        AlignItemsKeyword::Center => (area_size - resolved_size + margin.start - margin.end) / 2.0,
        AlignItemsKeyword::Normal | AlignItemsKeyword::SelfStart | AlignItemsKeyword::SelfEnd => {
            unreachable!()
        }
    };
    let without_rel = area.start + offset;
    let with_rel = if position == Position::Relative {
        without_rel + inset.start.or(inset.end.map(|p| -p)).unwrap_or(0.0)
    } else {
        without_rel
    };
    (with_rel, without_rel)
}

#[inline(always)]
fn is_auto_placement<S: taffy::style::CheapCloneStr>(line: Line<GridPlacement<S>>) -> bool {
    matches!(
        (line.start, line.end),
        (GridPlacement::Auto, GridPlacement::Auto)
            | (GridPlacement::Auto, GridPlacement::Span(1))
            | (GridPlacement::Span(1), GridPlacement::Auto)
    )
}

/// Validates uniform-item eligibility for one grid child and returns its effective vertical
/// contribution (`item_h + (margin.top + margin.bottom)`) for implicit `AutoFromItems` rows.
#[inline]
pub(crate) fn validate_uniform_child<S: CoreStyle + GridItemStyle>(
    cs: &S,
    align_items: AlignItems,
) -> Option<f32> {
    if cs.box_generation_mode() == BoxGenerationMode::None
        || cs.position().is_out_of_flow()
        || cs.aspect_ratio().is_some()
        || cs.is_replaced()
        || cs.is_compressible_replaced()
        || cs.box_sizing() != BoxSizing::BorderBox
    {
        return None;
    }
    let item_dir = cs.direction();
    let align_self = cs
        .align_self()
        .unwrap_or(align_items)
        .resolve_self_relative(item_dir, Direction::Ltr, false);
    if align_self.keyword == AlignItemsKeyword::Baseline
        || !is_auto_placement(cs.grid_column())
        || !is_auto_placement(cs.grid_row())
    {
        return None;
    }
    let size = cs.size();
    let item_w = non_neg_length(size.width.into_raw())?;
    let item_h = non_neg_length(size.height.into_raw())?;
    let min_s = cs.min_size();
    let max_s = cs.max_size();
    if !min_s.width.is_auto()
        || !min_s.height.is_auto()
        || !max_s.width.is_auto()
        || !max_s.height.is_auto()
    {
        return None;
    }
    let m = cs.margin();
    let _ = non_neg_length(m.left.into_raw())?;
    let _ = non_neg_length(m.right.into_raw())?;
    let m_top = non_neg_length(m.top.into_raw())?;
    let m_bottom = non_neg_length(m.bottom.into_raw())?;

    let p = cs.padding();
    let b = cs.border();
    let pad_l = non_neg_length(p.left.into_raw())?;
    let pad_r = non_neg_length(p.right.into_raw())?;
    let pad_t = non_neg_length(p.top.into_raw())?;
    let pad_b = non_neg_length(p.bottom.into_raw())?;
    let brd_l = non_neg_length(b.left.into_raw())?;
    let brd_r = non_neg_length(b.right.into_raw())?;
    let brd_t = non_neg_length(b.top.into_raw())?;
    let brd_b = non_neg_length(b.bottom.into_raw())?;
    let pb_w = (pad_l + brd_l) + (pad_r + brd_r);
    let pb_h = (pad_t + brd_t) + (pad_b + brd_b);
    if item_w < pb_w || item_h < pb_h {
        return None;
    }
    Some(item_h + (m_top + m_bottom))
}

use crate::scratch::no_calc;
use taffy::style::Overflow;

#[derive(Clone, Copy)]
pub(crate) struct ChildPlacementStyle {
    pub(crate) item_w: f32,
    pub(crate) item_h: f32,
    pub(crate) padding: Rect<f32>,
    pub(crate) border: Rect<f32>,
    pub(crate) margin: Rect<f32>,
    pub(crate) inset_h: Line<Option<f32>>,
    pub(crate) inset_v: Line<Option<f32>>,
    pub(crate) align_h: AlignSelf,
    pub(crate) align_v: AlignSelf,
    pub(crate) position: Position,
    pub(crate) overflow: taffy::geometry::Point<Overflow>,
    pub(crate) contain: Contain,
    pub(crate) scrollbar_width: f32,
}

impl ChildPlacementStyle {
    #[inline]
    pub(crate) fn extract<S: CoreStyle + GridItemStyle>(
        cs: &S,
        area_size: Size<f32>,
        justify_items: JustifyItems,
        align_items: AlignItems,
    ) -> Self {
        let size = cs.size();
        let (p, b, m, ins) = (cs.padding(), cs.border(), cs.margin(), cs.inset());
        let item_dir = cs.direction();
        let justify_self = cs
            .justify_self()
            .unwrap_or(justify_items)
            .resolve_self_relative(item_dir, Direction::Ltr, true);
        let align_self = cs
            .align_self()
            .unwrap_or(align_items)
            .resolve_self_relative(item_dir, Direction::Ltr, false);
        Self {
            item_w: size.width.into_raw().value(),
            item_h: size.height.into_raw().value(),
            padding: Rect {
                left: p.left.into_raw().value(),
                right: p.right.into_raw().value(),
                top: p.top.into_raw().value(),
                bottom: p.bottom.into_raw().value(),
            },
            border: Rect {
                left: b.left.into_raw().value(),
                right: b.right.into_raw().value(),
                top: b.top.into_raw().value(),
                bottom: b.bottom.into_raw().value(),
            },
            margin: Rect {
                left: m.left.into_raw().value(),
                right: m.right.into_raw().value(),
                top: m.top.into_raw().value(),
                bottom: m.bottom.into_raw().value(),
            },
            inset_h: ins
                .horizontal_components()
                .map(|s| s.resolve_to_option(area_size.width, no_calc)),
            inset_v: ins
                .vertical_components()
                .map(|s| s.resolve_to_option(area_size.height, no_calc)),
            align_h: match justify_self.keyword {
                AlignItemsKeyword::Normal => AlignSelf::START,
                _ => justify_self,
            },
            align_v: match align_self.keyword {
                AlignItemsKeyword::Normal => AlignSelf::START,
                _ => align_self,
            },
            position: cs.position(),
            overflow: cs.overflow(),
            contain: cs.contain(),
            scrollbar_width: cs.scrollbar_width(),
        }
    }
}

#[inline]
pub(crate) fn invalidate_uniform_grid_ancestor(
    uniform_grids: &mut super::tables::KeyMap<UniformGridCache>,
    anc_id: u32,
    remove_if_oof: bool,
) {
    if remove_if_oof {
        uniform_grids.remove(&(anc_id as u64));
    } else if let Some(ug) = uniform_grids.get_mut(&(anc_id as u64)) {
        ug.dirty.step(UniformDirtyEvent::Overflow);
    }
}

use crate::scratch::{apply_alignment_fallback, compute_alignment_offset};

pub(crate) fn compute_uniform_track_offsets(
    count: usize,
    track_sz: f32,
    gap: f32,
    free: f32,
    align: AlignContent,
    start_inset: f32,
) -> Vec<f32> {
    let mut offsets = Vec::with_capacity(count);
    let mode = apply_alignment_fallback(free, count, align);
    let first_off = compute_alignment_offset(free, count, 0.0, mode, false, true);
    let step_off = compute_alignment_offset(free, count, 0.0, mode, false, false);
    let mut cursor = start_inset;
    for i in 0..count {
        let off = if i == 0 {
            first_off
        } else {
            cursor += gap;
            step_off
        };
        let pos = cursor + off;
        offsets.push(pos);
        cursor = pos + track_sz;
    }
    offsets
}

impl super::LayoutStore {
    #[inline]
    pub(super) fn overflow_uniform_grids(&mut self, except: Option<u64>) {
        if self.uniform_grids.is_empty() {
            return;
        }
        for (&gid, ug) in &mut self.uniform_grids {
            if Some(gid) != except {
                ug.dirty.step(UniformDirtyEvent::Overflow);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn cached_root_scrollable_overflow(
        &mut self,
        root: super::SlotId,
        available_space: Size<taffy::style::AvailableSpace>,
    ) -> Option<Rect<f32>> {
        use taffy::tree::{LayoutInput, RequestedAxis, RunMode, SizingMode};
        let parent_size = Size {
            width: available_space.width.into_option(),
            height: available_space.height.into_option(),
        };
        let input = LayoutInput {
            known_dimensions: Size::NONE,
            known_dimensions_are_definite: Size {
                width: false,
                height: false,
            },
            parent_size,
            available_space,
            sizing_mode: SizingMode::InherentSize,
            axis: RequestedAxis::Both,
            run_mode: RunMode::PerformLayout,
            vertical_margins_are_collapsible: Line::FALSE,
        };
        let idx = root.0 as usize;
        let slot = &mut self.slots[idx];
        let allow_mask = slot.child_len() != 0;
        let ignore_w = allow_mask && slot.style.ignores_parent_width();
        let ignore_h = allow_mask && slot.style.ignores_parent_height();
        slot.cache
            .get_masked(
                slot.cache_overflow,
                &self.cache_overflows,
                &input,
                ignore_w,
                ignore_h,
            )
            .map(|o| o.scrollable_overflow_rect)
    }
}
