//! What paint keep asks of each node: its own key, what its fields say, and what the runtime
//! holds for it besides them.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

#[path = "keep_scan/invalidation.rs"]
#[doc(hidden)] pub mod invalidation;
#[path = "keep_scan/records.rs"]
#[doc(hidden)] pub mod records;

#[doc(hidden)] pub use invalidation::{mark_focus_dirty, mark_links_dirty, prepare_lifted, sync_focus_stamp};
#[doc(hidden)] pub use records::{classify_unfit_node, unmark_after};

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
fn fold_sticky_band(base: u64, nodes: &[Node], sticky_frame: &inh::StickyFrameTable, i: usize) -> u64 {
    let Some(pr) = nodes[i].parent() else { return base };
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

/// Inherited state keys for node `i`, folding the enclosing scaled snap layer's `LayerSnap` and
/// scroll viewport's sticky band so neither a changed layer nor a resized viewport reuses stale paint.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn inh_keys_for(nodes: &[Node], has_sticky: bool, sticky_frame: &inh::StickyFrameTable, pixel_snap: &pixel_snap::Glides, i: usize, p: &Inh, m: &inh::InhMod, clips: ([f32; 4], [f32; 4]), c: &InhCold, is_default_cold: bool) -> (u64, u64) {
    let (inh, inh_base) = inh_keys(p, m, c, is_default_cold, clips);
    if !has_sticky && c.snap_layer == 0 { return (inh, inh_base); }
    let xor_mix = shift::contain::mix_growth_bottom(c.growth_bottom)
        ^ inh::rigid_glide_mask(c.rigid_gliding, c.rigid_corr);
    let mut base = fold_layer_snap(inh_base ^ xor_mix, pixel_snap, c.snap_layer);
    if has_sticky {
        base = fold_sticky_band(base, nodes, sticky_frame, i);
    }
    base ^= xor_mix;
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
    pixel_snap: &pixel_snap::Glides,
    nodes: &[Node],
    has_sticky: bool,
    sticky_frame: &inh::StickyFrameTable,
    i: usize,
    p: &Inh,
    clips: ([f32; 4], [f32; 4]),
    pcold_buf: Option<&InhCold>,
) -> (u64, u64) {
    let pmod = inh::resolve_inh_mod(p, inh_mods);
    let (pcold, from_table, is_default) = match pcold_buf {
        Some(c) => (c, false, c.is_default_sans_clip_spill()),
        None => match p.cold.checked_sub(1).and_then(|k| inh_cold.get(k as usize)) {
            Some(c) => (c, true, c.clip_spill.is_some() && c.is_default_sans_clip_spill()),
            None => (&InhCold::DEFAULT, true, true),
        },
    };
    let sticky_id = if has_sticky {
        nodes[i].parent().map_or(0, |pr| sticky_frame.raw_idx(pr))
    } else {
        0
    };
    let inh_base = if from_table && (!has_sticky || sticky_id != u16::MAX) {
        let key = InhBaseKey::of(p, if is_default { 0 } else { p.cold }, sticky_id);
        match *cache {
            Some((k, base)) if k == key => base,
            _ => {
                let (_, base) = inh_keys(p, pmod, pcold, is_default, clips);
                let xor_mix = if has_sticky || pcold.snap_layer != 0 {
                    shift::contain::mix_growth_bottom(pcold.growth_bottom)
                        ^ inh::rigid_glide_mask(pcold.rigid_gliding, pcold.rigid_corr)
                } else { 0 };
                let raw_base = fold_layer_snap(base ^ xor_mix, pixel_snap, pcold.snap_layer);
                let base = (if has_sticky { fold_sticky_band(raw_base, nodes, sticky_frame, i) } else { raw_base }) ^ xor_mix;
                *cache = Some((key, base));
                base
            }
        }
    } else {
        let xor_mix = if has_sticky || pcold.snap_layer != 0 {
            shift::contain::mix_growth_bottom(pcold.growth_bottom)
                ^ inh::rigid_glide_mask(pcold.rigid_gliding, pcold.rigid_corr)
        } else { 0 };
        let raw_base = fold_layer_snap(inh_keys(p, pmod, pcold, is_default, clips).1 ^ xor_mix, pixel_snap, pcold.snap_layer);
        (if has_sticky { fold_sticky_band(raw_base, nodes, sticky_frame, i) } else { raw_base }) ^ xor_mix
    };
    let lx = pixel_snap.layer_snap_x(pcold.snap_layer);
    let full = shift::inh_key_from_base(inh_base, [p.dx, p.dy, p.rigid[0], p.rigid[1]], [pcold.scroll_dy_err, pcold.scroll_rigid_err], pcold.snap_shift_int, [pcold.snap_steady[0], pcold.snap_contain[0], lx[0], lx[1]], pcold.group_rect, clips.0, clips.1, pcold.fade_origin, pcold.paint_fade_origin);
    #[cfg(any(test, feature = "test-helpers"))]
    debug_assert_eq!((full, inh_base), inh_keys_for(nodes, has_sticky, sticky_frame, pixel_snap, i, p, pmod, clips, pcold, is_default));
    (full, inh_base)
}

