//! Rest and trim of `PaintKeep` and paint-state scratch buffers: tight shrink helpers, retained
//! byte accounting, and hidden-window release.

use super::super::PaintKeep;

/// Shrinks `v` to `(v.len() * 3 / 2).max(floor)` when oversized, eliminating 4x double-hysteresis
/// across ping-ponged twin buffers.
#[inline]
pub(in crate::runtime::paint) fn shrink_tight_vec<T>(v: &mut Vec<T>, floor: usize) {
    let target = v.len().saturating_add(v.len() / 2).max(floor);
    if v.capacity() > target {
        v.shrink_to(target);
    }
}

/// Clears `v` and shrinks its capacity to `floor` when oversized.
#[inline]
pub(in crate::runtime::paint) fn shrink_tight_clear<T>(v: &mut Vec<T>, floor: usize) {
    v.clear();
    if v.capacity() > floor {
        v.shrink_to(floor);
    }
}

/// Shrinks `m` to `(m.len() * 3 / 2).max(floor)` when oversized.
#[inline]
fn shrink_tight_map<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher>(
    m: &mut std::collections::HashMap<K, V, S>,
    floor: usize,
) {
    let target = m.len().saturating_add(m.len() / 2).max(floor);
    if m.capacity() > target {
        m.shrink_to(target);
    }
}

impl PaintKeep {
    /// Releases excess capacity in `PaintKeep`'s live record arrays (1.5x target, 64 floor) and
    /// trims cleared previous-frame twins: on periodic active `trim_unused` (`idle_rest = false`),
    /// cleared twins keep 1.5x of the current working set so steady scenes avoid 30s sawtooth
    /// reallocations while post-spike scenes shrink immediately; on idle `rest` (`idle_rest = true`),
    /// cleared twins drop to tight 64/0 floors.
    pub(in crate::runtime) fn rest(
        &mut self,
        live_nodes: usize,
        live_inst: usize,
        live_hits: (usize, usize),
        live_marks: usize,
        idle_rest: bool,
    ) {
        let twin_target = |len: usize, floor: usize| {
            if idle_rest { floor } else { len.saturating_add(len / 2).max(floor) }
        };
        let node_floor = twin_target(live_nodes, 64);
        let recs_floor = twin_target(self.recs.len().max(live_nodes), 64);
        let extras_floor = twin_target(self.rec_extras.len(), 64);
        let shift_floor = twin_target(self.shift.len().max(live_nodes), 64);
        let pages_floor = twin_target(self.pages.len(), 64);
        let images_floor = twin_target(self.images.len(), 64);
        let dot_floor = twin_target(self.dot_cycles.len(), 16);
        let inst_floor = twin_target(live_inst, 64);
        let hits_floor = twin_target(live_hits.0, 64);
        let wheel_floor = twin_target(live_hits.1, 32);
        shrink_tight_vec(&mut self.recs, 64);
        shrink_tight_vec(&mut self.rec_extras, 64);
        shrink_tight_vec(&mut self.shift, 64);
        shrink_tight_vec(&mut self.pages, 64);
        shrink_tight_vec(&mut self.images, 64);
        shrink_tight_vec(&mut self.dot_cycles, 16);
        shrink_tight_vec(&mut self.moved, 64);
        shrink_tight_clear(&mut self.prev, recs_floor);
        shrink_tight_clear(&mut self.prev_rec_extras, extras_floor);
        shrink_tight_clear(&mut self.prev_shift, shift_floor);
        shrink_tight_clear(&mut self.prev_pages, pages_floor);
        shrink_tight_clear(&mut self.prev_images, images_floor);
        shrink_tight_clear(&mut self.prev_dot_cycles, dot_floor);
        shrink_tight_clear(&mut self.instances, inst_floor);
        if live_marks > 0 {
            shrink_tight_clear(&mut self.marks, twin_target(live_marks, 64));
        } else {
            self.marks = Vec::new();
        }
        shrink_tight_clear(&mut self.hits, hits_floor);
        shrink_tight_clear(&mut self.wheel, wheel_floor);
        shrink_tight_clear(&mut self.overlay, 32);
        shrink_tight_clear(&mut self.help, 32);
        shrink_tight_clear(&mut self.drop, 32);
        shrink_tight_clear(&mut self.drawn, node_floor);
        shrink_tight_clear(&mut self.drawn_scale, node_floor);
        shrink_tight_clear(&mut self.inh, node_floor);
        shrink_tight_clear(&mut self.inh_cold, 32);
        shrink_tight_clear(&mut self.sticky_frame, 32);
        self.seen.shrink_tight_clear(node_floor);
        for v in [
            &mut self.moved_at,
            &mut self.clean,
            &mut self.fits,
            &mut self.ranged,
            &mut self.keep_at,
            &mut self.lifted_excl,
        ] {
            shrink_tight_clear(v, node_floor);
        }
        for v in [&mut self.old, &mut self.end] { shrink_tight_clear(v, node_floor); }
        shrink_tight_clear(&mut self.own_at, node_floor);
        shrink_tight_clear(&mut self.open, 64);
        shrink_tight_clear(&mut self.open_starts, 64);
        self.fits_stamp = None;
        self.base_cache = None;
        self.by_id.clear();
        shrink_tight_map(&mut self.by_id, if idle_rest { 0 } else { 64 });
        self.retained.rest(idle_rest);
        #[cfg(debug_assertions)]
        {
            shrink_tight_clear(&mut self.verify, node_floor);
            shrink_tight_clear(&mut self.verify_shift, node_floor);
        }
        self.cycles.rest();
    }

