//! Hit-test geometry, lazy screen-space hit indexing, turned-layer coordinate mapping, target
//! resolution and per-frame hit registration.
use super::*;

mod grid;
mod presented;
mod presented_cursor;
mod query;
mod register;

/// Per-frame hit-test lists built during paint in paint order and queried by pointer, wheel and
/// overlay hit testing. Kept together under `#[repr(C)]` because the per-node paint walk and
/// `keep_swap` read and swap all five lists together.
#[repr(C)]
pub(in crate::runtime) struct HitState {
    pub(in crate::runtime) hits: Vec<(NodeId, [f32; 4])>,
    /// What a wheel chains up from, in paint order: what takes input, every scroll view and every
    /// painted surface (`Runtime::chain_start`).
    pub(in crate::runtime) wheel_hits: Vec<(NodeId, [f32; 4])>,
    pub(in crate::runtime) overlay_hits: Vec<[f32; 4]>,
    /// This frame's help elements: (node, visible rect in points, `hits.len()` before it, the
    /// link of its text when the help is that link's).
    pub(in crate::runtime) help_hits: Vec<(NodeId, [f32; 4], usize, Option<usize>)>,
    /// The first help element this frame that `El::help_open` holds open, noted as its hit is
    /// pushed, so the tooltip finds it without walking `help_hits`.
    pub(in crate::runtime) help_held: Option<NodeId>,
    /// This frame's drop targets: (node, visible rect in points, `hits.len()` before it). Kept
    /// apart from `hits`, so a drop zone doesn't cover the context menus and help under it.
    pub(in crate::runtime) drop_hits: Vec<(NodeId, [f32; 4], usize)>,
    /// Lazily populated list of cursor candidates outside `hits` (disabled controls and
    /// enabled handler-less elements with an explicit `El::cursor`), stored as
    /// `(paint_rank, node_index, is_disabled_control)` in ascending paint order so
    /// `cursor_target` never scans the whole tree on every `CursorMoved`.
    disabled_cursor_cache: std::cell::RefCell<DisabledCursorCache>,
    /// Monotonic sequence bumped whenever frame hit tables are cleared, swapped, or rested.
    grid_seq: u64,
    /// Lazily built screen-space grids for `hits`, `wheel_hits`, `help_hits`, and `drop_hits`.
    /// Stays `None` (0 bytes allocated) whenever every list stays below `GRID_THRESHOLD`.
    grids: std::cell::RefCell<Option<Box<grid::HitGrids>>>,
}

impl HitState {
    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    pub(in crate::runtime) fn new() -> Self {
        Self {
            hits: Vec::new(),
            wheel_hits: Vec::new(),
            help_hits: Vec::new(),
            help_held: None,
            drop_hits: Vec::new(),
            overlay_hits: Vec::new(),
            disabled_cursor_cache: std::cell::RefCell::new(DisabledCursorCache::default()),
            grid_seq: 0,
            grids: std::cell::RefCell::new(None),
        }
    }

    #[inline]
    pub(in crate::runtime) fn grid_seq(&self) -> u64 { self.grid_seq }

    #[inline]
    pub(in crate::runtime) fn invalidate_grids(&mut self) {
        self.grid_seq = self.grid_seq.wrapping_add(1);
    }

    #[inline]
    pub(in crate::runtime) fn clear_frame_hits(&mut self) {
        self.hits.clear();
        self.wheel_hits.clear();
        self.invalidate_grids();
    }

    pub(in crate::runtime) fn clear_grids(&mut self) {
        self.invalidate_grids();
        *self.grids.get_mut() = None;
    }

    pub(in crate::runtime) fn clear_disabled_cursor_cache(&mut self) {
        let cache = self.disabled_cursor_cache.get_mut();
        cache.stamp = None;
        crate::runtime::rest::shrink_clear(&mut cache.entries, 32);
    }

    /// Retained heap bytes of frame hit lists, disabled-cursor cache, and lazy spatial hit grids.
    pub(in crate::runtime) fn retained_bytes(&self) -> usize {
        #[inline(always)] fn vb<T>(v: &Vec<T>) -> usize { v.capacity().saturating_mul(size_of::<T>()) }
        let cursor_bytes = self
            .disabled_cursor_cache
            .try_borrow()
            .map_or(0, |c| vb(&c.entries));
        let grid_bytes = self
            .grids
            .try_borrow()
            .ok()
            .and_then(|g| g.as_deref().map(grid::HitGrids::retained_bytes))
            .unwrap_or(0);
        vb(&self.hits)
            .saturating_add(vb(&self.wheel_hits))
            .saturating_add(vb(&self.overlay_hits))
            .saturating_add(vb(&self.help_hits))
            .saturating_add(vb(&self.drop_hits))
            .saturating_add(cursor_bytes)
            .saturating_add(grid_bytes)
    }

