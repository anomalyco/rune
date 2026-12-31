//! What paint keep asks of each node: its own key, what its fields say, and what the runtime
//! holds for it besides them.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

#[path = "keep_scan/invalidation.rs"]
#[doc(hidden)] pub mod invalidation;
#[path = "keep_scan/records.rs"]
#[doc(hidden)] pub mod records;

#[doc(hidden)] pub use invalidation::{PaintStateKeepScanExt, cascade_origin_moved, mark_focus_dirty, mark_links_dirty, prepare_lifted, sync_focus_stamp};
#[doc(hidden)] pub use records::{classify_unfit_node, unmark_after, unmark_after_with_shapes};

#[doc(hidden)] pub use crate::runtime::paint::state::NodeImage;

/// Folds the active scaled snap layer's `LayerSnap` bits into an inherited base key so any
/// change to `to`, `near`, fading rests, layer `rigid`, or `shift_y` invalidates keep reuse.
#[inline]
fn fold_layer_snap(base: u64, pixel_snap: &pixel_snap::Glides, snap_layer: u32) -> u64 {
    if snap_layer == 0 {
        return base;
    }
    let mut h = rune_motion::Fx::default();
    h.write_u64(base);
    pixel_snap.hash_layer_snap_base(snap_layer, &mut h);
    h.finish()
}

const UNBOUNDED_STICKY_BAND: [f32; 4] =
    [f32::NEG_INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::INFINITY];

/// Folds the parent's sticky viewport band into `base` only when bounded, so nodes outside any
/// scroll viewport keep the same `inh` key across `TreeState::has_sticky` transitions.
#[inline]
fn fold_sticky_band(base: u64, parent: Option<usize>, sticky_frame: &inh::StickyFrameTable) -> u64 {
    let Some(pr) = parent else { return base };
    if sticky_frame.raw_idx(pr) == 0 {
        return base;
    }
    let sf = sticky_frame[pr];
    let band = [sf[0], sf[1], sf[4], sf[5]];
    if band == UNBOUNDED_STICKY_BAND {
        return base;
    }
    let mut h = rune_motion::Fx::default();
    h.write_u64(base);
    bits(&mut h, &band);
    h.finish()
}

#[inline(always)]
fn inh_xor_mix(p: &Inh, m: &inh::InhMod, c: &InhCold) -> u64 {
    shift::contain::mix_growth_bottom(c.growth_bottom)
        ^ inh::rigid_glide_mask(c.rigid_gliding, c.rigid_corr)
        ^ inh::mix_eff_opacity(p.opacity, m.hit_opacity)
        ^ inh::mix_round_mask(c.rounded)
        ^ inh::mix_scale_anchors(c)
}

/// Inherited state keys for node `i`, folding the enclosing scaled snap layer's `LayerSnap` and
/// scroll viewport's sticky band so neither a changed layer nor a resized viewport reuses stale paint.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn inh_keys_for_in(tree: &crate::runtime::types::TreeState, has_sticky: bool, sticky_frame: &inh::StickyFrameTable, pixel_snap: &pixel_snap::Glides, i: usize, p: &Inh, m: &inh::InhMod, clips: ([f32; 4], [f32; 4]), c: &InhCold, is_default_cold: bool) -> (u64, u64) {
    inh_keys_for_parent(has_sticky.then(|| tree.node(i).parent()).flatten(), has_sticky, sticky_frame, pixel_snap, p, m, clips, c, is_default_cold)
}
#[allow(clippy::too_many_arguments)]
fn inh_keys_for_parent(parent: Option<usize>, has_sticky: bool, sticky_frame: &inh::StickyFrameTable, pixel_snap: &pixel_snap::Glides, p: &Inh, m: &inh::InhMod, clips: ([f32; 4], [f32; 4]), c: &InhCold, is_default_cold: bool) -> (u64, u64) {
    if !has_sticky && c.snap_layer == 0 { return inh_keys(p, m, c, is_default_cold, clips); }
    let xor_mix = inh_xor_mix(p, m, c);
    let mut base = fold_layer_snap(inh::inh_base_key(p, m, c, is_default_cold) ^ xor_mix, pixel_snap, c.snap_layer);
    if has_sticky { base = fold_sticky_band(base, parent, sticky_frame); }
    base ^= xor_mix ^ pixel_snap.layer_snap_y_mix(c.snap_layer);
    let lx = pixel_snap.layer_snap_x(c.snap_layer);
    (shift::inh_key_from_base(base, [p.dx, p.dy, p.rigid[0], p.rigid[1]], [c.scroll_dy_err, c.scroll_rigid_err], c.snap_shift_int, [c.snap_steady[0], c.snap_contain[0], lx[0], lx[1]], c.group_rect, clips.0, clips.1, c.fade_origin, c.paint_fade_origin), base)
}

/// Single-entry memo key for `inh_keys` across sibling rows sharing `pinh.cold`, sticky band,
/// and non-scroll `Inh` fields.
#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub struct InhBaseKey {
    cold: u32,
    mod_id: u32,
    #[doc(hidden)] pub opacity: u32,
    sticky_id: u16,
    scale_motion: u8,
    #[doc(hidden)] pub flags: u8,
}

impl InhBaseKey {
    #[inline(always)]
    fn of(p: &Inh, cold: u32, sticky_id: u16) -> Self {
        Self {
            cold,
            mod_id: p.mod_id,
            opacity: p.opacity.to_bits(),
            sticky_id,
            scale_motion: p.scale_motion as u8,
            flags: p.flags,
        }
    }
}

