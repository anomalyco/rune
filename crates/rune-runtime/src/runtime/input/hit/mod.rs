//! Hit-test geometry, lazy screen-space hit indexing, turned-layer coordinate mapping, target
//! resolution and per-frame hit registration.
use super::*;

#[doc(hidden)] pub mod grid;
#[doc(hidden)] pub mod large_content;
#[doc(hidden)] pub mod packed;
#[doc(hidden)] pub mod presented;
#[doc(hidden)] pub mod presented_cursor;
#[doc(hidden)] pub mod query;
#[doc(hidden)] pub mod register;
#[doc(hidden)] pub mod spatial;

#[cfg(any(all(target_arch = "wasm32", target_os = "unknown"), any(test, feature = "test-helpers")))]
#[doc(hidden)] pub use grid::GRID_THRESHOLD;
pub use large_content::LargeContentItem;
#[doc(hidden)] pub use packed::PackedPick;

/// Per-frame hit-test lists built during paint in paint order and queried by pointer, wheel and
/// overlay hit testing. Kept together under `#[repr(C)]` because the per-node paint walk and
/// `keep_swap` read and swap all five lists together.
#[repr(C)]
#[doc(hidden)] pub struct HitState {
    #[doc(hidden)] pub hits: Vec<(NodeId, [f32; 4])>,
    /// What a wheel chains up from, in paint order: what takes input, every scroll view and every
    /// painted surface (`Runtime::chain_start`).
    #[doc(hidden)] pub wheel_hits: Vec<(NodeId, [f32; 4])>,
    #[doc(hidden)] pub overlay_hits: Vec<[f32; 4]>,
    /// This frame's help elements: (node, visible rect in points, `hits.len()` before it, the
    /// link of its text when the help is that link's).
    #[doc(hidden)] pub help_hits: Vec<(NodeId, [f32; 4], usize, Option<usize>)>,
    /// The first help element this frame that `El::help_open` holds open, noted as its hit is
    /// pushed, so the tooltip finds it without walking `help_hits`.
    #[doc(hidden)] pub help_held: Option<NodeId>,
    /// This frame's drop targets: (node, visible rect in points, `hits.len()` before it). Kept
    /// apart from `hits`, so a drop zone doesn't cover the context menus and help under it.
    #[doc(hidden)] pub drop_hits: Vec<(NodeId, [f32; 4], usize)>,
    /// Lazily populated list of cursor candidates outside `hits` (disabled controls and
    /// enabled handler-less elements with an explicit `El::cursor`), stored as
    /// `(paint_rank, node_index, is_disabled_control)` in ascending paint order so
    /// `cursor_target` never scans the whole tree on every `CursorMoved`.
    #[doc(hidden)] pub disabled_cursor_cache: std::cell::RefCell<DisabledCursorCache>,
    /// Monotonic sequence bumped whenever frame hit tables are cleared, swapped, or rested.
    grid_seq: u64,
    /// `grid_seq` right before `clear_frame_hits` cleared `hits`, so an unchanged paint carries
    /// its cached `hits` spatial grid and `present_hits` set across twin-buffer swaps.
    prev_hits_seq: u64,
    /// Lazily built screen-space grids for `hits`, `wheel_hits`, `help_hits`, and `drop_hits`.
    /// Stays `None` (0 bytes allocated) whenever every list stays below `GRID_THRESHOLD`.
    #[doc(hidden)] pub grids: std::cell::RefCell<Option<Box<grid::HitGrids>>>,
    /// Packed `24 B` hit entries baked during `register_node_hits` (or lazily from `hits`),
    /// avoiding `NodeIndex` lookups and `Node`/`Cold` pointer chases on point queries.
    packed_hits: std::cell::RefCell<packed::PackedHits>,
    /// Lazy screen-space spatial index over drawn nodes for O(1) `Runtime::element_at`.
    pick_grid: std::cell::RefCell<Option<Box<packed::PickGrid>>>,
    /// Coalesced non-zero `spatial_id` runs covering `hits` (`0 B` heap when unused).
    #[doc(hidden)] pub spatial_runs: Vec<(std::ops::Range<u32>, u16)>,
    /// Coalesced non-zero `spatial_id` runs covering `wheel_hits`.
    #[doc(hidden)] pub wheel_spatial_runs: Vec<(std::ops::Range<u32>, u16)>,
    /// Coalesced non-zero `spatial_id` runs covering `help_hits`.
    #[doc(hidden)] pub help_spatial_runs: Vec<(std::ops::Range<u32>, u16)>,
    /// Coalesced non-zero `spatial_id` runs covering `drop_hits`.
    #[doc(hidden)] pub drop_spatial_runs: Vec<(std::ops::Range<u32>, u16)>,
    /// Whether any `El::hit` overlay region was registered inside a non-zero spatial scope this frame.
    #[doc(hidden)] pub has_spatial_overlay_hit: bool,
    /// Lazy per-run content-local `SpatialGrid`s keyed by `GridStamp` (preserved across pure scroll).
    chunk_grids: std::cell::RefCell<Option<Box<spatial::ChunkGrids>>>,
}