/// Frame-wide flags hoisted once before `keep_begin`'s `0..n` walk so per-node checks avoid
/// touching empty maps, inactive modal scopes or cold `Node` fields.
#[doc(hidden)] pub struct ScanCtx {
    has_dissolve: bool,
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
    #[doc(hidden)] pub any_per_node_dynamic: bool,
    #[doc(hidden)] pub plain_own: Option<u64>,
}

/// Pre-marks sparse per-node dynamic exclusions (`SCAN_DYNAMIC_EXCL`) once in `O(K)` before
/// `keep_begin`'s `0..n` walk — covering collapsed caret-browse focus, settling static scales,
/// retreating shadows, sparse loops/reveals, held sticky headers, and fold headers — and builds
/// [`ScanCtx`] for the remaining per-node checks.
#[doc(hidden)] pub fn prepare_scan_ctx(rt: &mut RuntimeCore) -> ScanCtx {
    const SPARSE_DYNAMIC_LIMIT: usize = 64;
    let n = rt.tree.nodes.len();
    let collapsed_caret = rt
        .edit
        .selectable
        .phase
        .selection()
        .filter(|sel| sel.far.is_none() && sel.anchor == sel.focus)
        .filter(|_| rt.caret_browsing_focused_host().is_some_and(|h| rt.caret_browse_caret_visible(h)))
        .and_then(|_| rt.caret_browse_focus_in(&rt.tree.nodes))
        .map(|(fi, _, _)| fi);
    if let Some(fi) = collapsed_caret
        && fi < n
    {
        rt.paint.keep.or_insert().scan_flags[fi] |= SCAN_DYNAMIC_EXCL;
    }
    let node_index = &rt.tree.node_index;
    let state::PaintState { static_scales, keep, .. } = &mut rt.paint;
    let mark = |flags: &mut [u8], id: NodeId| {
        if let Some(&i) = node_index.get(&id) && i < n { flags[i] |= SCAN_DYNAMIC_EXCL; true } else { false }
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
    let has_modal = rt.active_modal().is_some();
    let has_versioned_shape = rt.tree.has_versioned_shapes();
    let has_active_growth = rt.motion.has_active_growth;
    let has_active_rigid = rt.paint.pixel_snap.get().is_some_and(|snap| snap.has_any_active_rigid());
    let has_exits = !rt.scene.exiting().is_empty();
    let has_row_mask = !rt.paint.row_mask.is_empty();
    let plain_own = (!has_dissolve
        && !rt.tree.has_cache
        && rt.paint.row_dy.is_empty()
        && rt.paint.row_h.is_empty()
        && rt.paint.row_phase_pt.is_empty()
        && !has_row_mask)
        .then(|| {
            let mut h = rune_motion::Fx::default();
            bits(&mut h, &[0.0, -1.0, -1.0]);
            h.write_u64(0);
            h.write_u8(1 << 1);
            h.finish()
        });
    let any_per_node_dynamic = has_row_mask
        || has_reveals
        || has_loops
        || has_active_growth
        || has_active_rigid
        || has_unresolved_hold
        || has_unresolved_fold_header
        || has_exits;
    ScanCtx {
        has_dissolve,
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
        any_per_node_dynamic,
        plain_own,
    }
}

/// Computes `ScanCtx::plain_own` on first-paint frames (`!k.on`) so the next `same_id_topo`
/// commit knows whether Paint N used uniform `default_own`.
#[doc(hidden)] pub fn compute_plain_own(rt: &RuntimeCore) -> Option<u64> {
    (!rt.tree.has_dissolve && rt.active_modal().is_none() && !rt.tree.has_cache
        && rt.paint.row_dy.is_empty()
        && rt.paint.row_h.is_empty() && rt.paint.row_phase_pt.is_empty()
        && rt.paint.row_mask.is_empty())
        .then(|| {
            let mut h = rune_motion::Fx::default();
            bits(&mut h, &[0.0, -1.0, -1.0]);
            h.write_u64(0);
            h.write_u8(1 << 1);
            h.finish()
        })
}