#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn cached_inh_keys(
    cache: &mut Option<(InhBaseKey, u64)>,
    inh_mods: &[inh::InhMod],
    inh_cold: &[InhCold],
    pixel_snap: &pixel_snap::Glides, tree: &crate::runtime::types::TreeState, has_sticky: bool,
    sticky_frame: &inh::StickyFrameTable, i: usize, p: &Inh,
    clips: ([f32; 4], [f32; 4]), pcold_buf: Option<&InhCold>,
) -> (u64, u64) {
    let pmod = inh::resolve_inh_mod(p, inh_mods);
    let (pcold, from_table, is_default) = match pcold_buf {
        Some(c) => (c, false, c.is_default_sans_clip_spill()),
        None => match p.cold.checked_sub(1).and_then(|k| inh_cold.get(k as usize)) {
            Some(c) => (c, true, c.clip_spill.is_some() && c.is_default_sans_clip_spill()),
            None => (&InhCold::DEFAULT, true, true),
        },
    };
    let parent = has_sticky.then(|| tree.node(i).parent()).flatten();
    let sticky_id = if has_sticky { parent.map_or(0, |pr| sticky_frame.raw_idx(pr)) } else { 0 };
    let inh_base = if from_table && (!has_sticky || sticky_id != u16::MAX) {
        let key = InhBaseKey::of(p, if is_default { 0 } else { p.cold }, sticky_id);
        match *cache {
            Some((k, base)) if k == key => base,
            _ => {
                let base = inh::inh_base_key(p, pmod, pcold, is_default);
                let xor_mix = if has_sticky || pcold.snap_layer != 0 { inh_xor_mix(p, pmod, pcold) } else { 0 };
                let raw_base = fold_layer_snap(base ^ xor_mix, pixel_snap, pcold.snap_layer);
                let base = (if has_sticky { fold_sticky_band(raw_base, parent, sticky_frame) } else { raw_base }) ^ xor_mix ^ pixel_snap.layer_snap_y_mix(pcold.snap_layer);
                *cache = Some((key, base));
                base
            }
        }
    } else {
        let xor_mix = if has_sticky || pcold.snap_layer != 0 { inh_xor_mix(p, pmod, pcold) } else { 0 };
        let raw_base = fold_layer_snap(inh::inh_base_key(p, pmod, pcold, is_default) ^ xor_mix, pixel_snap, pcold.snap_layer);
        (if has_sticky { fold_sticky_band(raw_base, parent, sticky_frame) } else { raw_base }) ^ xor_mix ^ pixel_snap.layer_snap_y_mix(pcold.snap_layer)
    };
    let lx = pixel_snap.layer_snap_x(pcold.snap_layer);
    let full = shift::inh_key_from_base(inh_base, [p.dx, p.dy, p.rigid[0], p.rigid[1]], [pcold.scroll_dy_err, pcold.scroll_rigid_err], pcold.snap_shift_int, [pcold.snap_steady[0], pcold.snap_contain[0], lx[0], lx[1]], pcold.group_rect, clips.0, clips.1, pcold.fade_origin, pcold.paint_fade_origin);
    #[cfg(any(test, feature = "test-helpers"))]
    debug_assert_eq!((full, inh_base), inh_keys_for_in(tree, has_sticky, sticky_frame, pixel_snap, i, p, pmod, clips, pcold, is_default));
    (full, inh_base)
}

/// Frame-wide flags hoisted once before `keep_begin`'s `0..n` walk so per-node checks avoid
/// touching empty maps, inactive modal scopes or cold `Node` fields.
#[doc(hidden)] pub struct ScanCtx {
    has_dissolve: bool,
    has_cache: bool,
    #[doc(hidden)] pub has_modal: bool,
    has_versioned_shape: bool,
    passive_shape_mode: crate::el::PassiveShapeMode,
    has_row_mask: bool,
    has_reveals: bool,
    has_loops: bool,
    has_active_growth: bool,
    has_active_rigid: bool,
    has_unresolved_hold: bool,
    has_unresolved_fold_header: bool,
    has_exits: bool,
    #[doc(hidden)] pub exiting_start: usize,
    #[doc(hidden)] pub any_per_node_dynamic: bool,
    #[doc(hidden)] pub has_sparse_growth_dirty: bool,
    #[doc(hidden)] pub plain_own: Option<u64>,
}

