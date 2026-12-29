//! Rest and trim of `PaintKeep` and paint-state scratch buffers: `1.125×` small/medium headroom
//! and `1.25×` quarter-octave large-allocation (`>= 128 KiB`) bucket helpers, retained byte
//! accounting, and hidden-window release.

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use crate::runtime::paint::keep::PaintKeep;
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use crate::runtime::paint::state::PaintState;

/// Byte threshold (`128 KiB`) where system allocators (notably Darwin `libmalloc`'s
/// `SMALL_MAX` / `LARGE_THRESHOLD`) switch from small/medium bins to per-allocation VM regions
/// (`Malloc Large`). Buffers below this threshold keep tight `1.125×` quantized headroom; buffers
/// at or above it snap to 3-bit mantissa quarter-octave (`1.25×`) 4 KiB-page-aligned buckets so
/// multi-megabyte twin buffers avoid both 2× power-of-two overshoot and VM-region churn.
#[doc(hidden)] pub const LARGE_ALLOC_BYTES: usize = 128 * 1024;

/// Quantizes `len` to `1.125×` headroom (`len + max(len >> 3, min(floor / 4, 16))`), rounded up
/// to a 64-element multiple while preserving small `floor` values when `raw <= floor`.
#[inline]
#[doc(hidden)] pub fn headroom_1_125(len: usize, floor: usize) -> usize {
    if len == 0 {
        return floor;
    }
    let margin = (len >> 3).max((floor >> 2).min(16));
    let raw = len.saturating_add(margin);
    if raw <= floor {
        floor
    } else {
        (raw.saturating_add(63) & !63).max(floor)
    }
}

/// Active headroom capacity target for a `Vec<T>` of live length `len` and minimum `floor`:
/// - Below [`LARGE_ALLOC_BYTES`] (`128 KiB`), uses tight `1.125×` quantized [`headroom_1_125`]
///   so typical UI views avoid `RawVec` 2× doubling.
/// - At or above [`LARGE_ALLOC_BYTES`], rounds `len + (len >> 4)` up to a 3-bit binary-mantissa
///   quarter-octave bucket (`step = 1 << (msb - 2)`, e.g. `131,072 -> 163,840 -> 196,608 ->
///   229,376 -> 262,144`) and 4096-byte page multiple so large twin buffers save up to 37.5%
///   over power-of-two doubling while preserving hysteresis against VM-region churn.
///
/// Shared by `reserve_twin_headroom`, `shrink_live_vec`, `shrink_tight_vec`, and
/// `PaintKeep::rest_with_side_tables` so active trimming never fights the next swap.
#[inline]
#[doc(hidden)] pub fn headroom_for<T>(len: usize, floor: usize) -> usize {
    let tight = headroom_1_125(len, floor);
    let elem_bytes = std::mem::size_of::<T>();
    if elem_bytes == 0 {
        return tight;
    }
    let max_cap = (isize::MAX as usize) / elem_bytes;
    let tight = tight.min(max_cap);
    if len > 0 && tight.saturating_mul(elem_bytes) >= LARGE_ALLOC_BYTES {
        let min_large = LARGE_ALLOC_BYTES.div_ceil(elem_bytes);
        let margin = (len >> 4).max((floor >> 2).min(16));
        let raw = len.saturating_add(margin).max(min_large).min(max_cap);
        let msb = (usize::BITS - 1 - raw.leading_zeros()) as usize;
        let step = 1usize << msb.saturating_sub(2);
        let page_elems = 1usize << 12usize.saturating_sub(elem_bytes.trailing_zeros() as usize);
        let align = step.max(page_elems);
        let bucket = raw
            .checked_add(align - 1)
            .map(|v| v & !(align - 1))
            .filter(|&b| b <= max_cap)
            .unwrap_or(max_cap);
        bucket.max(floor.min(max_cap))
    } else {
        tight
    }
}

/// Shrinks `v` to `headroom_for::<T>(v.len(), floor)` when oversized, eliminating 2×/4×
/// double-hysteresis on small/medium buffers while preserving coarse power-of-two buckets at
/// `>= 128 KiB`.
#[inline]
#[doc(hidden)] pub fn shrink_tight_vec<T>(v: &mut Vec<T>, floor: usize) {
    let target = headroom_for::<T>(v.len(), floor);
    if v.capacity() > target {
        v.shrink_to(target);
    }
}

#[doc(hidden)] pub use crate::runtime::paint::state::{shrink_live_vec, shrink_tight_clear};

/// Clears `v` and shrinks its capacity to `headroom_for::<T>(live_len, floor)` on active trim
/// (matching `reserve_twin_headroom`) or `floor` on idle rest.
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline]
fn shrink_twin_clear<T>(v: &mut Vec<T>, live_len: usize, floor: usize, idle_rest: bool) {
    let target = if idle_rest { floor } else { headroom_for::<T>(live_len, floor) };
    shrink_tight_clear(v, target);
}