    /// O(1) retained heap bytes of `PaintKeep`'s swap arenas, hit/geometry buffers, and scan tables.
    #[inline]
    pub(in crate::runtime) fn retained_bytes(&self) -> usize {
        #[inline(always)] fn vb<T>(v: &Vec<T>) -> usize { v.capacity().saturating_mul(std::mem::size_of::<T>()) }
        #[cfg(debug_assertions)] let dbg = vb(&self.verify) + vb(&self.verify_shift);
        #[cfg(not(debug_assertions))] let dbg = 0;
        vb(&self.instances) + vb(&self.marks)
            + vb(&self.recs) + vb(&self.prev) + vb(&self.rec_extras) + vb(&self.prev_rec_extras)
            + vb(&self.shift) + vb(&self.prev_shift)
            + vb(&self.hits) + vb(&self.wheel) + vb(&self.overlay) + vb(&self.help) + vb(&self.drop)
            + vb(&self.drawn) + vb(&self.drawn_scale) + self.seen.heap_bytes() + vb(&self.inh) + vb(&self.inh_cold) + vb(&self.sticky_frame)
            + vb(&self.pages) + vb(&self.prev_pages) + vb(&self.images) + vb(&self.prev_images) + vb(&self.dot_cycles) + vb(&self.prev_dot_cycles)
            + vb(&self.moved) + vb(&self.moved_at) + self.prev_focus.as_ref().map_or(0, String::capacity)
            + vb(&self.old) + vb(&self.end) + vb(&self.clean) + vb(&self.fits) + vb(&self.ranged) + vb(&self.own_at) + vb(&self.keep_at) + vb(&self.lifted_excl) + vb(&self.open) + vb(&self.open_starts)
            + self.by_id.capacity().saturating_mul(std::mem::size_of::<(rune_motion::NodeId, u32)>() + 1)
            + self.retained.retained_bytes()
            + dbg
    }

    /// Drops all retained paint-keep swap arenas, records, and scratch buffers when the window
    /// releases its GPU while hidden (`RuntimeCore::release_hidden`), preserving frame/cycle
    /// counters and debug/test verification flags.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(in crate::runtime) fn release_hidden(&mut self) {
        let frame = self.frame;
        let mut cycles = std::mem::take(&mut self.cycles);
        cycles.rest();
        #[cfg(debug_assertions)]
        let (check_mismatches, verify_mismatches, strict_check) =
            (self.check_mismatches, self.verify_mismatches, self.strict_check);
        #[cfg(any(test, debug_assertions))]
        let force_copy = self.force_copy;
        #[cfg(test)]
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
        #[cfg(any(test, debug_assertions))]
        {
            self.force_copy = force_copy;
        }
        #[cfg(test)]
        {
            self.allow_check_mismatch = allow_check_mismatch;
        }
    }
}

