//! Outlined `#[cold] #[inline(never)]` helpers for `keep`:
//! env-flag initialization, unrecorded/`!on` `keep_begin` resets and invalidation,
//! deferred-record and selection/mark range setup, debug-verify guards, sticky-toggle and
//! bank-stamp invalidation, cache/growth span tracking, slow per-node scan fallback, and
//! `keep_open` lifted-node / mid-frame page-reset paths.

#![forbid(unsafe_code)]

use rune_motion::NodeId;
use crate::runtime::{RuntimeCore, paint::{PaintSlotExt, state::{BitVec, PaintState}}, types::{Node, TreeState}};
use crate::text::TextSystem;
use super::{MAX_CACHE_SPANS, NONE, PaintKeep, PaintRec, SCAN_CLEAN, SCAN_FITS, SCAN_KEEP, SCAN_LAYOUT_CAND, SCAN_MOVED, SCAN_RANGED, bank, layout_shift, log_level, logging, pages, reserve_twin_headroom, scan, shift, topo};

pub(super) struct UnrecordedCtx<'a> {
    pub(super) n: usize, pub(super) has_flights: bool,
    pub(super) prev_key: Option<u64>, pub(super) key: Option<u64>,
    pub(super) retry_stamp_ok: bool, pub(super) was_off_once: bool,
    pub(super) cur_focus: Option<&'a str>, pub(super) cur_focus_flags: (bool, bool, bool),
    pub(super) cur_default_ring: Option<NodeId>, pub(super) cur_links: [Option<NodeId>; 3],
}

pub(super) struct BeginOffCtx {
    pub(super) n: usize, pub(super) live_n: usize, pub(super) has_flights: bool,
    pub(super) prev_key: Option<u64>, pub(super) key: Option<u64>,
    pub(super) retry_stamp_ok: bool, pub(super) was_off_once: bool,
    pub(super) has_sticky: bool, pub(super) prev_has_sticky: bool,
    pub(super) has_lifted: bool, pub(super) layer_order_gen: u64,
    pub(super) cur_epoch: u32, pub(super) text_fill_gen: u64,
    pub(super) cur_focus_flags: (bool, bool, bool),
    pub(super) cur_default_ring: Option<NodeId>, pub(super) cur_links: [Option<NodeId>; 3],
}

#[derive(Default)] pub(super) struct CleanStops { vs: usize, vl: usize, cache: usize, gd: usize, pgd: usize }

#[cold] #[inline(never)] pub(super) fn read_disabled_env() -> bool { rune_core::env::var_os("RUNE_PAINT_KEEP").is_some_and(|v| v == "0") }
#[cold] #[inline(never)] pub(super) fn read_log_level_env() -> u8 {
    match rune_core::env::var_os("RUNE_PAINT_KEEP_LOG") { None => 0, Some(v) if v == "0" => 0, Some(v) if v == "2" => 2, Some(_) => 1 }
}
#[cold] #[inline(never)] pub(super) fn log_unshareable(rt: &RuntimeCore) {
    eprintln!("rune: paint keep off: text flights {}, flying {}, rank {}", rt.motion.flights().len(), rt.motion.flying.len(), rt.paint.paint_rank.is_some());
}

#[cfg(debug_assertions)] #[cold] #[inline(never)]
pub(super) fn reset_verify(k: &mut PaintKeep, n: usize) {
    k.verify.clear(); k.verify_shift.clear(); k.verify_layout_shift.clear(); k.verify_span = (0, 0);
    if !k.force_copy { k.verify.resize(n, NONE); k.verify_shift.resize(n, None); }
}

#[cold] #[inline(never)] pub(super) fn reset_unrecorded_begin(k: &mut PaintKeep, ctx: UnrecordedCtx<'_>) {
    k.prev_plain_own = None; k.prev_exiting_start = 0;
    k.prev_cache_spans.clear(); k.prev_cache_overflow = true;
    k.prev_growth_dirty.clear(); k.prev_growth_dirty_overflow = true;
    k.prev_has_sticky = false; k.prev_frame_has_sticky = false;
    k.prev_lifted_gen = None; k.prev_paint_epoch = None;
    k.cur_layer_order_gen = None; k.same_layer_order = false; k.lifted_stamp = None;
    k.clear_deferred_recs();
    k.clear_same_id_topo();
    if k.track_reasons { k.record_begin_off(ctx.n, ctx.has_flights, ctx.prev_key, ctx.key, ctx.retry_stamp_ok, ctx.was_off_once, false); }
    scan::sync_focus_stamp(k, ctx.cur_focus, ctx.cur_focus_flags, ctx.cur_default_ring);
    k.prev_link_nodes = ctx.cur_links;
}