/// Shrinks `m` to `headroom_1_125(m.len(), floor)` when oversized.
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline]
fn shrink_tight_map<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher>(
    m: &mut std::collections::HashMap<K, V, S>,
    floor: usize,
) {
    let target = headroom_1_125(m.len(), floor);
    if m.capacity() > crate::runtime::hash_usable_cap(target) {
        m.shrink_to(target);
    }
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
impl PaintKeep {
    /// Releases excess capacity in `PaintKeep`'s live record arrays and trims cleared
    /// previous-frame twins symmetrically: on periodic active `trim_unused` (`idle_rest = false`),
    /// live buffers and cleared twins shrink to `headroom_for` (`1.125×` quantized below `128 KiB`,
    /// coarse power-of-two buckets at or above `128 KiB`) so steady/streaming scenes avoid `RawVec`
    /// 2× doubling and 30 s sawtooth reallocations, large scenes avoid `Malloc Large` VM-region
    /// churn, and post-spike scenes reclaim cleanly; on idle `rest` (`idle_rest = true`), live
    /// buffers shrink to exact `1.0×` / floor and cleared twins drop to tight `64` / `32` / `0`
    /// floors.
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn rest(
        &mut self,
        live_nodes: usize,
        live_inst: usize,
        live_hits: (usize, usize),
        live_marks: usize,
        idle_rest: bool,
    ) {
        let side = (self.inh_clips.len(), self.inh_cold.len(), self.sticky_frame.frames_len(), self.inh_mods.len());
        let hits = [live_hits.0, live_hits.1, 0, 0, 0];
        self.rest_with_side_tables(live_nodes, live_inst, hits, live_marks, side, idle_rest);
    }

    #[doc(hidden)] pub fn rest_with_side_tables(
        &mut self,
        live_nodes: usize,
        live_inst: usize,
        live_hits: [usize; 5],
        live_marks: usize,
        live_side: (usize, usize, usize, usize),
        idle_rest: bool,
    ) {
        // When `PaintKeep::invalidate()` ran (e.g. after slot compaction at rest), the recorded
        // current-frame tables are stale and cannot be reused; clear them so `shrink_live_vec`
        // does not keep the pre-compaction `slot_cap` alive.
        if self.off_once && self.key.is_none() {
            self.recs.clear();
            self.rec_extras.clear();
            self.shift.clear();
            self.shift_origins.clear();
            self.pages.clear();
            self.images.clear();
            self.dot_cycles.clear();
            self.cur_topo.clear();
            self.cur_topo_gen = None;
            self.cur_root_slot = None;
            self.cur_dense_sub.shrink_tight_clear(0);
            self.cur_dense_preorder = false;
            self.cur_bank_stamps.clear();
        }
        let recs_live = self.recs.len().max(live_nodes);
        let extras_live = self.rec_extras.len();
        let shift_live = self.shift.len().max(live_nodes);
        let origins_live = self.shift_origins.len();
        let pages_live = self.pages.len();
        let images_live = self.images.len();
        let dot_live = self.dot_cycles.len();
        shrink_live_vec(&mut self.recs, 64, idle_rest);
        shrink_live_vec(&mut self.rec_extras, 64, idle_rest);
        shrink_live_vec(&mut self.shift, 64, idle_rest);
        shrink_live_vec(&mut self.shift_origins, 32, idle_rest);
        shrink_live_vec(&mut self.pages, 64, idle_rest);
        shrink_live_vec(&mut self.images, 64, idle_rest);
        shrink_live_vec(&mut self.dot_cycles, 16, idle_rest);
        shrink_live_vec(&mut self.moved, 64, idle_rest);
        shrink_twin_clear(&mut self.prev, recs_live, 64, idle_rest);
        shrink_twin_clear(&mut self.prev_rec_extras, extras_live, 64, idle_rest);
        shrink_twin_clear(&mut self.prev_shift, shift_live, 64, idle_rest);
        shrink_twin_clear(&mut self.prev_shift_origins, origins_live, 32, idle_rest);
        shrink_twin_clear(&mut self.origin_remap, origins_live, 32, idle_rest);
        shrink_twin_clear(&mut self.prev_pages, pages_live, 64, idle_rest);
        shrink_twin_clear(&mut self.prev_images, images_live, 64, idle_rest);
        shrink_twin_clear(&mut self.prev_dot_cycles, dot_live, 16, idle_rest);
        shrink_twin_clear(&mut self.instances, live_inst, 64, idle_rest);
        if live_marks > 0 {
            shrink_twin_clear(&mut self.marks, live_marks, 64, idle_rest);
        } else {
            self.marks = Vec::new();
        }
        shrink_twin_clear(&mut self.hits, live_hits[0], 64, idle_rest);
        shrink_twin_clear(&mut self.wheel, live_hits[1], 32, idle_rest);
        shrink_twin_clear(&mut self.overlay, live_hits[2], 32, idle_rest);
        shrink_twin_clear(&mut self.help, live_hits[3], 32, idle_rest);
        shrink_twin_clear(&mut self.drop, live_hits[4], 32, idle_rest);
        shrink_twin_clear(&mut self.drawn, live_nodes, 64, idle_rest);
        shrink_twin_clear(&mut self.drawn_scale, live_nodes, 64, idle_rest);
        shrink_twin_clear(&mut self.inh, live_nodes, 64, idle_rest);
        shrink_twin_clear(&mut self.inh_clips, live_side.0, 32, idle_rest);
        shrink_twin_clear(&mut self.inh_cold, live_side.1, 32, idle_rest);
        shrink_twin_clear(&mut self.inh_mods, live_side.3, 32, idle_rest);
        let sticky_node_floor = if idle_rest { 32 } else { headroom_for::<u16>(live_nodes, 64) };
        let sticky_frames_floor = if idle_rest { 16 } else { headroom_for::<[f32; 8]>(live_side.2, 16) };
        self.sticky_frame.shrink_clear(sticky_node_floor, sticky_frames_floor);
        self.seen.shrink_tight_clear(if idle_rest { 64 } else { headroom_1_125(live_nodes, 64) });
        self.subtree_unfit.shrink_tight_clear(if idle_rest { 64 } else { headroom_1_125(live_nodes, 64) });
        self.dirty_slots.shrink_tight_clear(0);
        self.dirty_slots_valid = false;
        shrink_live_vec(&mut self.cur_topo, 64, idle_rest);
        shrink_twin_clear(&mut self.prev_topo, recs_live, 0, idle_rest);
        self.prev_topo_gen = None;
        self.prev_dense_preorder = false;
        self.prev_dense_sub.shrink_tight_clear(0);
        if self.cur_dense_preorder { self.cur_dense_sub.shrink_tight_clear(0); }
        self.prev_root_slot = None;
        shrink_twin_clear(&mut self.scan_flags, live_nodes, 64, idle_rest);
        for v in [&mut self.old, &mut self.subtree_len] {
            shrink_twin_clear(v, live_nodes, 64, idle_rest);
        }
        shrink_twin_clear(&mut self.own_at, live_nodes, 64, idle_rest);
        shrink_tight_clear(&mut self.open, 64);
        shrink_tight_clear(&mut self.open_starts, 64);
        shrink_twin_clear(&mut self.clip_remap, live_side.0, 32, idle_rest);
        shrink_twin_clear(&mut self.cold_remap, live_side.1, 32, idle_rest);
        shrink_twin_clear(&mut self.shifted_cold_remap, live_side.1, 32, idle_rest);
        shrink_twin_clear(&mut self.mod_remap, live_side.3, 32, idle_rest);
        shrink_twin_clear(&mut self.sticky_remap, live_side.2, 16, idle_rest);
        shrink_tight_clear(&mut self.cur_virtual_origins, 8);
        shrink_tight_clear(&mut self.prev_virtual_origins, 8);
        shrink_tight_clear(&mut self.stepped_virtual_origins, 8);
        shrink_tight_clear(&mut self.prev_cache_spans, 8);
        shrink_tight_clear(&mut self.cur_cache_spans, 8);
        shrink_tight_clear(&mut self.prev_growth_dirty, if idle_rest { 0 } else { 8 });
        shrink_tight_clear(&mut self.clean_inst_spans, if idle_rest { 0 } else { 8 });
        self.prev_instances_stamp = (0, 0, 0, 0);
        self.prev_cache_overflow = true;
        self.prev_growth_dirty_overflow = true;
        self.prev_exiting_start = 0;
        let cur_stamps_live = if self.cur_scene_stamps.is_empty() { 0 } else { live_nodes };
        let prev_stamps_live = if self.prev_scene_stamps.is_empty() { 0 } else { live_nodes };
        shrink_twin_clear(&mut self.cur_scene_stamps, cur_stamps_live, 64, idle_rest);
        shrink_twin_clear(&mut self.prev_scene_stamps, prev_stamps_live, 64, idle_rest);
        self.fits_stamp = None;
        self.lifted_stamp = None;
        self.clear_deferred_recs();
        self.base_cache = None;
        self.cur_nodes_gen = None;
        self.prev_nodes_gen = None;
        self.old_identity_len = None;
        self.end_nodes_gen = None;
        self.end_present_count = 0;
        self.pending_direct_fill = None;
        self.direct_fill_scratch.clear();
        shrink_live_vec(&mut self.direct_fill_scratch, 8, idle_rest);
        if idle_rest {
            self.direct_fill_slots.clear();
            shrink_tight_map(&mut self.direct_fill_slots, 0);
        }
        self.by_id.clear();
        shrink_tight_map(&mut self.by_id, if idle_rest { 0 } else { 64 });
        #[cfg(debug_assertions)]
        {
            shrink_twin_clear(&mut self.verify, live_nodes, 64, idle_rest);
            shrink_twin_clear(&mut self.verify_shift, live_nodes, 64, idle_rest);
        }
        if idle_rest {
            self.bank.clear();
        }
        self.bank.shrink_scratch(idle_rest);
        shrink_live_vec(&mut self.cur_bank_stamps, 64, idle_rest);
        shrink_twin_clear(&mut self.prev_bank_stamps, recs_live, 64, idle_rest);
        crate::runtime::paint::keep::layout_shift::offscreen::trim_rect_scratch(idle_rest);
        self.cycles.rest();
    }

    /// O(1) retained heap bytes of `PaintKeep`'s swap arenas, hit/geometry buffers, and scan tables.
    #[inline]
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        #[inline(always)]
        fn vb<T>(v: &Vec<T>) -> usize {
            v.capacity().saturating_mul(std::mem::size_of::<T>())
        }
        #[cfg(debug_assertions)]
        let dbg = vb(&self.verify) + vb(&self.verify_shift);
        #[cfg(not(debug_assertions))]
        let dbg = 0;
        vb(&self.instances) + vb(&self.marks)
            + vb(&self.recs) + vb(&self.prev) + vb(&self.rec_extras) + vb(&self.prev_rec_extras)
            + vb(&self.shift) + vb(&self.prev_shift)
            + vb(&self.shift_origins) + vb(&self.prev_shift_origins) + vb(&self.origin_remap)
            + vb(&self.hits) + vb(&self.wheel) + vb(&self.overlay) + vb(&self.help) + vb(&self.drop)
            + vb(&self.drawn) + vb(&self.drawn_scale) + self.seen.heap_bytes() + self.subtree_unfit.heap_bytes() + self.dirty_slots.heap_bytes() + self.cur_dense_sub.heap_bytes() + self.prev_dense_sub.heap_bytes()
            + vb(&self.inh) + vb(&self.inh_clips) + vb(&self.inh_cold) + vb(&self.inh_mods) + self.sticky_frame.retained_bytes()
            + vb(&self.clip_remap) + vb(&self.cold_remap) + vb(&self.shifted_cold_remap) + vb(&self.mod_remap) + vb(&self.sticky_remap)
            + vb(&self.cur_virtual_origins) + vb(&self.prev_virtual_origins) + vb(&self.stepped_virtual_origins)
            + vb(&self.prev_cache_spans) + vb(&self.cur_cache_spans) + vb(&self.prev_growth_dirty) + vb(&self.clean_inst_spans)
            + vb(&self.cur_scene_stamps) + vb(&self.prev_scene_stamps)
            + vb(&self.pages) + vb(&self.prev_pages) + vb(&self.images) + vb(&self.prev_images)
            + vb(&self.dot_cycles) + vb(&self.prev_dot_cycles)
            + vb(&self.moved) + self.prev_focus.as_ref().map_or(0, String::capacity)
            + vb(&self.old) + vb(&self.subtree_len) + vb(&self.cur_topo) + vb(&self.prev_topo) + vb(&self.scan_flags) + vb(&self.own_at)
            + vb(&self.open) + vb(&self.open_starts)
            + self.direct_fill_slots.capacity().saturating_mul(
                std::mem::size_of::<(
                    rune_motion::NodeId,
                    crate::runtime::paint::content::live_fill::DirectFillSlot,
                )>() + 1,
            )
            + vb(&self.direct_fill_scratch)
            + self.by_id.capacity().saturating_mul(std::mem::size_of::<(rune_motion::NodeId, u32)>() + 1)
            + self.cycles.retained_bytes()
            + self.bank.retained_bytes()
            + vb(&self.cur_bank_stamps) + vb(&self.prev_bank_stamps)
            + dbg
    }

    /// Drops all retained paint-keep swap arenas, records, and scratch buffers when the window
    /// releases its GPU while hidden (`RuntimeCore::release_hidden`), preserving frame/cycle
    /// counters and debug/test verification flags.
    #[doc(hidden)] pub fn release_hidden(&mut self) {
        let frame = self.frame;
        let mut cycles = std::mem::take(&mut self.cycles);
        cycles.rest();
        crate::runtime::paint::keep::layout_shift::offscreen::trim_rect_scratch(true);
        #[cfg(debug_assertions)]
        let (check_mismatches, verify_mismatches, strict_check) =
            (self.check_mismatches, self.verify_mismatches, self.strict_check);
        #[cfg(any(any(test, feature = "test-helpers"), debug_assertions))]
        let force_copy = self.force_copy;
        #[cfg(any(test, feature = "test-helpers"))]
        let allow_check_mismatch = self.allow_check_mismatch;
        *self = Self::default();
        self.frame = frame;
        self.cycles = cycles;
        #[cfg(debug_assertions)]
        {
            self.check_mismatches = check_mismatches;
            self.verify_mismatches = verify_mismatches;
            self.strict_check = strict_check;
        }
        #[cfg(any(any(test, feature = "test-helpers"), debug_assertions))]
        {
            self.force_copy = force_copy;
        }
        #[cfg(any(test, feature = "test-helpers"))]
        {
            self.allow_check_mismatch = allow_check_mismatch;
        }
    }
}