pub(in crate::runtime::paint) fn rest_paint_state(
    ps: &mut crate::runtime::paint::state::PaintState,
    live_nodes: usize,
    live_inst: usize,
    live_hits: (usize, usize),
    live_marks: usize,
    idle_rest: bool,
    tree: &crate::runtime::types::TreeState,
) {
    use crate::runtime::rest::{shrink_map, shrink_set};
    shrink_tight_vec(&mut ps.inh_scratch, 64);
    shrink_tight_vec(&mut ps.inh_cold, 32);
    shrink_tight_vec(&mut ps.drawn, 64);
    shrink_tight_vec(&mut ps.element_shaders, 16);
    shrink_tight_vec(&mut ps.layer_masks, 16);
    shrink_tight_vec(&mut ps.layer_motion_blurs, 16);
    shrink_tight_vec(&mut ps.layer_scroll_fade_blurs, 16);
    shrink_tight_vec(&mut ps.backdrop_filters, 16);
    shrink_tight_vec(&mut ps.open_sfb_exempt, 8);
    for v in [&mut ps.row_dy, &mut ps.row_h, &mut ps.row_mask, &mut ps.drawn_scale] { shrink_tight_vec(v, 64); }
    ps.edge_top.retain(|id, _| tree.node_index.contains_key(id));
    shrink_map(&mut ps.edge_top, 32);
    ps.seen.shrink_tight(64);
    shrink_tight_vec(&mut ps.turn_scratch, 16);
    shrink_tight_vec(&mut ps.unturned_drawn, 16);
    shrink_tight_vec(&mut ps.self_origin_delta, 16);
    shrink_tight_vec(&mut ps.offset_snap_now, 16);
    shrink_tight_vec(&mut ps.row_lifts, 16);
    shrink_tight_vec(&mut ps.layer_paint_order, 32);
    shrink_tight_vec(&mut ps.lifted_anchors, 16);
    shrink_tight_vec(&mut ps.dissolve_scratch, 32);
    shrink_tight_clear(&mut ps.glyph_scratch, 64);
    shrink_tight_clear(&mut ps.deco_scratch, 32);
    shrink_tight_clear(&mut ps.piece_spans_scratch, 32);
    shrink_tight_clear(&mut ps.pill_icons_scratch, 16);
    shrink_tight_clear(&mut ps.pill_images_scratch, 16);
    for v in [&mut ps.bare_scratch, &mut ps.bare_all_scratch] { shrink_tight_clear(v, 16); }
    shrink_tight_clear(&mut ps.pages_scratch, 16);
    shrink_tight_clear(&mut ps.quad_inst_scratch, 64);
    shrink_tight_clear(&mut ps.extra_carets_scratch, 8);
    for v in [&mut ps.order_first, &mut ps.order_next, &mut ps.order_base_rank] { shrink_tight_clear(v, 32); }
    for v in [&mut ps.order_lifted, &mut ps.order_above] { shrink_tight_clear(v, 16); }
    shrink_tight_clear(&mut ps.order_ranks, 32);
    shrink_tight_clear(&mut ps.order_lifted_pos, 32);
    shrink_tight_vec(&mut ps.layer_scratch, 32);
    for v in [&mut ps.cache_live_scratch, &mut ps.cache_check_scratch, &mut ps.cache_inside_scratch] { v.shrink_tight(32); }
    shrink_tight_vec(&mut ps.cache_paint_scratch, 32);
    shrink_tight_vec(&mut ps.materials, 16);
    shrink_tight_vec(&mut ps.web_images, 16);
    shrink_tight_vec(&mut ps.native_views, 16);
    shrink_tight_vec(&mut ps.ca_dot_candidates, 16);
    shrink_tight_vec(&mut ps.host_dot_cycles, 16);
    shrink_tight_vec(&mut ps.wayland_material_blurs, 16);
    shrink_tight_vec(&mut ps.material_fallbacks, 16);
    shrink_tight_vec(&mut ps.icon_aprons, 16);
    shrink_tight_vec(&mut ps.pixel_probes, 16);
    #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
    shrink_tight_vec(&mut ps.windows_material_draws, 16);
    if let Some(rank) = ps.paint_rank.as_mut() { shrink_tight_vec(rank, 64); }
    shrink_map(&mut ps.node_caches, 16);
    shrink_map(&mut ps.text_rows, 16);
    shrink_map(&mut ps.static_scales, 16);
    shrink_map(&mut ps.icon_anim_clocks, 16);
    shrink_map(&mut ps.last_anchor_targets, 16);
    ps.unresolved_anchor_warnings.retain(|(path, _)| {
        tree.path_ids.get(path.as_str()).is_some_and(|id| tree.node_index.contains_key(id))
    });
    while ps.unresolved_anchor_warnings.len() > crate::runtime::paint::state::MAX_UNRESOLVED_ANCHOR_WARNINGS {
        let Some(victim) = ps.unresolved_anchor_warnings.iter().next().cloned() else { break };
        ps.unresolved_anchor_warnings.remove(&victim);
    }
    shrink_set(&mut ps.unresolved_anchor_warnings, 16);
    ps.pixel_snap.rest(&tree.node_index);
    if idle_rest {
        ps.text_quads.rest(true, |id| {
            tree.node_index.get(&id).is_some_and(|&i| ps.seen.get(i).copied().unwrap_or(false))
        });
    } else {
        ps.text_quads.trim_unused(
            |id| tree.node_index.contains_key(&id),
            |id| tree.node_index.get(&id).is_some_and(|&i| ps.seen.get(i).copied().unwrap_or(false)),
        );
    }
    ps.gradient_glyphs.rest();
    ps.fast.rest(tree);
    ps.keep.rest(live_nodes, live_inst, live_hits, live_marks, idle_rest);
}