/// Same-topology commit metadata proven in `finalize_apply` so `keep_begin` reuses `k.old`,
/// `k.end`, `SCAN_FITS`, and skips `own_and_dynamic` across unchanged-epoch clean spans.
#[derive(Default)]
#[doc(hidden)] pub struct SameTopoState {
    base_gen: u64,
    to_gen: u64,
    #[doc(hidden)] pub len: usize,
    valid: bool,
    clean_from_gen: u64,
    epoch_after_apply: u32,
    text_fill_gen_after_apply: u64,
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
        let end = if self.cur_nodes_gen == Some(nodes_gen) && self.recs.len() == nodes_len {
            self.recs.get(o)?.end
        } else if self.end_nodes_gen == Some(nodes_gen) && self.end.len() == nodes_len {
            *self.end.get(o)?
        } else if self.prev_nodes_gen == Some(nodes_gen) && self.prev.len() == nodes_len {
            self.prev.get(o)?.end
        } else {
            return None;
        };
        Some(end as usize)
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
    #[doc(hidden)] pub fn clear_same_id_topo(&mut self) { self.same_topo.valid = false; self.same_topo.clean_spans.clear(); }

    #[inline]
    #[doc(hidden)] pub fn on_identity_nodes_gen(&mut self, before_gen: u64, after_gen: u64) {
        if before_gen == after_gen { return; }
        if self.cur_nodes_gen == Some(before_gen) { self.cur_nodes_gen = Some(after_gen); }
        if self.end_nodes_gen == Some(before_gen) { self.end_nodes_gen = Some(after_gen); }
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

    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn note_same_id_topo(
        &mut self, prev_gen: u64, cur_gen: u64, len: usize, clean_epochs_proven: bool,
        skip_spans: &[crate::runtime::memo_reuse::CleanApplySpan],
        reused: &[crate::runtime::memo_reuse::ReusedSpan], virtual_lists: &[usize], live_nodes: &[usize], text_fill_gen: u64,
    ) {
        let prev_painted = self.cur_nodes_gen == Some(prev_gen);
        let st = &mut self.same_topo;
        if !prev_painted && st.valid && st.to_gen == prev_gen && st.len == len { st.to_gen = cur_gen; }
        else { (st.base_gen, st.to_gen, st.len, st.valid) = (prev_gen, cur_gen, len, true); }
        st.clean_spans.clear();
        if !clean_epochs_proven || skip_spans.is_empty() || text_fill_gen != st.text_fill_gen_at_paint { return; }
        if !records::reused_spans_ordered_disjoint(reused) { return; }
        debug_assert!(live_nodes.windows(2).all(|w| w[0] < w[1]));
        let mut ri = 0usize;
        for cs in skip_spans {
            let cs_start = cs.new_start;
            let Some(cs_end) = cs_start.checked_add(cs.len) else { continue; };
            if cs.len == 0 || cs_start != cs.old_start || cs_end > len { continue; }
            if !records::covered_by_in_place_reused(reused, &mut ri, cs_start, cs_end) { continue; }
            if !virtual_lists.is_empty() && { let lo = virtual_lists.partition_point(|&vi| vi < cs_start); lo < virtual_lists.len() && virtual_lists[lo] < cs_end } { continue; }
            let (mut cur, mut li) = (cs_start, if live_nodes.is_empty() { 0 } else { live_nodes.partition_point(|&i| i < cs_start) });
            while cur < cs_end {
                let end = live_nodes.get(li).copied().filter(|&i| i < cs_end).map_or(cs_end, |i| { li += 1; i });
                if cur < end && let Some(last) = st.clean_spans.last_mut() && last.1 as usize == cur { last.1 = end as u32; }
                else if cur < end { st.clean_spans.push((cur as u32, end as u32)); }
                cur = end.saturating_add(1);
            }
        }
        if !st.clean_spans.is_empty() { (st.clean_from_gen, st.epoch_after_apply, st.text_fill_gen_after_apply) = (prev_gen, current_epoch(), text_fill_gen); }
    }
}

/// Bulk-fills `own_at` and updates `scan_flags` across a proven unchanged-epoch clean span
/// `[s..e)` without reading `Node` or `PaintRec` memory.
#[doc(hidden)] pub fn finish_clean_span_fast(rt: &mut RuntimeCore, ctx: &ScanCtx, s: usize, e: usize, default_own: u64) {
    #[cfg(debug_assertions)]
    for idx in s..e {
        let (dbg_own, dbg_fit) = own_and_dynamic(rt, ctx, idx);
        let k = rt.paint.keep.or_init();
        let flags = k.scan_flags[idx];
        let r = &k.prev[idx];
        let up = rt.tree.nodes[idx].parent().map_or(0, |p| (idx - p) as u32);
        debug_assert_eq!(dbg_own, default_own, "clean span own mismatch at node {idx}");
        debug_assert_eq!(r.epoch, rt.tree.nodes[idx].epoch, "clean span epoch mismatch at node {idx}");
        if (flags & SCAN_LIFTED_EXCL) == 0 {
            debug_assert_eq!(r.own, default_own, "clean span prev.own mismatch at node {idx}");
            debug_assert_eq!(r.up, up, "clean span up mismatch at node {idx}");
        }
        debug_assert_eq!(
            dbg_fit,
            (flags & (SCAN_FITS | SCAN_LIFTED_EXCL | SCAN_DYNAMIC_EXCL)) == SCAN_FITS,
            "clean span fit mismatch at node {idx}"
        );
    }
    #[cfg(not(debug_assertions))]
    let _ = ctx;
    let k = rt.paint.keep.or_insert();
    k.own_at.resize(e, default_own);
    for f in &mut k.scan_flags[s..e] {
        let flags = *f;
        let mut next = flags & !SCAN_LAYOUT_CAND;
        if (flags & (SCAN_FITS | SCAN_LIFTED_EXCL | SCAN_DYNAMIC_EXCL)) == SCAN_FITS {
            next |= SCAN_KEEP;
            if (flags & SCAN_LAYOUT_CAND) == 0 {
                next |= SCAN_LAYOUT_CAND;
                if (flags & SCAN_MOVED) == 0 { next |= SCAN_CLEAN; }
            }
        }
        *f = next;
    }
}