impl PaintStateReclipRestExt for PaintState {
    /// Retained heap bytes of `PaintState`'s scratch vectors and auxiliary maps/sets (excluding
    /// `keep`, `text_quads`, and `present`, which report separately).
    fn scratch_retained_bytes(&self) -> usize {
        #[inline(always)]
        fn vb<T>(v: &Vec<T>) -> usize {
            v.capacity().saturating_mul(std::mem::size_of::<T>())
        }
        #[inline(always)]
        fn mb<K, V, S>(m: &std::collections::HashMap<K, V, S>) -> usize {
            m.capacity().saturating_mul(std::mem::size_of::<(K, V)>() + 1)
        }
        #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
        let win_mat = vb(&self.windows_material_draws);
        #[cfg(not(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material"))))]
        let win_mat = 0;
        let unresolved_str: usize =
            self.unresolved_anchor_warnings.iter().map(|(a, b)| a.capacity() + b.capacity()).sum();
        let unresolved_tbl = self
            .unresolved_anchor_warnings
            .capacity()
            .saturating_mul(std::mem::size_of::<(String, String)>() + 1);
        vb(&self.inh_scratch) + vb(&self.inh_clips) + vb(&self.inh_cold) + vb(&self.inh_mods) + vb(&self.drawn)
            + vb(&self.drawn_scale) + self.seen.heap_bytes()
            + vb(&self.row_dy) + vb(&self.row_h) + vb(&self.row_mask)
            + vb(&self.row_phase_pt) + vb(&self.row_after_phase_pt) + vb(&self.row_dy_exact) + vb(&self.growth_dirty_nodes)
            + vb(&self.element_shaders) + vb(&self.layer_masks) + vb(&self.layer_motion_blurs)
            + vb(&self.layer_scroll_fade_blurs) + vb(&self.layer_drop_shadows) + vb(&self.layer_render_effects) + vb(&self.backdrop_filters) + vb(&self.effect_backdrops) + vb(&self.presence_blur_cohort) + vb(&self.open_sfb_exempt)
            + vb(&self.turn_scratch) + vb(&self.unturned_drawn) + vb(&self.self_origin_delta)
            + vb(&self.offset_snap_now) + vb(&self.row_lifts)
            + vb(&self.layer_paint_order) + vb(&self.lifted_anchors)
            + vb(&self.order_first) + vb(&self.order_next) + vb(&self.order_ranks)
            + vb(&self.order_lifted) + vb(&self.order_lifted_pos) + vb(&self.order_base_rank) + vb(&self.order_above)
            + vb(&self.dissolve_scratch) + vb(&self.glyph_scratch) + vb(&self.deco_scratch)
            + vb(&self.piece_spans_scratch) + vb(&self.piece_pills_scratch) + vb(&self.piece_span_boxes_scratch)
            + vb(&self.pill_icons_scratch) + vb(&self.pill_images_scratch)
            + vb(&self.bare_scratch) + vb(&self.bare_all_scratch) + vb(&self.pages_scratch)
            + vb(&self.quad_inst_scratch) + vb(&self.extra_carets_scratch) + vb(&self.selection_rect_indices) + vb(&self.layer_scratch)
            + vb(&self.isolated_node_scratch) + vb(&self.isolated_inh_scratch) + vb(&self.isolated_layers_scratch)
            + self.cache_live_scratch.heap_bytes() + self.cache_check_scratch.heap_bytes()
            + vb(&self.cache_paint_scratch) + self.cache_inside_scratch.heap_bytes() + vb(&self.cache_pixels.pixels) + mb(&self.cache_pixels.index)
            + vb(&self.materials) + vb(&self.web_images) + vb(&self.native_views)
            + vb(&self.ca_dot_candidates) + vb(&self.host_dot_cycles) + vb(&self.ca_caret_candidates) + vb(&self.host_carets)
            + vb(&self.wayland_material_blurs) + vb(&self.material_fallbacks)
            + vb(&self.icon_aprons) + {
                #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
                {
                    self.pixel_probes()
                        .map_or(0, |probes| std::mem::size_of_val(probes).saturating_add(vb(probes)))
                }
                #[cfg(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))))]
                { 0 }
            }
            + win_mat + self.paint_rank.as_ref().map_or(0, vb)
            + mb(&self.icon_anim_clocks) + mb(&self.edge_top)
            + self.pixel_snap.get().map_or(0, std::mem::size_of_val)
            + self.static_scales.get().map_or(0, |m| {
                std::mem::size_of_val(m).saturating_add(mb(m))
            })
            + mb(&self.last_anchor_targets)
            + self.node_caches.get().map_or(0, |m| {
                std::mem::size_of_val(m).saturating_add(mb(m))
            })
            + mb(&self.text_rows)
            + self.text_quads.get().map_or(0, std::mem::size_of_val)
            + self.isolated_text_quads.get().map_or(0, std::mem::size_of_val)
            + self.fast().map_or(0, |fast| {
                std::mem::size_of_val(fast).saturating_add(fast.retained_bytes())
            })
            + self.gradient_glyphs.get().map_or(0, |g| {
                std::mem::size_of_val(g).saturating_add(g.retained_bytes())
            })
            + unresolved_tbl + unresolved_str
    }