#[must_use]
#[cold] #[inline(never)] pub(super) fn prepare_deferred_recs(k: &mut PaintKeep, order: Option<&[u32]>, layer_order_gen: u64, live_n: usize, slot_cap: usize) -> bool {
    let Some(order) = order else { k.clear_deferred_recs(); return true; };
    let fail_closed = |k: &mut PaintKeep| {
        k.recs.fill(PaintRec::default());
        k.shift.fill(shift::ShiftRec::default());
        k.clear_deferred_recs();
    };
    if order.len() != live_n || live_n > slot_cap || k.recs.len() != slot_cap { fail_closed(k); return false; }
    // Only nodes deferred behind a higher-indexed node in `layer_paint_order` can sit
    // inside `..k.hi` before `keep_open` / copy writes them (scanned by `unmark_after`
    // and retained capture closing). `k.shift` is never read before a node is opened.
    let stamp = (layer_order_gen, live_n, slot_cap);
    if k.deferred_recs_stamp != Some(stamp) {
        k.clear_deferred_recs();
        let limit = live_n / 2;
        let mut max_seen = 0usize;
        for &idx in order {
            let j = idx as usize;
            if j >= slot_cap { fail_closed(k); return false; }
            if !k.deferred_recs_all {
                if j < max_seen {
                    if k.deferred_recs.len() >= limit { k.deferred_recs.clear(); k.deferred_recs_all = true; }
                    else { k.deferred_recs.push(idx); }
                } else { max_seen = j; }
            }
        }
        k.deferred_recs_stamp = Some(stamp);
    }
    if k.deferred_recs_all { k.recs.fill(PaintRec::default()); }
    else { for &j in &k.deferred_recs { if let Some(slot) = k.recs.get_mut(j as usize) { *slot = PaintRec::default(); } } }
    true
}

/// Rebuilds a stale `layer_paint_order` at most once after `prepare_deferred_recs` fails closed,
/// returning the refreshed `(tree_order, has_lifted, layer_order_gen)` so `build` cannot walk stale slots.
#[cold] #[inline(never)]
pub(super) fn recover_stale_layer_order(rt: &mut RuntimeCore, flying: bool, live_n: usize, slot_cap: usize) -> (bool, bool, u64) {
    if !rt.paint.layer_paint_order.is_empty() { rt.sync_layer_paint_order(false, false); }
    let mut tree_order = !rt.paint.layer_paint_order.is_empty();
    let mut layer_order_gen = rt.paint.layer_order_gen;
    let k = rt.paint.keep.or_insert();
    (k.lifted_stamp, k.on) = (None, false);
    if k.swapped_from_bank { k.bank.clear(); k.swapped_from_bank = false; }
    if tree_order {
        let ok = prepare_deferred_recs(k, Some(&rt.paint.layer_paint_order), layer_order_gen, live_n, slot_cap);
        if !ok && k.recs.len() == slot_cap {
            rt.paint.clear_layer_paint_order();
            rt.commit.apply_scratch.layer_order_guard = Default::default();
            (tree_order, layer_order_gen) = (false, rt.paint.layer_order_gen);
        }
    } else {
        k.clear_deferred_recs();
    }
    let has_lifted = !flying && (rt.tree.has_raise || (tree_order && rt.paint.has_lifted_anchors()));
    rt.paint.keep.or_insert().has_lifted = has_lifted;
    (tree_order, has_lifted, layer_order_gen)
}

#[cold] #[inline(never)] pub(super) fn mark_ranged_flags(flags: &mut [u8], sel: &[(usize, usize, usize)], marks: &[(usize, usize, usize)]) {
    for r in sel.iter().chain(marks) { if let Some(at) = flags.get_mut(r.0) { *at |= SCAN_RANGED; } }
}