/// Pre-marks sparse per-node dynamic exclusions (`SCAN_DYNAMIC_EXCL`) once in `O(K)` before
/// `keep_begin`'s `0..n` walk — covering collapsed caret-browse focus, settling static scales,
/// retreating shadows, sparse loops/reveals, held sticky headers, fold headers, active growth or
/// rigid-glide roots, and sparse exiting roots — and builds [`ScanCtx`] for the remaining
/// per-node checks.
#[doc(hidden)] pub fn prepare_scan_ctx(rt: &mut RuntimeCore) -> ScanCtx {
    const SPARSE_DYNAMIC_LIMIT: usize = 64;
    let n = rt.tree.slot_cap();
    invalidation::mark_row_pose_ancestors(rt);
    let collapsed_caret = rt
        .edit
        .selectable
        .phase
        .selection()
        .filter(|sel| sel.far.is_none() && sel.anchor == sel.focus)
        .filter(|_| rt.caret_browsing_focused_host().is_some_and(|h| rt.caret_browse_caret_visible(h)))
        .and_then(|_| rt.caret_browse_focus_in_tree())
        .map(|(fi, _, _)| fi);
    if let Some(fi) = collapsed_caret
        && fi < n
    {
        rt.paint.keep.or_insert().scan_flags[fi] |= SCAN_DYNAMIC_EXCL;
    }
    let tree = &rt.tree;
    let state::PaintState { static_scales, keep, .. } = &mut rt.paint;
    let mark = |flags: &mut [u8], id: NodeId| {
        if let Some(i) = tree.slot_of_id(id) && i < n { flags[i] |= SCAN_DYNAMIC_EXCL; true } else { false }
    };
    if let Some(scales) = static_scales.get() && !scales.is_empty() {
        let flags = &mut keep.or_insert().scan_flags;
        for &id in scales.keys() { mark(flags, id); }
    }
    if !rt.motion.retreating_shadows.is_empty() {
        let flags = &mut keep.or_insert().scan_flags;
        for &id in rt.motion.retreating_shadows.keys() { mark(flags, id); }
    }
    let (mut has_loops, mut has_reveals, mut marked) = (!rt.motion.loops.is_empty(), !rt.motion.reveals.is_empty(), 0usize);
    let mut try_mark = |flags: &mut [u8], id: NodeId| {
        marked += 1;
        marked <= SPARSE_DYNAMIC_LIMIT && mark(flags, id)
    };
    if has_loops && rt.motion.loops.len() <= SPARSE_DYNAMIC_LIMIT {
        let flags = &mut keep.or_insert().scan_flags;
        has_loops = rt.motion.loops.keys().any(|&id| !try_mark(flags, id));
    }
    if !has_loops && has_reveals && rt.motion.reveals.len() <= SPARSE_DYNAMIC_LIMIT {
        let flags = &mut keep.or_insert().scan_flags;
        has_reveals = rt.motion.reveals.iter().any(|(&id, phase)| phase.fading() && !try_mark(flags, id));
    }
    let mut has_unresolved_hold = false;
    if rt.scroll.requests.has_keeps() {
        let tree = &rt.tree;
        let scan_flags = &mut rt.paint.keep.or_insert().scan_flags;
        for keep in rt.scroll.requests.keeps() {
            if let Some(hold) = &keep.hold {
                if let Some(i) = tree.index_of_path(&hold.path)
                    && i < n
                {
                    scan_flags[i] |= SCAN_DYNAMIC_EXCL;
                } else {
                    has_unresolved_hold = true;
                }
            }
        }
    }
    let mut has_unresolved_fold_header = false;
    if !rt.motion.fold_headers.is_empty() {
        let tree = &rt.tree;
        let scan_flags = &mut rt.paint.keep.or_insert().scan_flags;
        for path in rt.motion.fold_headers.values() {
            if let Some(i) = tree.index_of_path(path)
                && i < n
            {
                scan_flags[i] |= SCAN_DYNAMIC_EXCL;
            } else {
                has_unresolved_fold_header = true;
            }
        }
    }

    let has_dissolve = rt.tree.has_dissolve;
    let has_cache = rt.tree.has_cache;
    let has_modal = rt.active_modal().is_some();
    let has_versioned_shape = rt.tree.has_versioned_shapes();
    let mut has_active_growth = rt.motion.has_active_growth;
    if has_active_growth && rt.motion.stacks.len() <= SPARSE_DYNAMIC_LIMIT {
        let tree = &rt.tree;
        let flags = &mut rt.paint.keep.or_insert().scan_flags;
        for (&id, stack) in &rt.motion.stacks {
            if (stack.moving || stack.growing || stack.slides.shifts().next().is_some())
                && let Some(i) = tree.slot_of_id(id)
                && i < n
                && tree.node(i).growth.is_some()
            {
                flags[i] |= SCAN_DYNAMIC_EXCL;
            }
        }
        has_active_growth = false;
    }
    let mut has_active_rigid = false;
    if rt.paint.pixel_snap.get().is_some_and(|snap| snap.has_any_active_rigid()) {
        let tree = &rt.tree;
        let state::PaintState { pixel_snap, keep, .. } = &mut rt.paint;
        if let Some(snap) = pixel_snap.get() {
            let flags = &mut keep.or_insert().scan_flags;
            let mut marked_rigid = 0usize;
            snap.for_each_active_or_snapped_rigid(|id| {
                if has_active_rigid {
                    return;
                }
                if let Some(i) = tree.slot_of_id(id)
                    && i < n
                    && tree.node(i).growth.is_some()
                {
                    if marked_rigid >= SPARSE_DYNAMIC_LIMIT {
                        has_active_rigid = true;
                    } else {
                        flags[i] |= SCAN_DYNAMIC_EXCL;
                        marked_rigid += 1;
                    }
                }
            });
        }
    }
    let mut has_exits = !rt.scene.exiting().is_empty();
    let mut exiting_start = if has_exits { 0 } else { n };
    if has_exits && rt.tree.topo_is_synced() {
        rt.begin_exit_mask();
        let tree = &rt.tree;
        let exiting = rt.scene.exiting();
        let limit = (n / 4).max(SPARSE_DYNAMIC_LIMIT);
        if exiting.len() <= limit {
            let flags = &mut rt.paint.keep.or_insert().scan_flags;
            has_exits = false;
            exiting_start = n;
            let mut marked = 0usize;
            'exits: for &id in exiting {
                let Some(root) = tree.slot_of_id(id).filter(|&i| i < n) else {
                    has_exits = true;
                    exiting_start = 0;
                    break;
                };
                flags[root] |= SCAN_DYNAMIC_EXCL;
                for d in tree.walk_preorder(root) {
                    if d >= n {
                        continue;
                    }
                    marked += 1;
                    if marked > limit {
                        has_exits = true;
                        exiting_start = 0;
                        break 'exits;
                    }
                    exiting_start = exiting_start.min(d);
                }
            }
        }
    }
    let mut has_row_mask = !rt.paint.row_mask.is_empty();
    let mut has_row_pose = !rt.paint.row_dy_exact.is_empty() || !rt.paint.row_phase_pt.is_empty();
    let growth_empty = growth_rows_empty(&rt.paint);
    let mut has_sparse_growth_dirty = false;
    if !growth_empty && growth_rows_tracked_sparse(rt) {
        if has_row_mask {
            let state::PaintState { row_mask, growth_dirty_nodes, keep, .. } = &mut rt.paint;
            let flags = &mut keep.or_insert().scan_flags;
            for &idx_u32 in growth_dirty_nodes.iter() {
                let i = idx_u32 as usize;
                if i < n && row_mask[i] >= 0.0 {
                    flags[i] |= SCAN_DYNAMIC_EXCL;
                }
            }
            has_row_mask = false;
        }
        has_row_pose = false;
        has_sparse_growth_dirty = true;
    }
    let plain_own = (!has_dissolve && (growth_empty || has_sparse_growth_dirty))
        .then(|| default_plain_own_with(false));
    let any_per_node_dynamic = has_row_mask
        || has_row_pose
        || has_reveals
        || has_loops
        || has_active_growth
        || has_active_rigid
        || has_unresolved_hold
        || has_unresolved_fold_header
        || has_exits;
    ScanCtx {
        has_dissolve,
        has_cache,
        has_modal,
        has_versioned_shape,
        passive_shape_mode: rt.paint.passive_shape_mode,
        has_row_mask,
        has_reveals,
        has_loops,
        has_active_growth,
        has_active_rigid,
        has_unresolved_hold,
        has_unresolved_fold_header,
        has_exits,
        exiting_start,
        any_per_node_dynamic,
        has_sparse_growth_dirty,
        plain_own,
    }
}