/// Matches current nodes to previous paint indices via cursor advance, 1-step lookahead, and
/// suffix-only `by_id`, returning `(cur_max_id, same_topo)` where `same_topo` is true iff
/// `prev.len() == nodes.len()` and every node `i` matched `o == i` with identical `up`.
#[doc(hidden)] pub fn match_prev_ids(nodes: &[Node], prev: &[PaintRec], prev_max_id: u64, old: &mut Vec<u32>, by_id: &mut HashMap<NodeId, u32>) -> (u64, bool) {
    old.clear(); reserve_twin_headroom(old, nodes.len(), 64); old.resize(nodes.len(), NONE); by_id.clear();
    let mut same_topo = prev.len() == nodes.len();
    let (mut cursor, mut unvisited_lo, mut built, mut cur_max) = (0usize, 0usize, false, 0u64);
    for (i, node) in nodes.iter().enumerate() {
        let id = node.id;
        if id.0 != u64::MAX { cur_max = cur_max.max(id.0.saturating_add(1)); }
        let o = if prev.get(cursor).is_some_and(|r| r.id == id) {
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
            if same_topo && (o != i || prev[i].up != node.parent().map_or(0, |p| (i - p) as u32)) {
                same_topo = false;
            }
        } else {
            same_topo = false;
        }
    }
    (cur_max, same_topo)
}