#[cfg(debug_assertions)] #[cold] #[inline(never)]
pub(super) fn debug_verify_preserved_lifted(rt: &RuntimeCore, n: usize, tree_order: bool) {
    let mut expected = vec![false; n];
    for j in crate::runtime::paint::helpers::iter_all_slots(&rt.tree) {
        if rt.tree.node(j).vis_flags.raise() || (tree_order && rt.paint.is_lifted_anchor(j)) || rt.tree.parent_of(j).is_some_and(|p| expected[p]) { expected[j] = true; }
    }
    let mut rev = crate::runtime::paint::helpers::RevAllSlots::new(&rt.tree);
    while let Some(j) = rev.next(&rt.tree) { if expected[j] && let Some(p) = rt.tree.parent_of(j) { expected[p] = true; } }
    let flags = &rt.paint.keep.or_init().scan_flags;
    debug_assert!(
        expected.iter().enumerate().all(|(j, &e)| ((flags[j] & super::SCAN_LIFTED_EXCL) != 0) == e),
        "preserved SCAN_LIFTED_EXCL diverged from prepare_lifted"
    );
}

#[cold] #[inline(never)] pub(super) fn match_prev_topo_cold(k: &mut PaintKeep, tree: &TreeState, n: usize, same_topo_known: bool, prev_gen: Option<u64>, nodes_gen: u64) -> bool {
    if same_topo_known {
        k.old.clear(); reserve_twin_headroom(&mut k.old, n, 64); k.old.extend(0..n as u32);
        k.old_identity_len = Some(n);
        if k.cur_topo_gen == prev_gen && k.cur_topo.len() == n { k.cur_topo_gen = Some(nodes_gen); }
        if k.prev_topo_gen == prev_gen && k.prev_topo.len() == n { k.prev_topo_gen = Some(nodes_gen); }
        k.cur_max_id = k.prev_max_id;
        return true;
    }
    k.old_identity_len = None;
    let (cur_max, struct_same) = scan::match_prev_ids(tree, &k.prev, &k.prev_topo, k.prev_max_id, &mut k.old, &mut k.by_id);
    k.cur_max_id = cur_max;
    if struct_same { k.old_identity_len = Some(n); } else { k.end_nodes_gen = None; }
    struct_same
}

#[inline(always)] fn sync_prev_growth_dirty(k: &mut PaintKeep, has_plain_own: bool, has_sparse: bool, growth_dirty_nodes: &[u32], overflow: bool) {
    k.prev_growth_dirty.clear();
    if has_plain_own && !overflow {
        if has_sparse { k.prev_growth_dirty.extend_from_slice(growth_dirty_nodes); }
        k.prev_growth_dirty_overflow = false;
    } else {
        k.prev_growth_dirty_overflow = true;
    }
}

#[cold] #[inline(never)] pub(super) fn finish_begin_off(rt: &mut RuntimeCore, ctx: BeginOffCtx) {
    let first_plain_own = scan::compute_plain_own(rt);
    let first_sparse_growth = first_plain_own.is_some() && !scan::growth_rows_empty(&rt.paint);
    let has_cache = rt.tree.has_cache;
    let PaintState { cache_inside_scratch, growth_dirty_nodes, growth_dirty_overflow, keep, .. } = &mut rt.paint;
    let k = keep.or_insert();
    k.prev_plain_own = first_plain_own;
    k.prev_exiting_start = if first_plain_own.is_some() { u32::MAX } else { 0 };
    sync_prev_growth_dirty(k, first_plain_own.is_some(), first_sparse_growth, growth_dirty_nodes, *growth_dirty_overflow);
    if has_cache { k.prev_cache_overflow = !cache_inside_scratch.collect_one_runs(ctx.n, MAX_CACHE_SPANS, &mut k.prev_cache_spans); }
    else { k.prev_cache_spans.clear(); k.prev_cache_overflow = false; }
    (k.prev_frame_has_sticky, k.prev_has_sticky) = (ctx.prev_has_sticky, ctx.has_sticky);
    (k.prev_lifted_gen, k.prev_paint_epoch, k.cur_layer_order_gen, k.same_layer_order) = (ctx.has_lifted.then_some(ctx.layer_order_gen), Some(ctx.cur_epoch), Some(ctx.layer_order_gen), false);
    k.same_topo.text_fill_gen_at_paint = ctx.text_fill_gen;
    if k.track_reasons { k.record_begin_off(ctx.live_n, ctx.has_flights, ctx.prev_key, ctx.key, ctx.retry_stamp_ok, ctx.was_off_once, true); }
    scan::sync_focus_stamp(k, rt.kbd.focus.path(), ctx.cur_focus_flags, ctx.cur_default_ring);
    k.prev_link_nodes = ctx.cur_links;
}