#[inline]
#[doc(hidden)] pub fn growth_rows_empty(p: &state::PaintState) -> bool {
    p.row_dy.is_empty()
        && p.row_dy_exact.is_empty()
        && p.row_h.is_empty()
        && p.row_phase_pt.is_empty()
        && p.row_mask.is_empty()
}

#[inline]
fn growth_rows_tracked_sparse(rt: &RuntimeCore) -> bool {
    let p = &rt.paint;
    let n = rt.tree.slot_cap();
    !p.growth_dirty_overflow
        && !p.growth_dirty_nodes.is_empty()
        && p.growth_dirty_nodes.len() <= state::SPARSE_GROWTH_DIRTY_LIMIT
        && (p.row_dy.is_empty() || p.row_dy.len() == n)
        && (p.row_h.is_empty() || p.row_h.len() == n)
        && (p.row_mask.is_empty() || p.row_mask.len() == n)
        && (p.row_dy_exact.is_empty() || p.row_dy_exact.len() == n)
        && (p.row_phase_pt.is_empty() || p.row_phase_pt.len() == n)
}

#[inline]
fn default_plain_own_with(exiting: bool) -> u64 {
    let mut h = rune_motion::Fx::default();
    bits(&mut h, &[0.0, -1.0, -1.0]);
    h.write_u64(0);
    h.write_u8((1 << 1) | ((exiting as u8) << 5));
    h.finish()
}

/// Computes `ScanCtx::plain_own` on first-paint frames (`!k.on`) so the next `same_id_topo`
/// commit knows whether Paint N used uniform `default_own`.
#[doc(hidden)] pub fn compute_plain_own(rt: &RuntimeCore) -> Option<u64> {
    let growth_ok = growth_rows_empty(&rt.paint) || growth_rows_tracked_sparse(rt);
    (!rt.tree.has_dissolve && rt.active_modal().is_none() && rt.scene.exiting().is_empty() && growth_ok)
        .then(|| default_plain_own_with(false))
}

/// Same-topology commit metadata proven in `finalize_apply` so `keep_begin` reuses `k.old`,
/// `k.end`, `SCAN_FITS`, and skips `own_and_dynamic` across unchanged-epoch clean spans.
#[derive(Default)]
#[doc(hidden)] pub struct SameTopoState {
    pub(super) base_gen: u64,
    pub(super) to_gen: u64,
    #[doc(hidden)] pub len: usize,
    pub(super) valid: bool,
    clean_from_gen: u64,
    pub(super) epoch_after_apply: u32,
    pub(super) text_fill_gen_after_apply: u64,
    #[doc(hidden)] pub text_fill_gen_at_paint: u64,
    #[doc(hidden)] pub clean_spans: Vec<(u32, u32)>,
}

impl SameTopoState {
    #[inline(always)]
    #[doc(hidden)] pub fn matches(&self, prev_gen: u64, cur_gen: u64, len: usize) -> bool {
        self.valid
            && self.len == len
            && self.to_gen == cur_gen
            && prev_gen >= self.base_gen
            && prev_gen <= self.to_gen
    }

    #[inline(always)]
    #[doc(hidden)] pub fn clean_spans_valid(&self, prev_gen: u64, cur_gen: u64, len: usize, cur_epoch: u32, text_fill_gen: u64) -> bool {
        self.valid && !self.clean_spans.is_empty() && self.clean_from_gen == prev_gen
            && self.to_gen == cur_gen && self.len == len
            && self.epoch_after_apply == cur_epoch && self.text_fill_gen_after_apply == text_fill_gen
    }
}