    #[inline]
    pub(in crate::runtime) fn overlay_hits(&self) -> &[[f32; 4]] { &self.overlay_hits }

    #[inline]
    pub(in crate::runtime) fn hits(&self) -> &[(NodeId, [f32; 4])] { &self.hits }

    #[inline]
    pub(in crate::runtime) fn hits_len(&self) -> usize { self.hits.len() }

    #[inline]
    pub(in crate::runtime) fn hits_since(&self, seq: usize) -> &[(NodeId, [f32; 4])] {
        &self.hits[seq.min(self.hits.len())..]
    }

    #[inline]
    pub(in crate::runtime) fn help_hits(&self) -> &[(NodeId, [f32; 4], usize, Option<usize>)] { &self.help_hits }

    #[inline]
    pub(in crate::runtime) fn has_help_hits(&self) -> bool { !self.help_hits.is_empty() }

    #[inline]
    pub(in crate::runtime) fn clear_help_hits(&mut self) {
        self.help_hits.clear();
        self.help_held = None;
        self.invalidate_grids();
    }

    #[inline]
    pub(in crate::runtime) fn clear_drop_hits(&mut self) {
        self.drop_hits.clear();
        self.invalidate_grids();
    }

    #[inline]
    pub(in crate::runtime) fn push_hit(&mut self, id: NodeId, rect: [f32; 4]) {
        self.hits.push((id, rect));
    }

    #[inline]
    pub(in crate::runtime) fn push_wheel_hit(&mut self, id: NodeId, rect: [f32; 4]) {
        if rect[2] > rect[0] && rect[3] > rect[1] {
            self.wheel_hits.push((id, rect));
        }
    }

    #[inline]
    pub(in crate::runtime) fn push_overlay_hit(&mut self, rect: [f32; 4]) {
        self.overlay_hits.push(rect);
    }

    /// During `build`: node `id` (or its `link`) has help and draws visible over `rect`
    /// (points, x0 y0 x1 y1), after the first `seq` hits.
    #[inline]
    pub(in crate::runtime) fn push_help_hit(&mut self, id: NodeId, rect: [f32; 4], seq: usize, link: Option<usize>) {
        if rect[2] > rect[0] && rect[3] > rect[1] {
            self.help_hits.push((id, rect, seq, link));
        }
    }

    /// During `build`: drop target `id` draws visible over `rect`, after the first `seq` hits.
    #[inline]
    pub(in crate::runtime) fn push_drop_hit(&mut self, id: NodeId, rect: [f32; 4], seq: usize) {
        if rect[2] > rect[0] && rect[3] > rect[1] {
            self.drop_hits.push((id, rect, seq));
        }
    }

    /// Walks hits top-to-bottom and returns the first match from `f` (used by non-point queries
    /// such as `pointer_lock_target`).
    #[inline]
    pub(in crate::runtime) fn find_hit<T>(&self, mut f: impl FnMut(NodeId, [f32; 4]) -> Option<T>) -> Option<T> {
        self.hits.iter().rev().find_map(|&(id, r)| f(id, r))
    }

    /// Topmost resolved hit or drop zone at the point: whichever painted later wins.
    #[inline]
    pub(in crate::runtime) fn top_drop_or_hit(
        &self,
        mut contains: impl FnMut(NodeId, [f32; 4]) -> bool,
        mut resolve: impl FnMut(NodeId) -> Option<usize>,
    ) -> Option<usize> {
        let hit = self.hits.iter().enumerate().rev()
            .find_map(|(k, &(id, r))| contains(id, r).then(|| resolve(id)).flatten().map(|i| (k, i)));
        let zone = self.drop_hits.iter().rev()
            .find_map(|&(id, r, seq)| contains(id, r).then(|| resolve(id)).flatten().map(|i| (seq, i)));
        match (hit, zone) {
            (Some((k, h)), Some((seq, z))) => Some(if k >= seq { h } else { z }),
            (h, z) => h.or(z).map(|(_, i)| i),
        }
    }
}

#[derive(Default)]
struct DisabledCursorCache {
    stamp: Option<(u64, u64, bool, usize)>,
    entries: Vec<(u32, u32, bool)>,
    #[cfg(test)]
    rebuilds: usize,
}

#[cfg(test)]
#[path = "../hit_tests.rs"]
mod tests;

#[cfg(test)]
mod index_tests;

#[cfg(test)]
mod presented_cursor_tests;