#[cold] #[inline(never)] pub(super) fn mark_sticky_toggle_dirty(tree: &TreeState, k: &mut PaintKeep, has_sticky: bool) {
    if has_sticky && k.sticky_frame.len() != k.prev.len() {
        k.sticky_frame.prepare_reusing_ancestors(k.prev.len(), None);
    }
    // `update_layer_paint_order` gives modal/portal nodes rank 257 only beside a sticky sibling
    // (while `has_sticky`).
    for (i, node) in tree.walk_nodes() {
        if node.handlers.get().is_some_and(|h| h.modal.is_some())
            || (tree.has_portal && node.portal_meta().is_some())
        {
            k.scan_flags[i] |= SCAN_MOVED | SCAN_LAYOUT_CAND;
        }
    }
}

#[cold] #[inline(never)] pub(super) fn verify_bank_stamps(rt: &mut RuntimeCore, n: usize) {
    if !bank::ENABLED { return; }
    let capture = n >= bank::MIN_BANK_NODES && !rt.paint.spatial.is_active_entries();
    let geom = rt.tree.geom(&rt.commit.layout);
    let (scene, tree, text, trg) = (&rt.scene, &rt.tree, &rt.text, rt.tree.text_release_gen);
    let k = rt.paint.keep.or_insert();
    k.bank_text_release_gen = trg;
    bank::mark_mismatched_stamps(k, scene, tree, geom, text, capture);
}

#[cold] #[inline(never)] pub(super) fn check_cache_spans(cache_inside_scratch: &BitVec, k: &mut PaintKeep, n: usize, non_commit_clean: bool) -> (bool, bool, bool) {
    if non_commit_clean && !k.prev_cache_overflow {
        #[cfg(debug_assertions)]
        {
            let fit = cache_inside_scratch.collect_one_runs(n, MAX_CACHE_SPANS, &mut k.cur_cache_spans);
            debug_assert!(fit && k.prev_cache_spans == k.cur_cache_spans, "cached node spans diverged on non-commit frame");
        }
        (true, false, false)
    } else {
        let fit = cache_inside_scratch.collect_one_runs(n, MAX_CACHE_SPANS, &mut k.cur_cache_spans);
        let ok = fit && !k.prev_cache_overflow && k.prev_cache_spans == k.cur_cache_spans;
        (ok, !fit, true)
    }
}

#[inline(always)] fn clamp_u32(slice: &[u32], idx: &mut usize, i: usize, chunk_end: usize) -> usize {
    while *idx < slice.len() && (slice[*idx] as usize) < i { *idx += 1; }
    slice.get(*idx).map_or(chunk_end, |&v| chunk_end.min(v as usize))
}

#[cold] #[inline(never)]
pub(super) fn clamp_clean_chunk_end(rt: &RuntimeCore, scan_ctx: &scan::ScanCtx, i: usize, mut chunk_end: usize, (non_commit_clean, has_cache): (bool, bool), stops: &mut CleanStops) -> usize {
    let vs = &rt.tree.versioned_shape_nodes;
    while stops.vs < vs.len() && vs[stops.vs] < i { stops.vs += 1; }
    if let Some(&v) = vs.get(stops.vs) { chunk_end = chunk_end.min(v); }
    let k = rt.paint.keep.or_init();
    if non_commit_clean { chunk_end = clamp_u32(&k.virtual_list_nodes, &mut stops.vl, i, chunk_end); }
    if has_cache {
        let cs = &k.prev_cache_spans;
        while stops.cache < cs.len() && (cs[stops.cache].1 as usize) <= i { stops.cache += 1; }
        if let Some(&(es, _)) = cs.get(stops.cache) { chunk_end = chunk_end.min(es as usize); }
    }
    if scan_ctx.has_sparse_growth_dirty { chunk_end = clamp_u32(&rt.paint.growth_dirty_nodes, &mut stops.gd, i, chunk_end); }
    if !k.prev_growth_dirty.is_empty() { chunk_end = clamp_u32(&k.prev_growth_dirty, &mut stops.pgd, i, chunk_end); }
    chunk_end
}