impl PaintKeep {
    #[inline(always)]
    #[doc(hidden)] pub fn matches_cur_nodes_gen(&self, nodes_gen: u64) -> bool { self.cur_nodes_gen == Some(nodes_gen) }
    #[inline]
    #[doc(hidden)] pub fn subtree_end_for_gen(&self, o: usize, nodes_len: usize, nodes_gen: u64) -> Option<usize> {
        let (len, dense) = if self.cur_nodes_gen == Some(nodes_gen) && self.recs.len() == nodes_len {
            (self.recs.get(o)?.subtree_len, self.cur_dense_preorder)
        } else if self.end_nodes_gen == Some(nodes_gen) && self.subtree_len.len() == nodes_len {
            (*self.subtree_len.get(o)?, self.cur_dense_preorder)
        } else if self.prev_nodes_gen == Some(nodes_gen) && self.prev.len() == nodes_len {
            (self.prev.get(o)?.subtree_len, self.prev_dense_preorder)
        } else {
            return None;
        };
        (len > 0 && (len == 1 || dense)).then(|| o.saturating_add(len as usize))
    }

    /// Returns whether any previously recorded `DotCycle` node index lies in `[lo, hi)`.
    /// `prev_dot_cycles` is kept in paint order (not sorted by `node` under `tree_order`), so
    /// scan linearly after the empty check (typically 0–5 active spinners).
    #[inline]
    #[doc(hidden)] pub fn has_prev_dot_cycle_in(&self, lo: usize, hi: usize) -> bool {
        !self.prev_dot_cycles.is_empty()
            && lo < hi
            && self.prev_dot_cycles.iter().any(|kd| kd.node >= lo && kd.node < hi)
    }

    #[inline]
    #[doc(hidden)] pub fn clear_same_id_topo(&mut self) { self.same_topo.valid = false; self.same_topo.clean_spans.clear(); self.pending_topo.clear(); }

    #[inline]
    #[doc(hidden)] pub fn on_identity_nodes_gen(&mut self, before_gen: u64, after_gen: u64) {
        if before_gen == after_gen { return; }
        if self.cur_nodes_gen == Some(before_gen) { self.cur_nodes_gen = Some(after_gen); }
        if self.end_nodes_gen == Some(before_gen) { self.end_nodes_gen = Some(after_gen); }
        if self.cur_topo_gen == Some(before_gen) { self.cur_topo_gen = Some(after_gen); }
        if self.prev_topo_gen == Some(before_gen) { self.prev_topo_gen = Some(after_gen); }
        self.pending_topo.on_identity_gen(before_gen, after_gen);
        if let Some((g, _, _)) = &mut self.fits_stamp && *g == before_gen { *g = after_gen; }
        if self.same_topo.valid {
            if self.same_topo.base_gen == before_gen { self.same_topo.base_gen = after_gen; }
            if self.same_topo.to_gen == before_gen { self.same_topo.to_gen = after_gen; }
            if self.same_topo.clean_from_gen == before_gen { self.same_topo.clean_from_gen = after_gen; }
        }
    }

    /// Returns `Some(has_unboxed)` when `PaintKeep` has recorded shift flags for `idx` at
    /// `nodes_gen`, or `None` on a cold generation before those flags have been recorded.
    #[inline]
    #[doc(hidden)] pub fn recorded_unboxed_shape(&self, idx: usize, nodes_gen: u64) -> Option<bool> {
        let rec = if self.cur_nodes_gen == Some(nodes_gen) {
            self.shift.get(idx)
        } else if self.prev_nodes_gen == Some(nodes_gen) {
            self.prev_shift.get(idx)
        } else {
            None
        };
        rec.map(|sr| (sr.flags & shift::HAS_UNBOXED_SHAPE) != 0)
    }
}

use super::topo::FIT_MASK;

/// Bulk-fills `own_at` and updates `scan_flags` across a proven unchanged-epoch clean span
/// `[s..e)` without reading `Node` or `PaintRec` memory.
#[doc(hidden)] pub fn finish_clean_span_fast(rt: &mut RuntimeCore, ctx: &ScanCtx, s: usize, e: usize, default_own: u64) {
    #[cfg(debug_assertions)]
    for idx in s..e {
        if !rt.tree.is_alive(idx) { continue; }
        let (dbg_own, dbg_fit) = own_and_dynamic(rt, ctx, idx);
        let k = rt.paint.keep.or_init();
        let flags = k.scan_flags[idx];
        let r = &k.prev[idx];
        let parent_slot = rt.tree.parent_of(idx).map_or(NONE, |p| p as u32);
        debug_assert_eq!(dbg_own, default_own, "clean span own mismatch at node {idx}");
        debug_assert_eq!(r.epoch, rt.tree.node(idx).epoch, "clean span epoch mismatch at node {idx}");
        if (flags & SCAN_LIFTED_EXCL) == 0 {
            debug_assert_eq!(r.own, default_own, "clean span prev.own mismatch at node {idx}");
            debug_assert_eq!(r.parent_slot, parent_slot, "clean span parent_slot mismatch at node {idx}");
        }
        debug_assert_eq!(
            dbg_fit,
            (flags & FIT_MASK) == SCAN_FITS,
            "clean span fit mismatch at node {idx}"
        );
    }
    #[cfg(not(debug_assertions))]
    let _ = ctx;
    let k = rt.paint.keep.or_insert();
    k.own_at[s..e].fill(default_own);
    for f in &mut k.scan_flags[s..e] { super::topo::apply_slot_clean_flags(f); }
}

/// Matches current nodes to previous paint indices via cursor advance, 1-step lookahead, and
/// suffix-only `by_id`, returning `(cur_max_id, same_topo)` where `same_topo` is true iff
/// `prev.len() == nodes.len()` and every node `i` matched `o == i` with identical parent & topology.
#[doc(hidden)] pub fn match_prev_ids(tree: &crate::runtime::types::TreeState, prev: &[PaintRec], prev_topo: &[crate::runtime::types::SlotTopo], prev_max_id: u64, old: &mut Vec<u32>, by_id: &mut HashMap<NodeId, u32>) -> (u64, bool) {
    let n = tree.slot_cap(); old.clear(); reserve_twin_headroom(old, n, 64); old.resize(n, NONE); by_id.clear();
    let check_topo = tree.topo_is_synced() && prev_topo.len() == n;
    let cur_topo = if check_topo { tree.topo() } else { &[] };
    let mut same_topo = prev.len() == n;
    let (mut cursor, mut unvisited_lo, mut built, mut cur_max) = (0usize, 0usize, false, 0u64);
    for (i, node) in tree.walk_nodes() {
        let id = node.id;
        if id.0 != u64::MAX { cur_max = cur_max.max(id.0.saturating_add(1)); }
        let o = if prev.get(i).is_some_and(|r| r.id == id) {
            if unvisited_lo == i { unvisited_lo = i + 1; }
            Some(i)
        } else if prev.get(cursor).is_some_and(|r| r.id == id) {
            if unvisited_lo == cursor { unvisited_lo = cursor + 1; }
            Some(cursor)
        } else if id.0 >= prev_max_id { None }
        else if prev.get(cursor + 1).is_some_and(|r| r.id == id) { Some(cursor + 1) }
        else {
            if !built { by_id.extend(prev[unvisited_lo..].iter().enumerate().map(|(d, r)| (r.id, (unvisited_lo + d) as u32))); built = true; }
            by_id.get(&id).map(|&o| o as usize)
        };
        if let Some(o) = o {
            old[i] = o as u32;
            cursor = o + 1;
            if same_topo && (o != i || prev[i].parent_slot != node.parent().map_or(NONE, |p| p as u32) || (check_topo && prev_topo[i] != cur_topo[i])) { same_topo = false; }
        } else { same_topo = false; }
    }
    (cur_max, same_topo)
}