    /// Drops per-frame paint outputs, `PaintKeep` swap arenas, cached text/gradient quads,
    /// GPU node cache entries, and scratch buffers when a closed window releases its GPU
    /// (`RuntimeCore::release_hidden`).
    fn release_hidden(&mut self) {
        use crate::runtime::paint::state::BitVec;
        if let Some(keep) = self.keep.get_mut() {
            keep.release_hidden();
        }
        if let Some(quads) = self.text_quads.get_mut() {
            quads.clear();
        }
        self.clear_isolated_caches();
        if let Some(glyphs) = self.gradient_glyphs.get_mut() {
            glyphs.clear();
        }
        if let Some(fast) = self.fast_mut() {
            fast.release_hidden();
        }
        self.inh_scratch = Vec::new();
        self.inh_clips = Vec::new();
        self.inh_cold = Vec::new();
        self.inh_mods = Vec::new();
        self.inh_mods_anim_base = None;
        self.drawn = Vec::new();
        self.bump_drawn_gen();
        self.element_shaders = Vec::new();
        self.layer_masks = Vec::new();
        self.layer_motion_blurs = Vec::new();
        self.layer_scroll_fade_blurs = Vec::new();
        self.layer_drop_shadows = Vec::new();
        self.layer_render_effects = Vec::new();
        self.backdrop_filters = Vec::new();
        self.effect_backdrops = Vec::new();
        self.presence_blur_cohort = Vec::new();
        self.open_sfb_exempt = Vec::new();
        self.row_dy = Vec::new();
        self.row_h = Vec::new();
        self.row_mask = Vec::new();
        self.row_phase_pt = Vec::new();
        self.row_after_phase_pt = Vec::new();
        self.row_dy_exact = Vec::new();
        self.growth_dirty_nodes = Vec::new();
        self.growth_dirty_overflow = false;
        self.drawn_scale = Vec::new();
        self.seen = BitVec::new();
        self.turn_scratch = Vec::new();
        self.unturned_drawn = Vec::new();
        self.self_origin_delta = Vec::new();
        self.offset_snap_now = Vec::new();
        self.row_lifts = Vec::new();
        self.layer_paint_order = Vec::new();
        self.layer_order_gen = self.layer_order_gen.wrapping_add(1);
        self.lifted_anchors = Vec::new();
        self.order_first = Vec::new();
        self.order_next = Vec::new();
        self.order_ranks = Vec::new();
        self.order_lifted = Vec::new();
        self.order_lifted_pos = Vec::new();
        self.order_base_rank = Vec::new();
        self.order_above = Vec::new();
        self.dissolve_scratch = Vec::new();
        self.glyph_scratch = Vec::new();
        self.deco_scratch = Vec::new();
        self.piece_spans_scratch = Vec::new();
        self.piece_pills_scratch = Vec::new();
        self.piece_span_boxes_scratch = Vec::new();
        self.pill_icons_scratch = Vec::new();
        self.pill_images_scratch = Vec::new();
        self.bare_scratch = Vec::new();
        self.bare_all_scratch = Vec::new();
        self.pages_scratch = Vec::new();
        self.quad_inst_scratch = Vec::new();
        self.extra_carets_scratch = Vec::new();
        self.selection_rect_indices = Vec::new();
        self.layer_scratch = Vec::new();
        self.cache_live_scratch = BitVec::new();
        self.cache_check_scratch = BitVec::new();
        self.cache_paint_scratch = Vec::new();
        self.cache_inside_scratch = BitVec::new();
        self.cache_pixels = Default::default();
        self.icon_anim_clocks = Default::default();
        self.edge_top = Default::default();
        self.static_scales = Default::default();
        self.last_anchor_targets = Default::default();
        self.unresolved_anchor_warnings = Default::default();
        self.node_caches = Default::default();
        self.text_rows = Default::default();
        self.materials = Vec::new();
        self.web_images = Vec::new();
        self.native_views = Vec::new();
        self.ca_dot_candidates = Vec::new();
        self.host_dot_cycles = Vec::new();
        self.ca_caret_candidates = Vec::new();
        self.host_carets = Vec::new();
        self.wayland_material_blurs = Vec::new();
        #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
        {
            self.windows_material_draws = Vec::new();
        }
        self.material_fallbacks = Vec::new();
        self.paint_rank = None;
        self.icon_aprons = Vec::new();
        #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
        { self.pixel_probes = None; }
        self.spatial.release_hidden();
        self.sync_paint_gauge(0, 0);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateReclipRestExt {
    fn scratch_retained_bytes(&self) -> usize;
    fn release_hidden(&mut self);
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn rest_paint_state(
    ps: &mut PaintState,
    live_nodes: usize,
    live_inst: usize,
    live_hits: [usize; 5],
    live_marks: usize,
    live_sticky_frames: usize,
    idle_rest: bool,
    tree: &crate::runtime::types::TreeState,
) {
    use crate::runtime::rest::{shrink_map, shrink_set};
    let slot_cap = tree.slot_cap();
    if ps.inh_scratch.len() > slot_cap { ps.inh_scratch.truncate(slot_cap); }
    if ps.drawn.len() > slot_cap { ps.drawn.truncate(slot_cap); }
    if ps.drawn_scale.len() > slot_cap { ps.drawn_scale.truncate(slot_cap); }
    shrink_live_vec(&mut ps.inh_scratch, 64, idle_rest);
    shrink_live_vec(&mut ps.inh_clips, 32, idle_rest);
    shrink_live_vec(&mut ps.inh_cold, 32, idle_rest);
    shrink_live_vec(&mut ps.inh_mods, 32, idle_rest);
    shrink_live_vec(&mut ps.drawn, 64, idle_rest);
    shrink_live_vec(&mut ps.element_shaders, 16, idle_rest);
    shrink_live_vec(&mut ps.layer_masks, 16, idle_rest);
    shrink_live_vec(&mut ps.layer_motion_blurs, 16, idle_rest);
    shrink_live_vec(&mut ps.layer_scroll_fade_blurs, 16, idle_rest);
    shrink_live_vec(&mut ps.layer_drop_shadows, 16, idle_rest);
    shrink_live_vec(&mut ps.layer_render_effects, 16, idle_rest);
    shrink_live_vec(&mut ps.backdrop_filters, 16, idle_rest);
    shrink_live_vec(&mut ps.effect_backdrops, 16, idle_rest);
    shrink_live_vec(&mut ps.presence_blur_cohort, 16, idle_rest);
    shrink_live_vec(&mut ps.open_sfb_exempt, 8, idle_rest);
    for v in [&mut ps.row_dy, &mut ps.row_h, &mut ps.row_mask, &mut ps.drawn_scale] {
        shrink_live_vec(v, 64, idle_rest);
    }
    for v in [&mut ps.row_phase_pt, &mut ps.row_after_phase_pt, &mut ps.row_dy_exact] {
        shrink_live_vec(v, 64, idle_rest);
    }
    shrink_live_vec(&mut ps.growth_dirty_nodes, 64, idle_rest);
    ps.edge_top.retain(|&id, _| tree.slot_of_id(id).is_some());
    shrink_map(&mut ps.edge_top, 32);
    ps.seen.shrink_tight(64);
    shrink_live_vec(&mut ps.turn_scratch, 16, idle_rest);
    shrink_live_vec(&mut ps.unturned_drawn, 16, idle_rest);
    shrink_live_vec(&mut ps.self_origin_delta, 16, idle_rest);
    shrink_live_vec(&mut ps.offset_snap_now, 16, idle_rest);
    shrink_live_vec(&mut ps.row_lifts, 16, idle_rest);
    shrink_live_vec(&mut ps.layer_paint_order, 32, idle_rest);
    shrink_live_vec(&mut ps.lifted_anchors, 16, idle_rest);
    shrink_live_vec(&mut ps.dissolve_scratch, 32, idle_rest);
    shrink_tight_clear(&mut ps.glyph_scratch, 64);
    shrink_tight_clear(&mut ps.deco_scratch, 32);
    shrink_tight_clear(&mut ps.piece_spans_scratch, 32);
    shrink_tight_clear(&mut ps.piece_pills_scratch, 16);
    shrink_tight_clear(&mut ps.piece_span_boxes_scratch, 16);
    shrink_tight_clear(&mut ps.pill_icons_scratch, 16);
    shrink_tight_clear(&mut ps.pill_images_scratch, 16);
    for v in [&mut ps.bare_scratch, &mut ps.bare_all_scratch] {
        shrink_tight_clear(v, 16);
    }
    shrink_tight_clear(&mut ps.pages_scratch, 16);
    shrink_tight_clear(&mut ps.quad_inst_scratch, 64);
    shrink_tight_clear(&mut ps.extra_carets_scratch, 8);
    shrink_tight_clear(&mut ps.selection_rect_indices, 32);
    for v in [&mut ps.order_first, &mut ps.order_next, &mut ps.order_base_rank] {
        shrink_tight_clear(v, 32);
    }
    for v in [&mut ps.order_lifted, &mut ps.order_above] {
        shrink_tight_clear(v, 16);
    }
    shrink_tight_clear(&mut ps.order_ranks, 32);
    shrink_tight_clear(&mut ps.order_lifted_pos, 32);
    shrink_live_vec(&mut ps.layer_scratch, 32, idle_rest);
    for v in [
        &mut ps.cache_live_scratch,
        &mut ps.cache_check_scratch,
        &mut ps.cache_inside_scratch,
    ] {
        v.shrink_tight(32);
    }
    shrink_live_vec(&mut ps.cache_paint_scratch, 32, idle_rest);
    shrink_live_vec(&mut ps.materials, 16, idle_rest);
    shrink_live_vec(&mut ps.web_images, 16, idle_rest);
    shrink_live_vec(&mut ps.native_views, 16, idle_rest);
    shrink_live_vec(&mut ps.ca_dot_candidates, 16, idle_rest);
    shrink_live_vec(&mut ps.host_dot_cycles, 16, idle_rest);
    shrink_live_vec(&mut ps.ca_caret_candidates, 4, idle_rest);
    shrink_live_vec(&mut ps.host_carets, 4, idle_rest);
    shrink_live_vec(&mut ps.wayland_material_blurs, 16, idle_rest);
    shrink_live_vec(&mut ps.material_fallbacks, 16, idle_rest);
    shrink_live_vec(&mut ps.icon_aprons, 16, idle_rest);
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    if let Some(probes) = ps.pixel_probes_mut() {
        shrink_live_vec(probes, 16, idle_rest);
    }
    #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
    shrink_live_vec(&mut ps.windows_material_draws, 16, idle_rest);
    if let Some(rank) = ps.paint_rank.as_mut() {
        shrink_live_vec(rank, 64, idle_rest);
    }
    if let Some(node_caches) = ps.node_caches.get_mut() {
        shrink_map(node_caches, 16);
    }
    shrink_map(&mut ps.text_rows, 16);
    if let Some(static_scales) = ps.static_scales.get_mut() {
        shrink_map(static_scales, 16);
    }
    shrink_map(&mut ps.icon_anim_clocks, 16);
    shrink_map(&mut ps.last_anchor_targets, 16);
    ps.unresolved_anchor_warnings.retain(|(path, _)| {
        tree.path_ids.get(path.as_str()).is_some_and(|&id| tree.slot_of_id(id).is_some())
    });
    while ps.unresolved_anchor_warnings.len()
        > crate::runtime::paint::state::MAX_UNRESOLVED_ANCHOR_WARNINGS
    {
        let Some(victim) = ps.unresolved_anchor_warnings.iter().next().cloned() else { break };
        ps.unresolved_anchor_warnings.remove(&victim);
    }
    shrink_set(&mut ps.unresolved_anchor_warnings, 16);
    if let Some(pixel_snap) = ps.pixel_snap.get_mut() {
        pixel_snap.rest(tree);
    }
    if let Some(text_quads) = ps.text_quads.get_mut() {
        let seen = &ps.seen;
        if idle_rest {
            text_quads.rest(true, |id| {
                tree.slot_of_id(id).is_some_and(|i| seen.get(i).copied().unwrap_or(false))
            });
        } else {
            text_quads.trim_unused(
                |id| tree.slot_of_id(id).is_some(),
                |id| tree.slot_of_id(id).is_some_and(|i| seen.get(i).copied().unwrap_or(false)),
            );
        }
    }
    if let Some(gradient_glyphs) = ps.gradient_glyphs.get_mut() {
        gradient_glyphs.rest();
    }
    if let Some(fast) = ps.fast_mut() {
        fast.rest(idle_rest, tree);
    }
    ps.spatial.rest(idle_rest);
    if let Some(keep) = ps.keep.get_mut() {
        let live_side = (ps.inh_clips.len(), ps.inh_cold.len(), live_sticky_frames, ps.inh_mods.len());
        keep.rest_with_side_tables(live_nodes, live_inst, live_hits, live_marks, live_side, idle_rest);
    }
}