impl HitState {
    // Single-caller constructor for `RuntimeCore::new`; inlined so it stays in its caller's
    // codegen unit instead of shifting partitioning and dropping inlining in the paint walk.
    #[inline]
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            hits: Vec::new(),
            wheel_hits: Vec::new(),
            help_hits: Vec::new(),
            help_held: None,
            drop_hits: Vec::new(),
            overlay_hits: Vec::new(),
            disabled_cursor_cache: std::cell::RefCell::new(DisabledCursorCache::default()),
            grid_seq: 0,
            prev_hits_seq: 0,
            grids: std::cell::RefCell::new(None),
            packed_hits: std::cell::RefCell::new(packed::PackedHits::default()),
            pick_grid: std::cell::RefCell::new(None),
            spatial_runs: Vec::new(),
            wheel_spatial_runs: Vec::new(),
            help_spatial_runs: Vec::new(),
            drop_spatial_runs: Vec::new(),
            has_spatial_overlay_hit: false,
            chunk_grids: std::cell::RefCell::new(None),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn grid_seq(&self) -> u64 { self.grid_seq }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn hits_grid_rebuilds(&self) -> usize {
        self.grids.borrow().as_deref().map_or(0, |g| g.hits.rebuilds)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn chunk_grid_rebuilds(&self) -> usize {
        self.chunk_grids.borrow().as_deref().map_or(0, spatial::ChunkGrids::total_rebuilds)
    }

    #[inline]
    #[doc(hidden)] pub fn invalidate_grids(&mut self) {
        self.grid_seq = self.grid_seq.wrapping_add(1);
    }