/// Fills `SCAN_FITS` (`static_ok` per node) in `k.scan_flags`, reusing cached bits across
/// non-committing frames and across proven unchanged-epoch `same_topo.clean_spans`.
#[doc(hidden)] pub fn fill_fits(rt: &mut RuntimeCore, reuse_clean_fits: bool, reuse_dirty_fits: bool) {
    invalidation::mark_row_pose_ancestors(rt);
    let n = rt.tree.slot_cap();
    let stamp = (rt.tree.nodes_gen(), current_epoch(), n);
    let k = rt.paint.keep.or_insert();
    if k.fits_stamp == Some(stamp) && k.scan_flags.len() == n { return; }
    if reuse_dirty_fits && k.dirty_slots.all_zeros() {
        k.fits_stamp = Some(stamp);
        return;
    }
    let tree = &rt.tree;
    let update_node = |k: &mut PaintKeep, i: usize| {
        let o = k.old[i];
        let node = tree.node(i);
        let fits = match k.prev.get(o as usize).filter(|r| o != NONE && r.epoch == node.epoch) {
            Some(r) => r.fits(),
            None => static_ok(node),
        };
        if fits { k.scan_flags[i] |= SCAN_FITS; } else { k.scan_flags[i] &= !SCAN_FITS; }
        if node.vis.screen_box() { k.prev_any_screen_box = true; }
        if node.virtual_list() { k.virtual_list_nodes.push(i as u32); }
    };
    if reuse_dirty_fits {
        let word_count = k.dirty_slots.words().len();
        for wi in 0..word_count {
            let mut word = k.dirty_slots.words()[wi];
            while word != 0 {
                let bit = word.trailing_zeros() as usize;
                word &= word - 1;
                let i = (wi << 6) | bit;
                if i < n && tree.is_alive(i) {
                    let o = k.old[i];
                    let node = tree.node(i);
                    let fits = match k.prev.get(o as usize).filter(|r| o != NONE && r.epoch == node.epoch) {
                        Some(r) => r.fits(),
                        None => static_ok(node),
                    };
                    if fits { k.scan_flags[i] |= SCAN_FITS; } else { k.scan_flags[i] &= !SCAN_FITS; }
                    if node.vis.screen_box() { k.prev_any_screen_box = true; }
                    let slot = i as u32;
                    match (node.virtual_list(), k.virtual_list_nodes.binary_search(&slot)) {
                        (true, Err(pos)) => k.virtual_list_nodes.insert(pos, slot),
                        (false, Ok(pos)) => { k.virtual_list_nodes.remove(pos); }
                        _ => {}
                    }
                }
            }
        }
    } else if reuse_clean_fits {
        k.virtual_list_nodes.clear();
        let (mut cur, mut si) = (0usize, 0usize);
        while si < k.same_topo.clean_spans.len() {
            let (cs, ce) = (k.same_topo.clean_spans[si].0 as usize, k.same_topo.clean_spans[si].1 as usize);
            si += 1;
            for i in cur..cs { update_node(k, i); }
            #[cfg(debug_assertions)]
            for i in cs..ce {
                debug_assert_eq!((k.scan_flags[i] & SCAN_FITS) != 0, static_ok(tree.node(i)), "preserved SCAN_FITS mismatch at node {i}");
                debug_assert!(!tree.node(i).vis.screen_box() || k.prev_any_screen_box, "clean span missed screen_box at node {i}");
                debug_assert!(!tree.node(i).virtual_list(), "clean span contained virtual_list at node {i}");
            }
            cur = ce;
        }
        for i in cur..n { update_node(k, i); }
    } else {
        k.virtual_list_nodes.clear();
        k.prev_any_screen_box = false;
        for i in crate::runtime::paint::helpers::iter_all_slots(tree) { update_node(k, i); }
        // `iter_all_slots` walks preorder when synced; `clamp_clean_chunk_end` requires slot order.
        if k.virtual_list_nodes.len() > 1 { rune_core::sort::sort_u32(&mut k.virtual_list_nodes); }
    }
    k.subtree_unfit.clear();
    let mut rev = crate::runtime::paint::helpers::RevAllSlots::new(tree);
    while let Some(i) = rev.next(tree) {
        if ((k.scan_flags[i] & SCAN_FITS) == 0 || k.subtree_unfit.get(i).copied().unwrap_or(false))
            && let Some(p) = tree.node(i).parent()
        {
            if k.subtree_unfit.len() != n { k.subtree_unfit.clear_and_resize(n); }
            k.subtree_unfit.set(p, true);
        }
    }
    k.fits_stamp = Some(stamp);
}

