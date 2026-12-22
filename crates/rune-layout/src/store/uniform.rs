//! Uniform fixed-track CSS Grid cache and `O(dirty)` dirty-cell tracking state machine.

use crate::geom::Rect;
use crate::length::{GridTrack, TrackDef};
use crate::style::LayoutStyle;
use crate::types::{AlignContent, AlignItems, BoxSizing, Direction, Display, GridAutoFlow, Position};

use super::tables::KeyMap;

pub(crate) const MAX_UNIFORM_GRID_DIRTY: usize = 64;

/// Explicit state machine tracking which direct child ordinals dirtied since the last full solve.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) enum UniformDirtyState {
    #[default]
    Clean,
    Dirty { len: u8, validated: bool, mask: u64, indices: [u32; MAX_UNIFORM_GRID_DIRTY] },
    /// All direct children passed uniform validation (typically during `ComputeSize`), so a later
    /// `PerformLayout` can skip re-scanning them while still running a full uniform pass because
    /// cached layout outputs (`overflow`, `first_baseline`, origins) are unpopulated.
    Prevalidated,
    Overflow,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UniformDirtyEvent {
    MarkChild(u32),
    Overflow,
}

impl UniformDirtyState {
    #[inline]
    pub(crate) fn step(&mut self, event: UniformDirtyEvent) {
        match event {
            UniformDirtyEvent::Overflow => *self = Self::Overflow,
            UniformDirtyEvent::MarkChild(idx) => match self {
                Self::Overflow => {}
                // A `Prevalidated` entry carries no cached `PerformLayout` output, so any dirty
                // child must drop to `Overflow` rather than entering `Dirty` incremental mode.
                Self::Prevalidated => *self = Self::Overflow,
                Self::Clean => {
                    let mut indices = [0u32; MAX_UNIFORM_GRID_DIRTY];
                    indices[0] = idx;
                    *self = Self::Dirty {
                        len: 1,
                        validated: false,
                        mask: 1u64 << (idx & 63),
                        indices,
                    };
                }
                Self::Dirty { len, validated, mask, indices } => {
                    // Clear `validated` before deduplicating: the same ordinal may be re-dirtied
                    // across commits after changing to a non-uniform style.
                    *validated = false;
                    let n = *len as usize;
                    let bit = 1u64 << (idx & 63);
                    if (*mask & bit) != 0 && indices[..n].contains(&idx) {
                        return;
                    }
                    if n >= MAX_UNIFORM_GRID_DIRTY {
                        *self = Self::Overflow;
                    } else {
                        *mask |= bit;
                        indices[n] = idx;
                        *len += 1;
                    }
                }
            },
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn dirty_slice(&self) -> Option<&[u32]> {
        match self {
            Self::Clean => Some(&[]),
            Self::Dirty { len, indices, .. } => Some(&indices[..*len as usize]),
            Self::Prevalidated | Self::Overflow => None,
        }
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn is_prevalidated(&self) -> bool {
        matches!(self, Self::Prevalidated)
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn all_children_validated(&self) -> bool {
        matches!(self, Self::Clean | Self::Prevalidated | Self::Dirty { validated: true, .. })
    }

    #[cfg_attr(not(feature = "size-lean"), inline(always))]
    pub(crate) fn mark_validated(&mut self) {
        match self {
            Self::Clean | Self::Prevalidated => {}
            Self::Dirty { validated, .. } => *validated = true,
            Self::Overflow => *self = Self::Prevalidated,
        }
    }
}

/// Container signature validating whether a cached uniform grid layout can be incrementally updated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct UniformGridSig {
    pub(crate) child_count: usize,
    pub(crate) cols: u32,
    pub(crate) rows: u32,
    pub(crate) col_w_bits: u32,
    pub(crate) row_h_bits: u32,
    pub(crate) gap_w_bits: u32,
    pub(crate) gap_h_bits: u32,
    pub(crate) pad_bits: [u32; 4],
    pub(crate) border_bits: [u32; 4],
    pub(crate) outer_w_bits: u32,
    pub(crate) outer_h_bits: u32,
    pub(crate) align_items: AlignItems,
    pub(crate) justify_items: AlignItems,
    pub(crate) align_content: AlignContent,
    pub(crate) justify_content: AlignContent,
    pub(crate) flow: GridAutoFlow,
}

/// Tracks extreme scrollable overflow edges with holder multiplicity so incremental uniform-grid
/// updates can detect when a dirty cell shrinks an active boundary and request a full rescan.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct OverflowEdges {
    pub(crate) rect: Rect<f32>,
    count: [u32; 4],
    holder: [Option<u32>; 4],
    pub(crate) finite: bool,
}

impl OverflowEdges {
    #[inline]
    pub(crate) const fn new() -> Self {
        Self { rect: Rect::ZERO, count: [u32::MAX; 4], holder: [None; 4], finite: true }
    }

    #[inline]
    fn edge_value(&self, e: usize) -> f32 {
        match e { 0 => self.rect.left, 1 => self.rect.top, 2 => self.rect.right, _ => self.rect.bottom }
    }

    #[inline]
    fn set_edge_value(&mut self, e: usize, v: f32) {
        match e { 0 => self.rect.left = v, 1 => self.rect.top = v, 2 => self.rect.right = v, _ => self.rect.bottom = v }
    }

    #[inline]
    fn record_edge(&mut self, e: usize, order: u32, val: f32, is_min: bool) {
        let cur = self.edge_value(e);
        if (is_min && val < cur) || (!is_min && val > cur) {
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
    pub(crate) fn push_full(&mut self, order: u32, contrib: Rect<f32>) {
        if !contrib.left.is_finite() || !contrib.top.is_finite() || !contrib.right.is_finite() || !contrib.bottom.is_finite() {
            self.rect = self.rect.union(contrib);
            self.finite = false;
            return;
        }
        self.record_edge(0, order, contrib.left, true);
        self.record_edge(1, order, contrib.top, true);
        self.record_edge(2, order, contrib.right, false);
        self.record_edge(3, order, contrib.bottom, false);
    }

    /// Applies deduplicated `(order, contrib)` updates. Returns `false` if any boundary cannot be
    /// proven non-shrinking (or became non-finite), signalling the caller to run a full scan.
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
                let val = match e { 0 => contrib.left, 1 => contrib.top, 2 => contrib.right, _ => contrib.bottom };
                if !val.is_finite() {
                    return false;
                }
                if next.holder[e] == Some(ord) {
                    holder_touched = true;
                    if val.to_bits() == cur_bits {
                        holder_hit = true;
                    }
                }
                if (is_min && val < cur) || (!is_min && val > cur) {
                    if best_count == 0 || (is_min && val < best_val) || (!is_min && val > best_val) {
                        best_val = val;
                        best_count = 1;
                        best_first = ord;
                    } else if val.to_bits() == best_val.to_bits() {
                        best_count = best_count.saturating_add(1);
                    }
                } else if val.to_bits() == cur_bits {
                    dirty_match.get_or_insert(ord);
                } else {
                    misses = misses.saturating_add(1);
                }
            }
            if best_count > 0 {
                next.set_edge_value(e, best_val);
                next.count[e] = best_count;
                next.holder[e] = Some(best_first);
            } else if next.count[e] == u32::MAX {
                // Pinned at +0.0 by Rect::ZERO.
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
/// Cached layout state for a uniform fixed-track CSS Grid container.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct UniformGridCache {
    pub(crate) sig: UniformGridSig,
    pub(crate) col_origin: f32,
    pub(crate) row_origin: f32,
    pub(crate) col_step: f32,
    pub(crate) row_step: f32,
    pub(crate) first_baseline: Option<f32>,
    pub(crate) overflow: OverflowEdges,
    pub(crate) is_scroll_container: bool,
    pub(crate) dirty: UniformDirtyState,
}

impl UniformGridCache {
    /// Builds a child-proof-only entry from `ComputeSize` with `overflow.finite = false` so it can
    /// never be mistaken for a cached `PerformLayout` result.
    #[inline]
    pub(crate) fn prevalidated(sig: UniformGridSig) -> Self {
        let mut overflow = OverflowEdges::new();
        overflow.finite = false;
        Self {
            sig,
            col_origin: 0.0,
            row_origin: 0.0,
            col_step: 0.0,
            row_step: 0.0,
            first_baseline: None,
            overflow,
            is_scroll_container: false,
            dirty: UniformDirtyState::Prevalidated,
        }
    }

    /// Replaces an invalidated cache entry with a `ComputeSize` child-proof-only marker.
    #[inline]
    pub(crate) fn reset_prevalidated(&mut self, sig: UniformGridSig) {
        self.sig = sig;
        self.overflow.finite = false;
        self.dirty = UniformDirtyState::Prevalidated;
    }

    #[inline]
    pub(crate) fn heap_bytes(&self) -> usize {
        0
    }
}

#[cfg_attr(not(feature = "size-lean"), inline(always))]
pub(crate) fn rect_bits(r: Rect<f32>) -> [u32; 4] {
    [r.left.to_bits(), r.right.to_bits(), r.top.to_bits(), r.bottom.to_bits()]
}

/// Inspects an explicit grid axis template:
/// - `Some(None)`: template is absent or empty (may fall back to uniform `auto_rows`/`auto_cols`).
/// - `Some(Some((count, px)))`: all explicit tracks share the same non-negative fixed length.
/// - `None`: nonuniform explicit tracks, non-fixed track, or `AutoRepeat` (must bail out).
#[inline]
pub(crate) fn inspect_uniform_axis(def: Option<&TrackDef>) -> Option<Option<(usize, f32)>> {
    let Some(def) = def else { return Some(None) };
    let TrackDef::Explicit(tracks) = def else { return None };
    if tracks.is_empty() {
        return Some(None);
    }
    let first = tracks[0].fixed_length()?;
    if tracks[1..].iter().all(|t| t.fixed_length() == Some(first)) {
        Some(Some((tracks.len(), first)))
    } else {
        None
    }
}

#[inline]
pub(crate) fn inspect_uniform_auto(auto: &[GridTrack]) -> Option<Option<f32>> {
    if auto.is_empty() {
        return Some(None);
    }
    let first = auto[0].fixed_length()?;
    if auto[1..].iter().all(|t| t.fixed_length() == Some(first)) {
        Some(Some(first))
    } else {
        None
    }
}

#[inline]
pub(crate) fn is_uniform_grid_container(style: &LayoutStyle) -> bool {
    style.display() == Display::Grid
        && style.direction() == Direction::Ltr
        && style.box_sizing() == BoxSizing::BorderBox
        && style.aspect_ratio().is_none()
        && style.scrollbar_width() == 0.0
        && !style.grid_auto_flow().is_dense()
}

#[inline]
pub(crate) fn is_uniform_grid_child(style: &LayoutStyle) -> bool {
    style.display() != Display::None
        && !style.position().is_out_of_flow()
        && matches!(style.position(), Position::Static | Position::Relative)
        && style.order() == 0
        && style.aspect_ratio().is_none()
        && style.grid_row() == crate::length::AUTO_GRID_LINE
        && style.grid_column() == crate::length::AUTO_GRID_LINE
}

#[inline]
pub(crate) fn invalidate_uniform_grid_ancestor(
    uniform_grids: &mut KeyMap<UniformGridCache>,
    slot: u32,
    is_oof: bool,
) {
    let key = slot as u64;
    if is_oof {
        uniform_grids.remove(&key);
    } else if let Some(ug) = uniform_grids.get_mut(&key) {
        ug.dirty.step(UniformDirtyEvent::Overflow);
    }
}