#[inline(always)] fn scan_one_node(rt: &mut RuntimeCore, scan_ctx: &scan::ScanCtx, i: usize, same_topo: bool, evicted_pages: u32) {
    let parent = rt.tree.parent_of(i);
    let (own, fit) = scan::own_and_dynamic(rt, scan_ctx, i);
    let k = rt.paint.keep.or_insert();
    k.own_at[i] = own;
    if fit { k.scan_flags[i] |= SCAN_KEEP; }
    let o = if same_topo { i as u32 } else { k.old[i] };
    let focus_or_link = (k.scan_flags[i] & SCAN_LAYOUT_CAND) != 0;
    k.scan_flags[i] &= !SCAN_LAYOUT_CAND;
    let moved = (k.scan_flags[i] & SCAN_MOVED) != 0;
    if logging() {
        let why = if !fit { 0 } else if o == NONE { 1 } else if moved { 2 } else if k.prev[o as usize].epoch != rt.tree.node(i).epoch { 3 } else if k.prev[o as usize].own != own { 4 } else { 5 };
        k.why[why] += 1;
        if (why == 2 || why == 3) && log_level() == 2 {
            eprintln!("rune: paint keep:   {} {}", if why == 2 { "moved" } else { "rebuilt" }, rt.tree.node(i).path);
        }
    }
    if fit && o != NONE && !focus_or_link {
        let r = &k.prev[o as usize];
        let parent_slot = parent.map_or(NONE, |p| p as u32);
        if r.epoch == rt.tree.node(i).epoch && r.own == own
            && !pages::rec_touches_mask(r, &k.prev_rec_extras, &k.prev_pages, evicted_pages)
        {
            if same_topo {
                if topo::prev_same_parent(*r, parent_slot) {
                    k.scan_flags[i] |= SCAN_LAYOUT_CAND;
                    if !moved { k.scan_flags[i] |= SCAN_CLEAN; }
                }
            } else if let Some(p) = parent {
                let po = k.old[p];
                if po != NONE && topo::prev_same_parent(*r, po) {
                    let same_pos = topo::same_prev_sibling(&rt.tree, &k.prev_topo, &k.old, i, o as usize);
                    if same_pos { k.scan_flags[i] |= SCAN_LAYOUT_CAND; }
                    if !moved && (same_pos || rt.tree.node(p).looping.is_none()) { k.scan_flags[i] |= SCAN_CLEAN; }
                }
            } else if topo::prev_same_parent(*r, NONE) {
                k.scan_flags[i] |= SCAN_LAYOUT_CAND;
                if !moved { k.scan_flags[i] |= SCAN_CLEAN; }
            }
        }
    }
}

#[cold] #[inline(never)] pub(super) fn scan_slow_node(rt: &mut RuntimeCore, scan_ctx: &scan::ScanCtx, i: usize, same_topo: bool, evicted_pages: u32) {
    scan_one_node(rt, scan_ctx, i, same_topo, evicted_pages);
}
#[cold] #[inline(never)] pub(super) fn scan_all_nodes_slow(rt: &mut RuntimeCore, scan_ctx: &scan::ScanCtx, same_topo: bool, evicted_pages: u32) {
    let mut slots = topo::AllSlots::new(&rt.tree);
    while let Some(i) = slots.next(&rt.tree) { scan_one_node(rt, scan_ctx, i, same_topo, evicted_pages); }
}

#[cold] #[inline(never)] pub(super) fn sync_post_scan_growth_and_cache(paint: &mut PaintState, has_plain_own: bool, has_sparse: bool, has_cache: bool, (swap, overflow): (bool, bool)) {
    let PaintState { growth_dirty_nodes, growth_dirty_overflow, keep, .. } = paint;
    let k = keep.or_insert();
    sync_prev_growth_dirty(k, has_plain_own, has_sparse, growth_dirty_nodes, *growth_dirty_overflow);
    if !has_cache { k.prev_cache_spans.clear(); k.prev_cache_overflow = false; }
    else if swap { std::mem::swap(&mut k.prev_cache_spans, &mut k.cur_cache_spans); k.prev_cache_overflow = overflow; }
}

#[cold] #[inline(never)] pub(super) fn open_lifted_node(k: &mut PaintKeep, node: &Node, i: usize) {
    let mut rec = PaintRec::default();
    (rec.id, rec.epoch) = (node.id, node.epoch);
    rec.set_fits((k.scan_flags[i] & SCAN_FITS) != 0);
    (k.recs[i], k.shift[i]) = (rec, shift::ShiftRec::default());
}
#[cold] #[inline(never)] pub(super) fn sync_mid_frame_pages(k: &mut PaintKeep, text: &TextSystem) {
    if k.on { k.page_track.sync_mid_frame(&text.atlas, &k.prev, &k.prev_rec_extras, &k.prev_pages, &k.old, &mut k.scan_flags); layout_shift::clear_layout_cand(&mut k.scan_flags); }
    else { k.page_track.sync_recording(&text.atlas); }
}