/// Whether painting node `i` can read `modal_member` or `allowed`: conservative superset of
/// `RuntimeCore::register_node_hits` (omitting the ancestor `is_text_hidden` walk, which reads
/// `last_anchor_targets` mutated during paint), plus `dot_cycle`, `native_view`, and `ime_cursor`.
#[inline]
fn node_may_read_modal(rt: &RuntimeCore, i: usize) -> bool {
    let n = rt.tree.node(i);
    n.vis_flags.hit()
        || n.vis_flags.raise()
        || n.handlers.get().is_some()
        || n.input.is_some()
        || n.ime_cursor()
        || n.is_portal_surface()
        || n.role() == "textbox"
        || n.window_drag() != crate::el::WindowDrag::None
        || n.focus.get().is_some_and(|f| f.enabled)
        || n.vis.cold.get().is_some_and(|c| c.image_menu.is_some() || c.dot_cycle.is_some())
        || n.cold.get().is_some_and(|c| {
            c.scroll.is_some()
                || c.above.is_some()
                || c.sticky.is_some()
                || c.help.is_some()
                || c.native_view.is_some()
        })
        || rt.is_line_widget_child(i)
        || n.text().is_some_and(|t| {
            (t.selectable && !t.redacted)
                || t.cold.get().is_some_and(|c| {
                    !c.links.is_empty() || !c.span_hovers.is_empty()
                        || c.on_hover_offset.is_some()
                        || (rt.tree.has_text_help && !c.helps.is_empty())
                        || (rt.tree.has_icon_help && !c.pills.is_empty())
                })
        })
}

#[inline]
fn own_key_with(
    rt: &RuntimeCore,
    has_dissolve: bool,
    has_modal: bool,
    has_versioned_shape: bool,
    passive_shape_mode: crate::el::PassiveShapeMode,
    rev_override: Option<u64>,
    i: usize,
) -> u64 {
    let mut h = rune_motion::Fx::default();
    bits(&mut h, &[rt.paint.row_dy_at(i), rt.paint.row_h_at(i), rt.paint.row_mask_at(i)]);
    let row_phase_pt = rt.paint.row_phase_pt_at(i);
    h.write_u64(if row_phase_pt == 0.0 { 0 } else { row_phase_pt.to_bits() });
    let row_dy_exact = rt.paint.row_dy_exact_at(i);
    if row_dy_exact != 0.0 {
        h.write_u64(row_dy_exact.to_bits());
    }
    if rt.tree.node(i).virtual_list() {
        h.write_u64(rt.virtual_growth_origin(i).to_bits());
    }
    let dissolve = has_dissolve && rt.paint.dissolve_scratch.get(i).copied().unwrap_or(false);
    let additive_parent = has_dissolve
        && rt.tree.node(i)
            .parent()
            .is_some_and(|p| rt.paint.dissolve_scratch.get(p).copied().unwrap_or(false));
    let modal = !has_modal || !node_may_read_modal(rt, i) || rt.modal_member(i);
    let wheel_through_only = !modal && rt.wheel_modal_member(i);
    let in_cached = rt.tree.has_cache && rt.paint.cache_inside_scratch.get(i).copied().unwrap_or(false);
    let screen_box = rt.tree.node(i).vis.screen_box();
    let exiting_sub = !rt.scene.exiting().is_empty() && rt.subtree_exiting(i);
    h.write_u8((dissolve as u8) | ((modal as u8) << 1) | ((additive_parent as u8) << 2) | ((in_cached as u8) << 3) | ((screen_box as u8) << 4) | ((exiting_sub as u8) << 5) | ((wheel_through_only as u8) << 6));
    if has_versioned_shape
        && let Some(sb) = rt.tree.node(i).vis.cold.get().and_then(|vc| vc.shape_builder.as_ref())
        && sb.is_versioned()
    {
        h.write_u64(rev_override.unwrap_or_else(|| sb.effective_rev(passive_shape_mode)));
    }
    h.finish()
}

#[inline]
#[doc(hidden)] pub fn own_and_dynamic(rt: &RuntimeCore, ctx: &ScanCtx, i: usize) -> (u64, bool) {
    let is_versioned =
        ctx.has_versioned_shape && rt.tree.versioned_shape_nodes.binary_search(&i).is_ok();
    let in_cached =
        ctx.has_cache && rt.paint.cache_inside_scratch.get(i).copied().unwrap_or(false);
    let is_growth_dirty = ctx.has_sparse_growth_dirty
        && u32::try_from(i).is_ok_and(|idx| rt.paint.growth_dirty_nodes.binary_search(&idx).is_ok());
    let in_exiting = i >= ctx.exiting_start && rt.subtree_exiting(i);
    let own = match ctx.plain_own {
        Some(default_own)
            if !is_versioned
                && !in_cached
                && !is_growth_dirty
                && !(ctx.has_modal && node_may_read_modal(rt, i))
                && !rt.tree.node(i).virtual_list()
                && !rt.tree.node(i).vis.screen_box() =>
        {
            if in_exiting { default_plain_own_with(true) } else { default_own }
        }
        _ => own_key_with(rt, ctx.has_dissolve, ctx.has_modal, ctx.has_versioned_shape, ctx.passive_shape_mode, None, i),
    };
    let flags = rt.paint.keep.or_init().scan_flags[i];
    let fit = (flags & FIT_MASK) == SCAN_FITS
        && (!ctx.any_per_node_dynamic || dynamic_ok_with(rt, ctx, i));
    (own, fit)
}