    #[inline]
    #[doc(hidden)] pub fn clear_frame_hits(&mut self, retry: bool) {
        let prev_seq = self.grid_seq;
        if !retry {
            self.prev_hits_seq = prev_seq;
        }
        self.hits.clear();
        self.wheel_hits.clear();
        self.spatial_runs.clear();
        self.wheel_spatial_runs.clear();
        self.has_spatial_overlay_hit = false;
        self.invalidate_grids();
        self.packed_hits
            .get_mut()
            .begin_frame(prev_seq, self.grid_seq, retry);
    }

    /// Appends baked `24 B` [`packed::HitEntry`] records for `hits[hits_before..hits_after]`
    /// while `Node` is hot in L1 during `register_node_hits`.
    #[inline]
    #[doc(hidden)] pub fn record_packed_hits(
        &mut self,
        hits_before: usize,
        hits_after: usize,
        nodes_gen: u64,
        commit_gen: u64,
        meta: (u32, u16, u16),
        drawn: Option<[f32; 4]>,
    ) {
        let cur_seq = self.grid_seq;
        let packed = self.packed_hits.get_mut();
        if packed.recording_pending && hits_before == 0 {
            packed.entries.clear();
            packed.stamp = None;
            packed.recording = true;
            packed.recording_pending = false;
            packed.recorded_seq = cur_seq;
            packed.recorded_nodes_gen = nodes_gen;
            packed.recorded_commit_gen = commit_gen;
        }
        if packed.recording && packed.entries.len() == hits_before {
            let (node_idx, base_flags, turn_plus_one) = meta;
            let unit_aligned = (base_flags & packed::HIT_UNIT_AXIS_ALIGNED) != 0;
            for &(_, rect) in &self.hits[hits_before..hits_after] {
                let mut flags = base_flags;
                if unit_aligned && drawn.is_some_and(|d| packed::rect_matches_drawn_bits(rect, d)) {
                    flags |= packed::HIT_RECT_IS_DRAWN;
                }
                packed.entries.push(packed::HitEntry {
                    rect,
                    node_idx,
                    flags,
                    turn_plus_one,
                });
            }
        } else {
            packed.recording = false;
            packed.recording_pending = false;
        }
    }

    /// Copies (and optionally translates by `shift_pt`) a previous-frame `PaintKeep` hit slice
    /// `prev_range` into `packed_hits` when `prev_entries` aligns 1:1 with `PaintKeep::hits` on
    /// the same `(nodes_gen, commit_gen)` and carries no turned layers. Falls back cleanly by
    /// cancelling live recording whenever topology/commit changed or a rotated entry is encountered,
    /// triggering the lazy fallback rebuild on the next point query.
    #[inline]
    #[doc(hidden)] pub fn copy_kept_packed_hits(
        &mut self,
        prev_range: std::ops::Range<usize>,
        prev_hits_len: usize,
        hits_before: usize,
        nodes_gen: u64,
        commit_gen: u64,
        shift_pt: Option<[f32; 2]>,
    ) {
        if prev_range.is_empty() {
            return;
        }
        let cur_seq = self.grid_seq;
        let packed = self.packed_hits.get_mut();
        if packed.recording_pending && hits_before == 0 {
            packed.entries.clear();
            packed.stamp = None;
            packed.recording = true;
            packed.recording_pending = false;
            packed.recorded_seq = cur_seq;
            packed.recorded_nodes_gen = nodes_gen;
            packed.recorded_commit_gen = commit_gen;
        }
        let valid = packed.recording
            && packed.entries.len() == hits_before
            && packed.recorded_nodes_gen == nodes_gen
            && packed.recorded_commit_gen == commit_gen
            && packed.prev_meta == Some((nodes_gen, commit_gen, 0, prev_hits_len))
            && prev_range.end <= packed.prev_entries.len();
        if !valid {
            packed.recording = false;
            packed.recording_pending = false;
            return;
        }
        // Any turned entry carries a frame-local `turn_plus_one` index into `turn_scratch` and
        // unturned coordinates, so fail closed to the lazy rebuild if a turned entry is present.
        let src = &packed.prev_entries[prev_range];
        if src.iter().any(|e| (e.flags & packed::HIT_HAS_TURN) != 0) {
            packed.recording = false;
            packed.recording_pending = false;
            return;
        }
        if let Some([dx, dy]) = shift_pt {
            packed.entries.reserve(src.len());
            for &entry in src {
                let mut shifted = entry;
                shifted.rect = [
                    entry.rect[0] + dx,
                    entry.rect[1] + dy,
                    entry.rect[2] + dx,
                    entry.rect[3] + dy,
                ];
                // Shifting by `[dx, dy]` can alter `(x1 - x0)` by 1 ULP relative to `paint.drawn`,
                // so clear `HIT_RECT_IS_DRAWN` and let `picked_fast` read `paint.drawn[node_idx]`.
                shifted.flags &= !packed::HIT_RECT_IS_DRAWN;
                packed.entries.push(shifted);
            }
        } else {
            packed.entries.extend_from_slice(src);
        }
    }

    /// Cancels live `packed_hits` recording when a non-base slice appends to `hits` directly
    /// or mutates hit geometry out of band.
    #[inline]
    #[doc(hidden)] pub fn abort_packed_recording(&mut self) {
        let packed = self.packed_hits.get_mut();
        packed.recording = false;
        packed.recording_pending = false;
    }

    /// Mirrors recomputed `hits[start..]` rects into live-recorded `packed_hits.entries[start..]`
    /// after fractional-scroll `recompute_shifted_hit_y` so packed and base rects never diverge.
    #[inline]
    #[doc(hidden)] pub fn sync_recorded_packed_hit_rects_from(&mut self, start: usize) {
        let packed = self.packed_hits.get_mut();
        if !packed.recording {
            return;
        }
        if packed.entries.len() != self.hits.len() || start > packed.entries.len() {
            packed.recording = false;
            packed.recording_pending = false;
            return;
        }
        for (entry, &(_, rect)) in packed.entries[start..].iter_mut().zip(&self.hits[start..]) {
            entry.rect = rect;
        }
    }

    /// True when the cached [`packed::PickGrid`] already proved no node in `nodes_gen` carries
    /// any `El::data` attribute, letting [`RuntimeCore::picked`] skip its ancestor walk.
    #[inline]
    #[doc(hidden)] pub fn pick_grid_knows_no_data(&self, nodes_gen: u64) -> bool {
        self.pick_grid
            .borrow()
            .as_deref()
            .is_some_and(|pg| pg.knows_no_data(nodes_gen))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn pick_grid_rebuilds(&self) -> usize {
        self.pick_grid.borrow().as_deref().map_or(0, |pg| pg.rebuilds)
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn packed_hits_rebuilds(&self) -> usize {
        self.packed_hits.borrow().rebuilds
    }

    /// Re-stamps cached `hits` spatial grid, `present_hits` ID set, and packed hit entries when
    /// the newly painted `hits` slice is bit-identical to the previous frame (`!any_turned`, same
    /// scale and tree).
    #[inline]
    #[doc(hidden)] pub fn carry_unchanged_hits_grid(
        &mut self,
        prev_ptr: *const (),
        viewport: (f32, f32),
        scale_bits: u32,
        nodes_gen: u64,
    ) {
        let prev_seq = self.prev_hits_seq;
        let cur_seq = self.grid_seq;
        let len = self.hits.len();
        let cur_ptr = self.hits.as_ptr().cast();
        self.packed_hits
            .get_mut()
            .carry_unchanged(prev_seq, cur_seq, len, prev_ptr, cur_ptr, nodes_gen);
        let Some(grids) = self.grids.get_mut().as_deref_mut() else { return };
        let vp = [viewport.0.to_bits(), viewport.1.to_bits()];
        if grids.hits.stamp == Some(grid::GridStamp {
            seq: prev_seq, len, ptr: prev_ptr, viewport: vp, scale_bits, turn_len: 0, nodes_gen,
        }) {
            grids.hits.stamp = Some(grid::GridStamp {
                seq: cur_seq, len, ptr: cur_ptr, viewport: vp, scale_bits, turn_len: 0, nodes_gen,
            });
        }
        if grids.present_hits.stamp == Some((prev_seq, len, prev_ptr)) {
            grids.present_hits.stamp = Some((cur_seq, len, cur_ptr));
        }
    }

    #[inline]
    #[doc(hidden)] pub fn has_present_hits_stamp(&mut self) -> bool {
        self.grids.get_mut().as_deref().is_some_and(|g| g.present_hits.stamp.is_some())
    }

    /// Re-stamps cached `present_hits` ID set across twin-buffer swaps when the newly painted
    /// `hits` slice contains the exact same node IDs, even across a commit (`!was_built`).
    #[inline]
    #[doc(hidden)] pub fn carry_unchanged_present_hits(&mut self, prev_ptr: *const ()) {
        let Some(grids) = self.grids.get_mut().as_deref_mut() else { return };
        let prev_seq = self.prev_hits_seq;
        let cur_seq = self.grid_seq;
        let len = self.hits.len();
        let cur_ptr = self.hits.as_ptr().cast();
        if grids.present_hits.stamp == Some((prev_seq, len, prev_ptr)) {
            grids.present_hits.stamp = Some((cur_seq, len, cur_ptr));
        }
    }

    #[doc(hidden)] pub fn clear_grids(&mut self) {
        self.invalidate_grids();
        *self.grids.get_mut() = None;
        self.packed_hits.get_mut().clear();
        *self.pick_grid.get_mut() = None;
        *self.chunk_grids.get_mut() = None;
    }

    #[doc(hidden)] pub fn clear_disabled_cursor_cache(&mut self) {
        let cache = self.disabled_cursor_cache.get_mut();
        cache.stamp = None;
        crate::runtime::rest::shrink_clear(&mut cache.entries, 32);
    }

    /// Retained heap bytes of frame hit lists, disabled-cursor cache, and lazy spatial hit grids.
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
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
        let packed_bytes = self
            .packed_hits
            .try_borrow()
            .map_or(0, |p| p.retained_bytes());
        let pick_bytes = self
            .pick_grid
            .try_borrow()
            .ok()
            .and_then(|p| p.as_deref().map(packed::PickGrid::retained_bytes))
            .unwrap_or(0);
        let chunk_bytes = self
            .chunk_grids
            .try_borrow()
            .ok()
            .and_then(|c| c.as_deref().map(spatial::ChunkGrids::retained_bytes))
            .unwrap_or(0);
        vb(&self.hits)
            .saturating_add(vb(&self.wheel_hits))
            .saturating_add(vb(&self.overlay_hits))
            .saturating_add(vb(&self.help_hits))
            .saturating_add(vb(&self.drop_hits))
            .saturating_add(vb(&self.spatial_runs))
            .saturating_add(vb(&self.wheel_spatial_runs))
            .saturating_add(vb(&self.help_spatial_runs))
            .saturating_add(vb(&self.drop_spatial_runs))
            .saturating_add(cursor_bytes)
            .saturating_add(grid_bytes)
            .saturating_add(packed_bytes)
            .saturating_add(pick_bytes)
            .saturating_add(chunk_bytes)
    }

    #[inline]
    #[doc(hidden)] pub fn overlay_hits(&self) -> &[[f32; 4]] { &self.overlay_hits }

    #[inline]
    #[doc(hidden)] pub fn hits(&self) -> &[(NodeId, [f32; 4])] { &self.hits }

    #[inline]
    #[doc(hidden)] pub fn hits_len(&self) -> usize { self.hits.len() }

    #[inline]
    #[doc(hidden)] pub fn hits_since(&self, seq: usize) -> &[(NodeId, [f32; 4])] {
        &self.hits[seq.min(self.hits.len())..]
    }

    #[inline]
    #[doc(hidden)] pub fn help_hits(&self) -> &[(NodeId, [f32; 4], usize, Option<usize>)] { &self.help_hits }

    #[inline]
    #[doc(hidden)] pub fn has_help_hits(&self) -> bool { !self.help_hits.is_empty() }

    #[inline]
    #[doc(hidden)] pub fn clear_help_hits(&mut self) {
        let had = !self.help_hits.is_empty() || self.help_held.is_some();
        self.help_hits.clear();
        self.help_spatial_runs.clear();
        self.help_held = None;
        if had {
            self.invalidate_grids();
        }
    }

    #[inline]
    #[doc(hidden)] pub fn clear_drop_hits(&mut self) {
        self.drop_spatial_runs.clear();
        if !self.drop_hits.is_empty() {
            self.drop_hits.clear();
            self.invalidate_grids();
        }
    }

    /// Coalesces newly appended hit ranges (from `*_before` to current lengths) under `sid`.
    #[inline]
    #[doc(hidden)] pub fn record_spatial_since(
        &mut self,
        hits_before: usize,
        wheel_before: usize,
        overlay_before: usize,
        help_before: usize,
        drop_before: usize,
        sid: u16,
    ) {
        if sid == 0 {
            return;
        }
        spatial::push_spatial_run(&mut self.spatial_runs, hits_before, self.hits.len(), sid);
        spatial::push_spatial_run(&mut self.wheel_spatial_runs, wheel_before, self.wheel_hits.len(), sid);
        spatial::push_spatial_run(&mut self.help_spatial_runs, help_before, self.help_hits.len(), sid);
        spatial::push_spatial_run(&mut self.drop_spatial_runs, drop_before, self.drop_hits.len(), sid);
        if self.overlay_hits.len() > overlay_before {
            self.has_spatial_overlay_hit = true;
        }
    }

    /// Synchronizes `packed_hits.recorded_seq` with `self.grid_seq` after clearing sibling hit
    /// tables (`help_hits`, `drop_hits`) at frame start, strictly while live recording is pending
    /// on an empty `hits` list.
    #[inline]
    #[doc(hidden)] pub fn sync_pending_packed_seq(&mut self) {
        let packed = self.packed_hits.get_mut();
        if packed.recording_pending && self.hits.is_empty() {
            packed.recorded_seq = self.grid_seq;
        }
    }

    /// Finalizes live-recorded `packed_hits` at the end of a paint frame, validating that
    /// `recorded_seq` still matches `self.grid_seq` (no out-of-band hit mutation occurred) and
    /// that `entries.len() == hits.len()`.
    #[inline]
    #[doc(hidden)] pub fn finish_frame_packed_hits(&mut self, nodes_gen: u64, commit_gen: u64) {
        let packed = self.packed_hits.get_mut();
        if packed.recording
            && packed.recorded_seq == self.grid_seq
            && packed.recorded_nodes_gen == nodes_gen
            && packed.recorded_commit_gen == commit_gen
            && packed.entries.len() == self.hits.len()
        {
            // Live recording completed in lockstep with `self.hits`; leave `recording = true` so
            // `rebuild_packed_hits` promotes it in O(1) on first query and `begin_frame` can
            // snapshot it into `prev_entries` even if the frame received no pointer queries.
        } else if packed.recording_pending
            && packed.recorded_seq == self.grid_seq
            && self.hits.is_empty()
        {
            packed.entries.clear();
            packed.recording = true;
            packed.recording_pending = false;
            packed.recorded_nodes_gen = nodes_gen;
            packed.recorded_commit_gen = commit_gen;
        } else {
            packed.recording = false;
            packed.recording_pending = false;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn push_hit(&mut self, id: NodeId, rect: [f32; 4]) {
        self.hits.push((id, rect));
    }

    #[inline]
    #[doc(hidden)] pub fn push_wheel_hit(&mut self, id: NodeId, rect: [f32; 4]) {
        if rect[2] > rect[0] && rect[3] > rect[1] {
            self.wheel_hits.push((id, rect));
        }
    }

    #[inline]
    #[doc(hidden)] pub fn push_overlay_hit(&mut self, rect: [f32; 4]) {
        self.overlay_hits.push(rect);
    }

    /// During `build`: node `id` (or its `link`) has help and draws visible over `rect`
    /// (points, x0 y0 x1 y1), after the first `seq` hits.
    #[inline]
    #[doc(hidden)] pub fn push_help_hit(&mut self, id: NodeId, rect: [f32; 4], seq: usize, link: Option<usize>) {
        if rect[2] > rect[0] && rect[3] > rect[1] {
            self.help_hits.push((id, rect, seq, link));
        }
    }

    /// During `build`: drop target `id` draws visible over `rect`, after the first `seq` hits.
    #[inline]
    #[doc(hidden)] pub fn push_drop_hit(&mut self, id: NodeId, rect: [f32; 4], seq: usize) {
        if rect[2] > rect[0] && rect[3] > rect[1] {
            self.drop_hits.push((id, rect, seq));
        }
    }

    /// Walks hits top-to-bottom and returns the first match from `f` (used by non-point queries
    /// such as `pointer_lock_target`).
    #[inline]
    #[doc(hidden)] pub fn find_hit<T>(&self, mut f: impl FnMut(NodeId, [f32; 4]) -> Option<T>) -> Option<T> {
        self.hits.iter().rev().find_map(|&(id, r)| f(id, r))
    }

    /// Topmost resolved hit or drop zone at the point: whichever painted later wins.
    #[inline]
    #[doc(hidden)] pub fn top_drop_or_hit(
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
#[doc(hidden)] pub struct DisabledCursorCache {
    stamp: Option<(u64, u64, bool, usize)>,
    #[doc(hidden)] pub entries: Vec<(u32, u32, bool)>,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub rebuilds: usize,
}