/// Fills `SCAN_FITS` (`static_ok` per node) in `k.scan_flags`, reusing cached bits across
/// non-committing frames and across proven unchanged-epoch `same_topo.clean_spans`.
#[doc(hidden)] pub fn fill_fits(rt: &mut RuntimeCore, reuse_clean_fits: bool) {
    let n = rt.tree.nodes.len();
    let stamp = (rt.tree.nodes_gen(), current_epoch(), n);
    let k = rt.paint.keep.or_insert();
    if k.fits_stamp == Some(stamp) && k.scan_flags.len() == n { return; }
    let nodes = &rt.tree.nodes;
    let update_node = |k: &mut PaintKeep, i: usize| {
        let o = k.old[i];
        let fits = match k.prev.get(o as usize).filter(|r| o != NONE && r.epoch == nodes[i].epoch) {
            Some(r) => r.fits(),
            None => static_ok(&nodes[i]),
        };
        if fits { k.scan_flags[i] |= SCAN_FITS; } else { k.scan_flags[i] &= !SCAN_FITS; }
        if nodes[i].vis.screen_box() { k.prev_any_screen_box = true; }
        if nodes[i].virtual_list() { k.virtual_list_nodes.push(i as u32); }
    };
    k.virtual_list_nodes.clear();
    if reuse_clean_fits {
        let (mut cur, mut si) = (0usize, 0usize);
        while si < k.same_topo.clean_spans.len() {
            let (cs, ce) = (k.same_topo.clean_spans[si].0 as usize, k.same_topo.clean_spans[si].1 as usize);
            si += 1;
            for i in cur..cs { update_node(k, i); }
            #[cfg(debug_assertions)]
            for i in cs..ce {
                debug_assert_eq!((k.scan_flags[i] & SCAN_FITS) != 0, static_ok(&nodes[i]), "preserved SCAN_FITS mismatch at node {i}");
                debug_assert!(!nodes[i].vis.screen_box() || k.prev_any_screen_box, "clean span missed screen_box at node {i}");
                debug_assert!(!nodes[i].virtual_list(), "clean span contained virtual_list at node {i}");
            }
            cur = ce;
        }
        for i in cur..n { update_node(k, i); }
    } else {
        k.prev_any_screen_box = false;
        for i in 0..n { update_node(k, i); }
    }
    k.subtree_unfit.clear();
    for i in (0..n).rev() {
        if ((k.scan_flags[i] & SCAN_FITS) == 0
            || k.subtree_unfit.get(i).copied().unwrap_or(false))
            && let Some(p) = nodes[i].parent()
        {
            if k.subtree_unfit.len() != n {
                k.subtree_unfit.clear_and_resize(n);
            }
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
    let n = &rt.tree.nodes[i];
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
                    !c.links.is_empty()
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
    if rt.tree.nodes[i].virtual_list() {
        h.write_u64(rt.virtual_growth_origin(i).to_bits());
    }
    let dissolve = has_dissolve && rt.paint.dissolve_scratch.get(i).copied().unwrap_or(false);
    let additive_parent = has_dissolve
        && rt.tree.nodes[i]
            .parent()
            .is_some_and(|p| rt.paint.dissolve_scratch.get(p).copied().unwrap_or(false));
    let modal = !has_modal || !node_may_read_modal(rt, i) || rt.modal_member(i);
    let in_cached = rt.tree.has_cache && rt.paint.cache_inside_scratch.get(i).copied().unwrap_or(false);
    let screen_box = rt.tree.nodes[i].vis.screen_box();
    h.write_u8((dissolve as u8) | ((modal as u8) << 1) | ((additive_parent as u8) << 2) | ((in_cached as u8) << 3) | ((screen_box as u8) << 4));
    if has_versioned_shape
        && let Some(sb) = rt.tree.nodes[i].vis.cold.get().and_then(|vc| vc.shape_builder.as_ref())
        && sb.is_versioned()
    {
        h.write_u64(rev_override.unwrap_or_else(|| sb.effective_rev(passive_shape_mode)));
    }
    h.finish()
}

#[inline]
#[doc(hidden)] pub fn own_and_dynamic(rt: &RuntimeCore, ctx: &ScanCtx, i: usize) -> (u64, bool) {
    const FIT_MASK: u8 = SCAN_FITS | SCAN_RANGED | SCAN_LIFTED_EXCL | SCAN_DYNAMIC_EXCL;
    let is_versioned =
        ctx.has_versioned_shape && rt.tree.versioned_shape_nodes.binary_search(&i).is_ok();
    let own = match ctx.plain_own {
        Some(default_own)
            if !is_versioned
                && !(ctx.has_modal && node_may_read_modal(rt, i))
                && !rt.tree.nodes[i].virtual_list()
                && !rt.tree.nodes[i].vis.screen_box() =>
        {
            default_own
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
        let id = rt.tree.nodes[i].id;
        if (ctx.has_reveals && rt.motion.reveal_fading(id))
            || (ctx.has_loops && rt.motion.has_loop(id))
        {
            return false;
        }
    }
    if (ctx.has_active_growth || ctx.has_active_rigid)
        && rt.tree.nodes[i].growth.is_some()
        && rt.growth_rigid_active(rt.tree.nodes[i].id)
    {
        return false;
    }
    if (ctx.has_unresolved_hold && rt.scroll.hold_of(&rt.tree.nodes[i].path).is_some())
        || (ctx.has_unresolved_fold_header
            && rt
                .motion
                .fold_headers
                .values()
                .any(|p| p == &rt.tree.nodes[i].path))
    {
        return false;
    }
    if ctx.has_exits && rt.subtree_exiting(i) {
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
        return (own_key(rt, i), (flags & SCAN_FITS) != 0 && dynamic_ok(rt, i, flags));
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
#[doc(hidden)] pub fn static_ok(n: &Node) -> bool { n.live.is_empty() && static_ok_ignoring_live(n) }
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
            && c.retained_layer.is_none()
            && !c.help_open
    });
    let vis_cold_ok = n.vis.cold.get().is_none_or(|vc| {
        vc.backdrop_blur <= 0.0
            && !vc.clip_in_scroll
            && !vc.clip_fade_while_moving
            && vc.effect.is_none_or(|e| !e.backdrop_bounded)
            && vc.shader.is_none() && vc.mask.is_none() && vc.motion_blur.is_none() && vc.alpha_cast == 0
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
/// reveals, loops, scales settling, sticky holds, exiting subtrees and folds.
#[doc(hidden)] pub fn dynamic_ok(rt: &RuntimeCore, i: usize, flags: u8) -> bool {
    if (flags & SCAN_RANGED) != 0
        || (rt.paint.keep.or_init().has_lifted && (flags & SCAN_LIFTED_EXCL) != 0)
        || rt.paint.row_mask_at(i) >= 0.0
        || rt.caret_browse_collapsed_on(i).is_some()
    {
        return false;
    }
    let id = rt.tree.nodes[i].id;
    (!rt.motion.reveal_fading(id))
        && (rt.motion.loops_is_empty() || !rt.motion.has_loop(id))
        && rt.paint.static_scales.get().is_none_or(|scales| !scales.contains_key(&id))
        && !rt.motion.has_retreating_shadows(id)
        && (rt.tree.nodes[i].growth.is_none() || !rt.growth_rigid_active(id))
        && (!rt.scroll.requests.has_keeps() || rt.scroll.hold_of(&rt.tree.nodes[i].path).is_none())
        && (rt.motion.fold_headers.is_empty()
            || !rt.motion.fold_headers.values().any(|p| p == &rt.tree.nodes[i].path))
        && (rt.scene.exiting().is_empty() || !rt.subtree_exiting(i))
}

/// Releases excess scratch and cache capacity on `PaintState` when a window or overlay rests.
impl PaintStateKeepScanExt for state::PaintState {
    #[inline]
    fn idle_paint_state_ready(&self) -> bool {
        self.keep.get().is_none_or(|keep| keep.moved.is_empty())
            && self.idle_paint_state_ready_ignoring_moved()
    }

    #[inline]
    fn idle_paint_state_ready_ignoring_moved(&self) -> bool {
        (self.keep.get().is_none_or(|keep| !keep.off_once)
            || self.fast.get().is_some_and(|fast| fast.headless_step && fast.headless_geom_only))
            && self.paint_rank.is_none()
            && self.layer_motion_blurs.is_empty()
            && self
                .element_shaders
                .iter()
                .all(|d| d.textures.iter().all(|t| t.page.is_none()))
            && self.scale_frame.is_none()
            && self.pixel_snap.get().is_none_or(|snap| !snap.easing())
    }

    #[inline]
    fn material_flags_bits(&self) -> u8 {
        #[cfg(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material")))]
        let acrylic = (self.windows_acrylic_materials as u8) << 2;
        #[cfg(not(any(any(test, feature = "test-helpers"), all(target_os = "windows", feature = "windows-system-material"))))]
        let acrylic = 0;
        (self.native_materials as u8)
            | ((self.wayland_blur_materials as u8) << 1)
            | acrylic
            | ((self.native_dot_cycles as u8) << 3)
            | ((self.suppress_under_punch as u8) << 4)
    }

    /// Whether the next paint has been forced fresh via `PaintKeep::off_once`.
    #[inline]
    fn keep_off_once(&self) -> bool {
        self.keep.get().is_some_and(|keep| keep.off_once)
    }

    /// Advances `PaintKeep::frame` without clearing `drawn_rect_wrote`, preserving
    /// `layout_settle_pending()` across same-frame Hold -> Live fallback repaints.
    #[inline]
    fn advance_keep_frame(&mut self) {
        self.keep.or_insert().frame += 1;
    }

    #[inline]
    fn record_idle_skip_hits(&mut self, node_count: usize) {
        let keep = self.keep.or_insert();
        keep.frame_hits = node_count.min(u32::MAX as usize) as u32;
        keep.frame_misses = 0;
    }

    #[inline] fn clear_web_images(&mut self) { self.web_images.clear(); }
    #[inline] fn push_web_image(&mut self, draw: crate::web_image::WebImageDraw) { self.web_images.push(draw); }
    #[inline] fn web_images(&self) -> &[crate::web_image::WebImageDraw] { &self.web_images }
    #[inline] fn clear_native_views(&mut self) { self.native_views.clear(); }
    #[inline] fn push_native_view(&mut self, draw: crate::native_view::NativeViewDraw) { self.native_views.push(draw); }
    #[inline] fn native_views(&self) -> &[crate::native_view::NativeViewDraw] { &self.native_views }
    #[inline] fn native_views_mut(&mut self) -> &mut [crate::native_view::NativeViewDraw] { &mut self.native_views }

    fn note_unresolved_anchor(&mut self, path: &str, key: &str) -> bool {
        if self.unresolved_anchor_warnings.iter().any(|(p, k)| p == path && k == key) {
            return false;
        }
        if self.unresolved_anchor_warnings.len() >= state::MAX_UNRESOLVED_ANCHOR_WARNINGS {
            return false;
        }
        self.unresolved_anchor_warnings.insert((path.to_owned(), key.to_owned()))
    }

    #[cfg(any(test, feature = "test-helpers"))]
    fn push_element_shader_for_test(&mut self, draw: crate::render::ElementShaderDraw) {
        self.element_shaders.push(draw);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintStateKeepScanExt {
    fn idle_paint_state_ready(&self) -> bool;
    fn idle_paint_state_ready_ignoring_moved(&self) -> bool;
    fn material_flags_bits(&self) -> u8;
    fn keep_off_once(&self) -> bool;
    fn advance_keep_frame(&mut self);
    fn record_idle_skip_hits(&mut self, node_count: usize);
    fn clear_web_images(&mut self);
    fn push_web_image(&mut self, draw: crate::web_image::WebImageDraw);
    fn web_images(&self) -> &[crate::web_image::WebImageDraw];
    fn clear_native_views(&mut self);
    fn push_native_view(&mut self, draw: crate::native_view::NativeViewDraw);
    fn native_views(&self) -> &[crate::native_view::NativeViewDraw];
    fn native_views_mut(&mut self) -> &mut [crate::native_view::NativeViewDraw];
    fn note_unresolved_anchor(&mut self, path: &str, key: &str) -> bool;
    #[cfg(any(test, feature = "test-helpers"))]
    fn push_element_shader_for_test(&mut self, draw: crate::render::ElementShaderDraw);
}

#[path = "build/upload_prefix.rs"]
#[doc(hidden)] pub mod upload_prefix;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::memo_reuse::{CleanApplySpan, ReusedSpan};

    #[test]
    fn note_same_id_topo_splits_clean_spans_around_live_nodes() {
        let mut keep = PaintKeep::default();
        keep.cur_nodes_gen = Some(1);
        keep.same_topo.text_fill_gen_at_paint = 7;

        let reused = [
            ReusedSpan { new_start: 0, old_start: 0, len: 10, same_path: true, moved: true },
            ReusedSpan { new_start: 10, old_start: 10, len: 5, same_path: true, moved: true },
            ReusedSpan { new_start: 16, old_start: 16, len: 4, same_path: true, moved: true },
            ReusedSpan { new_start: 21, old_start: 21, len: 1, same_path: true, moved: true },
        ];
        let skip = [
            CleanApplySpan { new_start: 0, old_start: 0, len: 10 },
            CleanApplySpan { new_start: 10, old_start: 10, len: 5 },
            CleanApplySpan { new_start: 16, old_start: 16, len: 4 },
            CleanApplySpan { new_start: 21, old_start: 21, len: 1 },
        ];
        keep.note_same_id_topo(1, 2, 24, true, &skip, &reused, &[], &[0, 3, 4, 9, 21], 7);
        assert_eq!(keep.same_topo.clean_spans, vec![(1, 3), (5, 9), (10, 15), (16, 20)]);

        // Adjacent spans coalesce when no live node sits on the boundary.
        keep.note_same_id_topo(1, 2, 24, true, &skip[..2], &reused, &[], &[5], 7);
        assert_eq!(keep.same_topo.clean_spans, vec![(0, 5), (6, 15)]);

        // A virtual list inside a span still excludes only that span.
        keep.note_same_id_topo(1, 2, 24, true, &skip, &reused, &[2], &[18], 7);
        assert_eq!(keep.same_topo.clean_spans, vec![(10, 15), (16, 18), (19, 20), (21, 22)]);
    }

    fn span(start: usize, len: usize) -> ReusedSpan {
        ReusedSpan { new_start: start, old_start: start, len, same_path: true, moved: true }
    }

    fn clean(new_start: usize, old_start: usize, len: usize) -> CleanApplySpan {
        CleanApplySpan { new_start, old_start, len }
    }

    fn fresh_keep() -> PaintKeep {
        let mut keep = PaintKeep::default();
        keep.cur_nodes_gen = Some(1);
        keep.same_topo.text_fill_gen_at_paint = 7;
        keep
    }

    #[test]
    fn note_same_id_topo_accepts_contiguous_in_place_reuse_spans_and_declines_invalid() {
        let mut keep = fresh_keep();

        // Split-sibling retained-splice layout: 6 in-place reuse spans around one dirty node (11).
        let six = [span(0, 1), span(1, 1), span(2, 8), span(10, 1), span(12, 8), span(20, 2)];
        let both = [clean(0, 0, 11), clean(12, 12, 10)];
        keep.note_same_id_topo(1, 2, 22, true, &both, &six, &[], &[], 7);
        assert_eq!(keep.same_topo_clean_spans(), &[(0, 11), (12, 22)]);

        // Multiple intervals sharing a single reuse span and crossing into a shared second span.
        let shared = [span(0, 5), span(5, 15)];
        keep.note_same_id_topo(1, 2, 20, true, &[clean(2, 2, 6), clean(10, 10, 5)], &shared, &[], &[], 7);
        assert_eq!(keep.same_topo_clean_spans(), &[(2, 8), (10, 15)]);
        keep.note_same_id_topo(1, 2, 20, true, &[clean(2, 2, 3), clean(10, 10, 5)], &[span(0, 20)], &[], &[], 7);
        assert_eq!(keep.same_topo_clean_spans(), &[(2, 5), (10, 15)]);

        // Zero-length reuse spans between valid adjacent spans are ignored.
        let with_zero = [
            span(0, 5),
            ReusedSpan { new_start: 5, old_start: 99, len: 0, same_path: false, moved: false },
            span(5, 5),
        ];
        keep.note_same_id_topo(1, 2, 12, true, &[clean(0, 0, 10)], &with_zero, &[], &[], 7);
        assert_eq!(keep.same_topo_clean_spans(), &[(0, 10)]);

        // Invalidating only the second reuse span declines the first interval while preserving a
        // later independent interval.
        let two_skip = [clean(0, 0, 10), clean(12, 12, 4)];
        let bad_cases: [(&str, &[ReusedSpan]); 7] = [
            ("changed-path", &[span(0, 5), ReusedSpan { same_path: false, ..span(5, 5) }, span(12, 4)]),
            ("not-moved", &[span(0, 5), ReusedSpan { moved: false, ..span(5, 5) }, span(12, 4)]),
            ("shifted-plus", &[span(0, 5), ReusedSpan { old_start: 6, ..span(5, 5) }, span(12, 4)]),
            ("shifted-minus", &[span(0, 5), ReusedSpan { old_start: 4, ..span(5, 5) }, span(12, 4)]),
            ("hole", &[span(0, 5), span(6, 4), span(12, 4)]),
            ("missing-tail", &[span(0, 5), span(12, 4)]),
            ("missing-head", &[span(1, 4), span(5, 5), span(12, 4)]),
        ];
        for (label, reused) in bad_cases {
            keep.note_same_id_topo(1, 2, 16, true, &two_skip, reused, &[], &[], 7);
            assert_eq!(keep.same_topo_clean_spans(), &[(12, 16)], "{label}");
        }

        // Immediately adjacent independent interval after a rejected interval still survives.
        let adj_after_bad = [span(0, 5), ReusedSpan { moved: false, ..span(5, 5) }, span(10, 6)];
        keep.note_same_id_topo(1, 2, 16, true, &[clean(0, 0, 10), clean(10, 10, 6)], &adj_after_bad, &[], &[], 7);
        assert_eq!(keep.same_topo_clean_spans(), &[(10, 16)]);

        // Overlapping, unsorted, or overflowing reuse spans fail closed for the whole frame,
        // including when the first span already covers the requested clean interval.
        let zero_at_10 = ReusedSpan { new_start: 10, old_start: 99, len: 0, same_path: false, moved: false };
        let disordered_cases: [(&str, &[CleanApplySpan], &[ReusedSpan]); 8] = [
            ("overlap-mid", &two_skip, &[span(0, 5), span(4, 6), span(12, 4)]),
            ("trailing-overlap", &[clean(0, 0, 10)], &[span(0, 10), span(5, 10)]),
            ("trailing-overlap-prefix", &[clean(0, 0, 5)], &[span(0, 10), span(5, 10)]),
            ("trailing-overlap-after-zero", &[clean(0, 0, 10)], &[span(0, 10), zero_at_10, span(5, 10)]),
            ("trailing-unsorted-nonadjacent", &[clean(0, 0, 10)], &[span(0, 10), span(12, 4), span(5, 5)]),
            ("unsorted-full", &[clean(0, 0, 10)], &[span(5, 5), span(0, 5)]),
            ("unsorted-trailing", &[clean(5, 5, 5)], &[span(5, 5), span(0, 5)]),
            ("trailing-overflow", &[clean(0, 0, 10)], &[span(0, 10), span(usize::MAX, 1)]),
        ];
        for (label, skip, reused) in disordered_cases {
            keep.note_same_id_topo(1, 2, 20, true, skip, reused, &[], &[], 7);
            assert!(keep.same_topo_clean_spans().is_empty(), "{label}");
        }

        // Shifted clean intervals are declined even when reuse spans share the same nonzero delta,
        // and mismatched-delta adjacent clean intervals do not merge.
        let shifted = [
            ReusedSpan { new_start: 0, old_start: 1, len: 5, same_path: true, moved: true },
            ReusedSpan { new_start: 5, old_start: 6, len: 5, same_path: true, moved: true },
        ];
        keep.note_same_id_topo(1, 2, 16, true, &[clean(0, 1, 10)], &shifted, &[], &[], 7);
        assert!(keep.same_topo_clean_spans().is_empty());
        let mixed_delta = [span(0, 5), ReusedSpan { old_start: 6, ..span(5, 5) }];
        keep.note_same_id_topo(1, 2, 16, true, &[clean(0, 0, 5), clean(5, 6, 5)], &mixed_delta, &[], &[], 7);
        assert_eq!(keep.same_topo_clean_spans(), &[(0, 5)]);

        // Virtual list on the boundary or inside the second span rejects only that interval; live
        // node on the span boundary splits cleanly without merging across it.
        let ok = [span(0, 5), span(5, 5), span(12, 4)];
        keep.note_same_id_topo(1, 2, 16, true, &two_skip, &ok, &[5], &[], 7);
        assert_eq!(keep.same_topo_clean_spans(), &[(12, 16)]);
        keep.note_same_id_topo(1, 2, 16, true, &two_skip, &ok, &[7], &[], 7);
        assert_eq!(keep.same_topo_clean_spans(), &[(12, 16)]);
        keep.note_same_id_topo(1, 2, 16, true, &two_skip, &ok, &[], &[5], 7);
        assert_eq!(keep.same_topo_clean_spans(), &[(0, 5), (6, 10), (12, 16)]);

        // Epoch, text_fill_gen, length, and overflow guards remain intact.
        keep.note_same_id_topo(1, 2, 16, false, &two_skip, &ok, &[], &[], 7);
        assert!(keep.same_topo_clean_spans().is_empty());
        keep.note_same_id_topo(1, 2, 16, true, &two_skip, &ok, &[], &[], 8);
        assert!(keep.same_topo_clean_spans().is_empty());
        keep.note_same_id_topo(1, 2, 9, true, &[clean(0, 0, 10)], &ok, &[], &[], 7);
        assert!(keep.same_topo_clean_spans().is_empty());
        let overflow_reused = [span(usize::MAX, 1)];
        keep.note_same_id_topo(1, 2, 16, true, &[clean(usize::MAX, usize::MAX, 1), clean(0, 0, 5)], &overflow_reused, &[], &[], 7);
        assert!(keep.same_topo_clean_spans().is_empty());
    }

    #[test]
    fn covered_by_in_place_reused_rejects_empty_inverted_and_trailing_overlap() {
        let valid = [span(0, 10), span(10, 10)];
        for (start, end) in [(0, 0), (5, 5), (20, 20), (10, 5), (1, 0), (usize::MAX, 0), (usize::MAX, usize::MAX)] {
            let mut ri = 1usize;
            assert!(!records::covered_by_in_place_reused(&valid, &mut ri, start, end), "({start}, {end})");
            assert_eq!(ri, 1, "({start}, {end}) must not advance cursor");
        }

        let trailing_bad: [(&str, &[ReusedSpan], usize, usize); 6] = [
            ("overlap-exact", &[span(0, 10), span(5, 10)], 0, 10),
            ("overlap-prefix", &[span(0, 10), span(5, 10)], 0, 5),
            ("overlap-duplicate", &[span(0, 10), span(0, 10)], 0, 10),
            ("unsorted-trailing", &[span(5, 5), span(0, 5)], 5, 10),
            ("multi-span-trailing-overlap", &[span(0, 5), span(5, 5), span(8, 4)], 0, 10),
            ("overflow-trailing", &[span(0, 10), span(usize::MAX, 1)], 0, 10),
        ];
        for (label, reused, start, end) in trailing_bad {
            let mut ri = 0usize;
            assert!(!records::covered_by_in_place_reused(reused, &mut ri, start, end), "{label}");
        }

        let mut ri = 0usize;
        assert!(records::covered_by_in_place_reused(&valid, &mut ri, 0, 10));
        assert_eq!(ri, 0);
        assert!(records::covered_by_in_place_reused(&valid, &mut ri, 10, 20));
        assert_eq!(ri, 1);

        // Full-slice ordering helper accepts sorted disjoint spans (ignoring zero-length ones) and
        // rejects overlapping, unsorted, or overflowing spans.
        assert!(records::reused_spans_ordered_disjoint(&[]));
        assert!(records::reused_spans_ordered_disjoint(&[span(0, 5), span(5, 0), span(5, 5), span(12, 3)]));
        assert!(!records::reused_spans_ordered_disjoint(&[span(0, 10), span(5, 10)]));
        assert!(!records::reused_spans_ordered_disjoint(&[span(0, 10), span(10, 0), span(5, 10)]));
        assert!(!records::reused_spans_ordered_disjoint(&[span(0, 10), span(12, 4), span(5, 5)]));
        assert!(!records::reused_spans_ordered_disjoint(&[span(0, 10), span(usize::MAX, 1)]));
    }
}