#[inline]
fn dynamic_ok_with(rt: &RuntimeCore, ctx: &ScanCtx, i: usize) -> bool {
    if ctx.has_row_mask && rt.paint.row_mask_at(i) >= 0.0 {
        return false;
    }
    if ctx.has_reveals || ctx.has_loops {
        let id = rt.tree.node(i).id;
        if (ctx.has_reveals && rt.motion.reveal_fading(id))
            || (ctx.has_loops && rt.motion.has_loop(id))
        {
            return false;
        }
    }
    if (ctx.has_active_growth || ctx.has_active_rigid)
        && rt.tree.node(i).growth.is_some()
        && rt.growth_rigid_active(rt.tree.node(i).id)
    {
        return false;
    }
    if (ctx.has_unresolved_hold && rt.scroll.hold_of(&rt.tree.node(i).path).is_some())
        || (ctx.has_unresolved_fold_header
            && rt
                .motion
                .fold_headers
                .values()
                .any(|p| p == &rt.tree.node(i).path))
    {
        return false;
    }
    if ctx.has_exits && rt.is_exiting(rt.tree.node(i).id) {
        return false;
    }
    true
}

/// Node `i`'s own key and whether it may be copied, as `keep_begin` found them while copying is
/// on (nothing between it and the node's open changes what they read), else asked now.
#[doc(hidden)] pub fn own_and_keep(rt: &RuntimeCore, i: usize) -> (u64, bool) {
    let k = rt.paint.keep.or_init();
    let flags = k.scan_flags[i];
    if !k.on {
        let dyn_ok = dynamic_ok(rt, i, flags);
        #[cfg(any(test, feature = "test-helpers"))]
        debug_assert!(
            (!invalidation::has_descendant_row_pose(rt, i) || (flags & SCAN_DYNAMIC_EXCL) != 0)
                && ((flags & SCAN_DYNAMIC_EXCL) == 0 || !dyn_ok),
            "paint keep: node {i} SCAN_DYNAMIC_EXCL diverged from dynamic_ok on recording-only frame",
        );
        return (own_key(rt, i), (flags & SCAN_FITS) != 0 && dyn_ok);
    }
    let found = (k.own_at[i], (flags & SCAN_KEEP) != 0);
    #[cfg(any(test, feature = "test-helpers"))]
    assert_eq!(found, (own_key(rt, i), (flags & SCAN_FITS) != 0 && dynamic_ok(rt, i, flags)), "paint keep: node {i} changed between keep_begin and its open");
    found
}

/// The per-node rows, dissolve flags and modal membership paint reads besides the node.
#[doc(hidden)] pub fn own_key(rt: &RuntimeCore, i: usize) -> u64 {
    own_key_with(rt, rt.tree.has_dissolve, rt.active_modal().is_some(), rt.tree.has_versioned_shapes(), rt.paint.passive_shape_mode, None, i)
}

/// What a node's own fields say: paint reads nothing for it that changes without a new epoch
/// or a scene value.
#[inline]
#[doc(hidden)] pub fn static_ok(n: &Node) -> bool { invalidation::live_bindings_static_ok(n) && static_ok_ignoring_live(n) }
/// Like [`static_ok`], omitting `n.live.is_empty()` for direct `live_fill` patch validation.
#[doc(hidden)] pub fn static_ok_ignoring_live(n: &Node) -> bool {
    let node_cold_ok = n.cold.get().is_none_or(|c| {
        c.scroll.is_none()
            && !c.scroll_axes.x()
            && c.looping.is_none()
            && c.material.is_none()
            && c.native_view.is_none()
            && c.sticky.is_none()
            && c.above.is_none()
            && !c.help_open
    });
    let vis_cold_ok = n.vis.cold.get().is_none_or(|vc| {
        vc.backdrop_blur <= 0.0
            && !vc.clip_in_scroll
            && !vc.clip_fade_while_moving
            && vc.effect.is_none_or(|e| !e.backdrop_bounded)
            && vc.shader.is_none() && vc.mask.is_none() && vc.motion_blur.is_none() && vc.render_effect.is_none() && vc.alpha_cast == 0
            && vc.web_image.is_none()
    }) && !n.scroll_edges.fade_style.has_blur();
    let text_cold_ok = n.text().and_then(|t| t.cold.get()).is_none_or(|tc| {
        tc.advance_in.is_none()
            && !tc.pills.iter().any(crate::text::PillChip::has_image)
    });
    n.input.is_none()
        && !n.ime_cursor()
        && !n.vis.has_surface()
        && !n.vis_flags.cache()
        && !n.vis_flags.raise()
        && n.static_scale == 1.0
        && !n.scale_track()
        && node_cold_ok
        && vis_cold_ok
        && text_cold_ok
}

/// What the runtime holds for a node besides it: selection and marks (`SCAN_RANGED`),
/// reveals, loops, scales settling, sticky holds, exiting roots and folds.
#[doc(hidden)] pub fn dynamic_ok(rt: &RuntimeCore, i: usize, flags: u8) -> bool {
    if (flags & SCAN_RANGED) != 0
        || (rt.paint.keep.or_init().has_lifted && (flags & SCAN_LIFTED_EXCL) != 0)
        || rt.paint.row_mask_at(i) >= 0.0
        || rt.caret_browse_collapsed_on(i).is_some()
    {
        return false;
    }
    let id = rt.tree.node(i).id;
    (!rt.motion.reveal_fading(id))
        && (rt.motion.loops_is_empty() || !rt.motion.has_loop(id))
        && rt.paint.static_scales.get().is_none_or(|scales| !scales.contains_key(&id))
        && !rt.motion.has_retreating_shadows(id)
        && (rt.tree.node(i).growth.is_none() || !rt.growth_rigid_active(id))
        && (!rt.scroll.requests.has_keeps() || rt.scroll.hold_of(&rt.tree.node(i).path).is_none())
        && (rt.motion.fold_headers.is_empty()
            || !rt.motion.fold_headers.values().any(|p| p == &rt.tree.node(i).path))
        && (rt.scene.exiting().is_empty() || !rt.is_exiting(id))
        && invalidation::row_pose_ancestor_ok(rt, i, flags)
}

#[path = "build/upload_prefix.rs"]
#[doc(hidden)] pub mod upload_prefix;

#[cfg(test)]
#[path = "keep_scan/tests.rs"]
mod tests;
