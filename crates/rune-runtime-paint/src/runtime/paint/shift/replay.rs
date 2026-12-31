//! Replay a kept subtree's instances, drawn rects, inherited state, and sticky frames at a new scroll offset.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;
use crate::runtime::paint::keep::slices::copy_prev_slices;

#[path = "replay/cold.rs"]
mod cold;
#[path = "replay/plain.rs"]
mod plain;

/// Frame-wide cached `prev_cold -> cur_cold` entry for uniform `has_scroll_err` shifted copies,
/// avoiding repeated 360 B `InhCold` copies and `intern_inh_cold` scans across sibling rows.
#[derive(Clone, Copy, Default)]
#[doc(hidden)] pub struct ShiftedColdEntry {
    key: [u64; 6],
    mapped: u32,
}

#[inline(always)]
fn shifted_cold_cache_key(plan: &ShiftPlan) -> [u64; 6] {
    [
        u64::from(plan.old_dy.to_bits()) | (u64::from(plan.new_dy.to_bits()) << 32),
        u64::from(plan.old_rigid_y.to_bits()) | (u64::from(plan.new_rigid_y.to_bits()) << 32),
        if plan.new_scroll_dy_err == 0.0 { 0 } else { plan.new_scroll_dy_err.to_bits() },
        if plan.new_scroll_rigid_err == 0.0 { 0 } else { plan.new_scroll_rigid_err.to_bits() },
        if plan.ddy64 == 0.0 { 0 } else { plan.ddy64.to_bits() },
        plan.snap_shift_int_delta as u64,
    ]
}

#[inline(always)]
fn intern_inh_cold_with_parent(
    parent_idx: Option<usize>,
    inh_scratch: &[Inh],
    inh_cold: &mut Vec<InhCold>,
    val: &InhCold,
    check_default: bool,
) -> u32 {
    let parent_cold = parent_idx.map_or(0, |p| inh_scratch[p].cold);
    inh::store_inh_cold_in(inh_cold, parent_cold, val, check_default)
}

#[cold]
#[inline(never)]
fn shifted_cold_remap_miss(h: &mut Inh, old_cold: u32, parent_idx: Option<usize>, inh_scratch: &[Inh], inh_cold: &mut Vec<InhCold>, k: &mut PaintKeep, plan: &ShiftPlan, shift_cold_key: [u64; 6], s: f32, pow2: bool) {
    let mut cold = k.inh_cold[old_cold as usize - 1];
    shift_scroll_y(h, &mut cold.scroll_dy_err, &mut cold.scroll_rigid_err, plan, s, pow2);
    if plan.snap_shift_int_delta != 0 { cold.snap_shift_int = cold.snap_shift_int.saturating_sub(plan.snap_shift_int_delta); }
    let mapped = intern_inh_cold_with_parent(parent_idx, inh_scratch, inh_cold, &cold, true);
    h.cold = mapped;
    if f32_same(h.dy, plan.new_dy) && f32_same(h.rigid[1], plan.new_rigid_y) && let Some(enc) = mapped.checked_add(1) && let Some(slot) = k.shifted_cold_remap.get_mut(old_cold as usize - 1) {
        *slot = ShiftedColdEntry { key: shift_cold_key, mapped: enc };
    }
}

#[cold]
#[inline(never)]
fn shift_drawn_slow(old: [f32; 4], h: &Inh, plan: &ShiftPlan, (s, pow2): (f32, bool), sctx: scene_access::SceneReadCtx<'_>, node: &Node, (local_h, row_h): (f32, f32)) -> [f32; 4] {
    shift_drawn(old, h, plan, s, pow2, (sctx, node, local_h, row_h))
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[allow(clippy::too_many_arguments)]
fn remap_kept_inh_cold_with_parent(
    parent_idx: Option<usize>,
    old_parent_idx: Option<usize>,
    inh_scratch: &[Inh],
    inh_cold: &mut Vec<InhCold>,
    k_inh: &[Inh],
    k_inh_cold: &[InhCold],
    old: u32,
    last: &mut (u32, u32),
) -> u32 {
    if old == last.0 {
        last.1
    } else if let (Some(p), Some(op)) = (parent_idx, old_parent_idx) && k_inh[op].cold == old {
        inh_scratch[p].cold
    } else {
        let mapped = intern_inh_cold_with_parent(parent_idx, inh_scratch, inh_cold, &k_inh_cold[old as usize - 1], false);
        *last = (old, mapped);
        mapped
    }
}

#[inline(always)]
#[doc(hidden)] pub fn remap_kept_inh_cold_one(
    tree: &crate::runtime::types::TreeState,
    inh_scratch: &[Inh],
    inh_cold: &mut Vec<InhCold>,
    k: &PaintKeep,
    (i, o, idx): (usize, usize, usize),
    old: u32,
    last: &mut (u32, u32),
) -> u32 {
    let parent_idx = tree.node(idx).parent();
    let old_parent_idx = parent_idx.filter(|&p| p >= i).map(|p| o + (p - i));
    remap_kept_inh_cold_with_parent(parent_idx, old_parent_idx, inh_scratch, inh_cold, &k.inh, &k.inh_cold, old, last)
}

/// Remaps a non-zero prior-frame `InhCold` handle `old` after `PaintKeep::cold_remap` missed.
///
/// Because `cold_remap` missed and `k.inh_cold` was already deduplicated when recorded on the
/// prior frame, each `old` slot enters here at most once per frame (so `inh_cold` stays bounded
/// by `k.inh_cold.len()` plus freshly painted entries). Entries with `snap_parent.is_some()`
/// (distinct per painted-visible snapped row) only compare against `parent_cold` and skip
/// `inh::store_inh_cold_in`'s 8-entry tail scan.
#[inline(always)]
#[doc(hidden)] pub fn remap_kept_inh_cold_uncached(
    tree: &crate::runtime::types::TreeState,
    inh_scratch: &[Inh],
    inh_cold: &mut Vec<InhCold>,
    k: &PaintKeep,
    (i, o, idx): (usize, usize, usize),
    old: u32,
    last: &mut (u32, u32),
) -> u32 {
    let parent_idx = tree.node(idx).parent();
    if old == last.0 {
        last.1
    } else if let Some(p) = parent_idx && p >= i && k.inh[o + (p - i)].cold == old {
        inh_scratch[p].cold
    } else {
        let val = &k.inh_cold[old as usize - 1];
        let mapped = if val.snap_parent.is_some() {
            debug_assert!(*val != InhCold::DEFAULT, "caller guaranteed non-default InhCold");
            let parent_cold = parent_idx.map_or(0, |p| inh_scratch[p].cold);
            if parent_cold != 0
                && inh_cold.get(parent_cold as usize - 1).is_some_and(|p| val.may_eq(p) && p == val)
            {
                parent_cold
            } else {
                inh_cold.push(*val);
                inh_cold.len() as u32
            }
        } else {
            intern_inh_cold_with_parent(parent_idx, inh_scratch, inh_cold, val, false)
        };
        *last = (old, mapped);
        mapped
    }
}

#[inline(always)]
#[doc(hidden)] pub fn resolve_shift_origin(table: &[[f32; 4]], id: u32) -> [f32; 4] {
    match id.checked_sub(1).and_then(|k| table.get(k as usize)) { Some(&o) => o, None => [0.0; 4] }
}

#[inline]
#[doc(hidden)] pub fn intern_shift_origin(table: &mut Vec<[f32; 4]>, origin: [f32; 4]) -> u32 {
    let bits = origin.map(f32::to_bits);
    if bits == [0; 4] { return 0; }
    let start = table.len().saturating_sub(16);
    if let Some(off) = table[start..].iter().rposition(|o| o.map(f32::to_bits) == bits) {
        return (start + off) as u32 + 1;
    }
    table.push(origin);
    table.len() as u32
}

/// Copies a kept subtree's emitted instances, marks, hits, atlas pages, held images, and glyph
/// count from the previous frame, applying `plan`'s translation when scroll-shifting.
#[doc(hidden)] pub fn copy_kept_visible(rt: &mut RuntimeCore, r: PaintRec, b: KeepBases, glyph_count: &mut usize, plan: Option<&ShiftPlan>) {
    copy_prev_slices(rt, r, b[0], b[1], plan.map(|p| [p.ddx, p.ddy]));
    rt.hit.record_spatial_since(b[1], b[2], b[3], b[4], b[5], rt.paint.spatial.cur_sid());
    if let Some(plan) = plan {
        if plan.shift_x != 0.0 || plan.shift_y != 0.0 || plan.clip_changed {
            layers::shift_instances(&mut rt.instances[b[0]..], plan);
        }
        if plan.edge_clipped {
            for q in &mut rt.instances[b[0]..] { q.clip = intersect(q.clip, plan.outer_paint_clip); }
        }
    }
    let k = rt.paint.keep.or_insert();
    if plan.is_none() && r.capture_slot() == 0 {
        let [ilo, ihi] = r.inst(&k.prev_rec_extras);
        k.record_clean_inst_span(b[0], ilo as usize, (ihi - ilo) as usize);
    }
    let r_pages = r.pages(&k.prev_rec_extras);
    if r_pages[1] > r_pages[0] {
        let pages = r_pages[0] as usize..r_pages[1] as usize;
        k.pages.extend_from_slice(&k.prev_pages[pages.clone()]);
        for &(page, texels) in &k.prev_pages[pages] { rt.text.touch_quad(page, texels); }
    }
    let r_imgs = r.images(&k.prev_rec_extras);
    if r_imgs[1] > r_imgs[0] {
        k.images.extend_from_slice(&k.prev_images[r_imgs[0] as usize..r_imgs[1] as usize]);
    }
    *glyph_count += r.glyphs(&k.prev_rec_extras) as usize;
}

/// Single-pass fused metadata rebase for a scroll-shifted subtree (or contiguous sibling run)
/// from `o..o+len` into `i..i+len`. Uses `idx - prev.up` for descendant parents (avoiding cold
/// `tree.nodes[idx]` loads) and frame-wide remap tables (`mod_remap`, `cold_remap`, `clip_remap`,
/// `shifted_cold_remap`).
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn rebase_shifted_metadata(
    rt: &mut RuntimeCore,
    i: usize,
    o: usize,
    len: usize,
    root_parent: Option<usize>,
    plan: &ShiftPlan,
    deltas: &reclip::RebaseDeltas,
    multi_sib: bool,
) {
    let (s, pow2) = (rt.env.scale, is_pow2_scale(rt.env.scale));
    let has_clip = (plan.flags & INNER_CLIP) != 0;
    let has_layer = (plan.flags & HAS_LAYER) != 0;
    let has_round = (plan.flags & INNER_ROUND) != 0;
    let shift_round = has_round && plan.mode == ShiftMode::Visible && (plan.shift_x != 0.0 || plan.shift_y != 0.0);
    let has_hover = (plan.flags & INNER_HOVER) != 0;
    let has_self_contain = (plan.contain & contain::CONTAIN_SELF) != 0;
    let has_sticky = rt.tree.has_sticky;
    let (paint, tree, geom, scene, sticky_frame, motion, virtuals) =
        (&mut rt.paint, &rt.tree, rt.tree.geom(&rt.commit.layout), &rt.scene, &mut rt.scroll.sticky_frame, &rt.motion, &rt.commit.virtuals);
    let (row_dy_empty, no_virtual_growth) = (paint.row_dy.is_empty(), motion.stacks.is_empty() || virtuals.is_empty());
    let eff_op_changed = plan.eff_opacity_base_xor != 0;
    let (new_eff_op, new_eff_mod) = if eff_op_changed {
        let ph = paint.inh_scratch[root_parent.expect("eff_opacity shift requires parent")];
        (ph.opacity, ph.mod_id)
    } else { (1.0, 0) };
    let (pixel_snap, k) = (paint.pixel_snap.or_init(), paint.keep.or_insert());
    let (has_mods, prev_inh_mods_mutated) = (!k.inh_mods.is_empty(), k.prev_inh_mods_mutated);
    // `copy_shifted_one` preserves `[sf[0], sf[1], sf[4], sf[5]]` (the only band hashed by
    // `fold_sticky_band`) verbatim for every interior descendant parent `pr = idx - p.up`,
    // and `fold_sticky_band` runs inside the XOR-masked pair so `growth_bottom_base_xor` commutes.
    let sticky_base_kept = !has_sticky || k.prev_frame_has_sticky;
    let expected_gb_xor = if plan.growth_bottom_changed {
        let old_gb = root_parent.and_then(|pr| k.old.get(pr).copied()).and_then(|po| k.inh.get(po as usize))
            .and_then(|ph| ph.cold.checked_sub(1)).and_then(|c| k.inh_cold.get(c as usize)).and_then(|ic| ic.growth_bottom);
        contain::mix_growth_bottom(old_gb) ^ contain::mix_growth_bottom(plan.outer_growth_bottom)
    } else { 0 };
    let rigid_glide_changed = (plan.growth_bottom_base_xor ^ plan.eff_opacity_base_xor ^ plan.moving.base_xor) != expected_gb_xor;
    let (new_rigid_gliding, new_rigid_corr) = if rigid_glide_changed {
        root_parent.map_or(([false; 2], [0.0; 2]), |pr| {
            let pc = paint.inh_scratch[pr].cold.checked_sub(1).map_or(&InhCold::DEFAULT, |c| &paint.inh_cold[c as usize]);
            (pc.rigid_gliding, pc.rigid_corr)
        })
    } else { ([false; 2], [0.0; 2]) };
    let moving_cold_changed = plan.moving.rounded_changed || plan.moving.anchors_changed;
    let new_anchors = if plan.moving.anchors_changed {
        root_parent.map(|pr| {
            let pc = paint.inh_scratch[pr].cold.checked_sub(1).map_or(&InhCold::DEFAULT, |c| &paint.inh_cold[c as usize]);
            moving_inh::ScaleAnchors::from_cold(pc)
        })
    } else { None };
    #[cfg(debug_assertions)]
    let (old_eff_op, old_eff_mod) = if eff_op_changed {
        let ph = k.inh[k.old[root_parent.unwrap()] as usize];
        (ph.opacity, ph.mod_id)
    } else { (1.0, 0) };
    let use_shifted_cold_cache = plan.has_scroll_err && (plan.flags & HAS_NON_UNIFORM_SCROLL_CHILD) == 0
        && row_dy_empty && !has_hover && !shift_round && !plan.group_rect_moved && !plan.fade_origin_changed
        && !plan.growth_bottom_changed && !rigid_glide_changed && !moving_cold_changed && !has_self_contain && !(plan.ddx != 0.0 && plan.contain_x_shifted);
    let shift_cold_key = if use_shifted_cold_cache { shifted_cold_cache_key(plan) } else { [0; 6] };
    let fast_clean_child_key = !has_clip && !has_layer && !has_hover && !has_round
        && !plan.group_rect_moved && !plan.fade_origin_changed && plan.contain == 0
        && !plan.contain_x_shifted && plan.snap_layer == 0;
    let prev_root_origin_id = k.prev_shift[o].origin_id;
    let prev_root_origin = resolve_shift_origin(&k.prev_shift_origins, prev_root_origin_id);
    let root_origin_new = [
        shift_offset(prev_root_origin[0], plan.ddx, s, pow2),
        if plan.has_scroll_err { plan.new_dy } else { shift_offset(prev_root_origin[1], plan.ddy, s, pow2) },
        shift_offset(prev_root_origin[2], plan.ddx, s, pow2),
        if plan.has_scroll_err { plan.new_rigid_y } else { shift_offset(prev_root_origin[3], plan.ddy, s, pow2) },
    ];
    let root_origin_id = intern_shift_origin(&mut k.shift_origins, root_origin_new);
    let mut origin_cache = plain::OriginCache {
        last_old_id: if plan.has_scroll_err { u32::MAX } else { prev_root_origin_id },
        last_new: root_origin_new, last_bits: root_origin_new.map(f32::to_bits), last_id: root_origin_id,
    };
    let mut child_key_cache = plain::ChildKeyCache::EMPTY;
    let (mut last_cold, mut last_clip, mut last_mod, mut last_sticky) = ((0u32, 0u32), (0u16, 0u16), (0u32, 0u32), (0u16, 0u16));
    let mut last_mut_cold = (u32::MAX, 0u32);
    let (mut last_no_spill_cold, mut last_plain_cold) = (0u32, 0u32);
    let (mut last_off_clip, mut last_vis_clip) = ((inh::CLIP_OVERFLOW, 0u16), (inh::CLIP_OVERFLOW, false, 0u16, 0u16));
    let dense = multi_sib || k.subtrees_dense_preorder(i, o, len);
    let same_topo = k.last_same_topo;
    let mut sub = (!dense).then(|| crate::runtime::paint::helpers::SameBandSubtree::new(tree, i));
    let (mut layer_end, mut round_end, mut self_contain_end, mut next_sib, mut cur_sib_root) = (0usize, 0usize, 0usize, i, i);
    let update_clips = (has_clip || has_layer || plan.clip_changed)
        && !(plan.mode == ShiftMode::Visible && !plan.clip_changed && plan.shift_x == 0.0 && plan.shift_y == 0.0);
    let can_plain_subtree = dense && len > 1 && !plan.has_scroll_err && !has_sticky && !prev_inh_mods_mutated
        && !has_self_contain && !plan.contain_x_shifted && !plan.recompute_drawn_y
        && plan.origin_rebase_y == 0.0 && row_dy_empty && no_virtual_growth
        && !plan.fade_origin_changed && !plan.growth_bottom_changed && !rigid_glide_changed
        && !(plan.moving.rounded_changed && has_clip) && !plan.moving.anchors_changed && !plan.moving.layer_y_changed;

    let mut d = 0usize;
    while d < len {
        let (idx, old_idx) = if dense {
            (i + d, o + d)
        } else {
            let Some(c) = sub.as_mut().and_then(|it| it.next(tree)) else { break };
            let oc = if same_topo { c } else { k.old[c] as usize };
            debug_assert_ne!(oc, super::super::NONE as usize, "sparse shift replay unmatched slot {c}");
            (c, oc)
        };
        let (p, mut ps) = (k.prev[old_idx], k.prev_shift[old_idx]);
        let is_sib_root = if multi_sib {
            if idx == next_sib {
                cur_sib_root = idx;
                next_sib += k.subtree_len[idx] as usize;
                true
            } else { false }
        } else { d == 0 };
        let parent_idx = if is_sib_root {
            root_parent
        } else if dense {
            Some(p.parent_slot.wrapping_add(deltas.node_delta()) as usize)
        } else {
            tree.parent_of(idx)
        };
        let old_parent_idx = if is_sib_root {
            None
        } else if dense {
            parent_idx.map(|pr| o + (pr - i))
        } else {
            (p.parent_slot != super::super::NONE).then_some(p.parent_slot as usize)
        };
        debug_assert_eq!(parent_idx, tree.node(idx).parent());

        if can_plain_subtree && !is_sib_root && d >= layer_end && !(shift_round && d < round_end)
            && (ps.extra_flags & HAS_OWN_INH_HANDLE) == 0
            && (ps.flags & (INNER_CLIP | INNER_HOVER | HAS_LAYER | INNER_ROUND)) == 0
            && p.has_children()
        {
            let sub_end = d + p.subtree_len as usize;
            let pr = parent_idx.unwrap();
            let (parent_h, old_parent_h) = (paint.inh_scratch[pr], k.inh[o + (pr - i)]);
            if old_parent_h.clip_id != inh::CLIP_OVERFLOW && parent_h.clip_id != inh::CLIP_OVERFLOW
                && plain::cold_is_plain(parent_h.cold, &paint.inh_cold, shift_round, &mut last_no_spill_cold, &mut last_plain_cold)
                && plain::offscreen_clip_is_identity(update_clips && plan.mode == ShiftMode::Offscreen, parent_h.clip_id, &paint.inh_clips, &mut last_off_clip)
            {
                debug_assert!(sub_end <= len && (!multi_sib || i + sub_end <= next_sib));
                plain::rebase_plain_subtree(
                    (i, o, d, sub_end), (s, pow2), fast_clean_child_key, eff_op_changed.then_some((new_eff_op, new_eff_mod)),
                    parent_h, plan, deltas, tree, geom, scene,
                    &mut paint.inh_scratch, &paint.inh_clips, &paint.inh_cold, &mut paint.drawn, &paint.row_h,
                    k, &mut origin_cache, &mut child_key_cache,
                    #[cfg(debug_assertions)] plain::PlainDebug { has_hover, old_parent_h, old_eff: (old_eff_op, old_eff_mod), sticky_frame, pixel_snap, inh_mods: &paint.inh_mods },
                );
                d = sub_end;
                continue;
            }
        }

        if has_layer && (ps.flags & SELF_LAYER) != 0 { layer_end = layer_end.max(d + p.subtree_len as usize); }
        if shift_round && plain::has_rounded_clip(tree, idx, ps.flags) { round_end = round_end.max(d + p.subtree_len as usize); }
        if has_self_contain && tree.node(idx).vis.cold.get().and_then(|vc| vc.paint_contain) == Some(crate::el::PaintContain::SelfOrigin) {
            self_contain_end = self_contain_end.max(d + p.subtree_len as usize);
        }

        let old_h = k.inh[old_idx];
        let mut h = old_h;
        let old_cold = h.cold;
        if eff_op_changed {
            #[cfg(debug_assertions)]
            {
                debug_assert_eq!(old_h.opacity.to_bits(), old_eff_op.to_bits());
                debug_assert_eq!(old_h.mod_id, old_eff_mod);
            }
            h.opacity = new_eff_op;
            h.mod_id = new_eff_mod;
        } else if has_mods && h.mod_id != 0 {
            let old_m = h.mod_id;
            h.mod_id = if old_m == last_mod.0 {
                last_mod.1
            } else if let Some(&cached) = k.mod_remap.get(old_m as usize - 1) && cached != 0 {
                last_mod = (old_m, cached);
                cached
            } else {
                let pm = parent_idx.map_or(0, |pr| paint.inh_scratch[pr].mod_id);
                let m = inh::store_inh_mod_in(&mut paint.inh_mods, pm, k.inh_mods[old_m as usize - 1]);
                if let Some(slot) = k.mod_remap.get_mut(old_m as usize - 1) { *slot = m; }
                last_mod = (old_m, m);
                m
            };
        }
        h.dx = shift_offset(h.dx, plan.ddx, s, pow2);
        h.rigid[0] = shift_offset(h.rigid[0], plan.ddx, s, pow2);

        if use_shifted_cold_cache && old_cold != 0 && f32_same(old_h.dy, plan.old_dy) && f32_same(old_h.rigid[1], plan.old_rigid_y) {
            if let Some(&entry) = k.shifted_cold_remap.get(old_cold as usize - 1) && entry.mapped != 0 && entry.key == shift_cold_key {
                (h.dy, h.rigid[1], h.cold) = (plan.new_dy, plan.new_rigid_y, entry.mapped - 1);
            } else {
                shifted_cold_remap_miss(&mut h, old_cold, parent_idx, &paint.inh_scratch, &mut paint.inh_cold, k, plan, shift_cold_key, s, pow2);
            }
        } else {
            if !plan.has_scroll_err {
                h.dy = shift_offset(h.dy, plan.ddy, s, pow2);
                h.rigid[1] = shift_offset(h.rigid[1], plan.ddy, s, pow2);
            }
            let shift_contain_x = plan.ddx != 0.0 && (plan.contain_x_shifted || d < self_contain_end);
            let shift_node_round = shift_round && d < round_end;
            let hover_only = (has_hover || plan.group_rect_moved)
                && !plan.has_scroll_err
                && !shift_node_round
                && !plan.fade_origin_changed
                && !plan.growth_bottom_changed
                && !rigid_glide_changed
                && !moving_cold_changed
                && !shift_contain_x;
            let remap_cold = if hover_only {
                let ctx = cold::ColdMut { tree, inh_scratch: &paint.inh_scratch, inh_cold: &mut paint.inh_cold, prev_inh: &k.inh, prev_cold: &k.inh_cold, plan };
                cold::apply_hover_only(ctx, &mut h, (old_h.clip_id, old_cold, ps.flags), idx, parent_idx, old_parent_idx, is_sib_root)
            } else if shift_node_round || plan.fade_origin_changed || plan.growth_bottom_changed || rigid_glide_changed || moving_cold_changed || shift_contain_x || plan.has_scroll_err {
                let ctx = cold::ColdMut { tree, inh_scratch: &paint.inh_scratch, inh_cold: &mut paint.inh_cold, prev_inh: &k.inh, prev_cold: &k.inh_cold, plan };
                let mf = cold::MutColdFlags { is_sib_root, has_hover, shift_contain_x, shift_node_round, rigid_glide_changed, new_rigid: (new_rigid_gliding, new_rigid_corr), new_anchors, s, pow2 };
                cold::apply_mut_cold(ctx, &mut h, (old_h.clip_id, old_cold, ps.flags), idx, parent_idx, old_parent_idx, mf, &mut last_mut_cold);
                false
            } else {
                old_cold != 0
            };
            if remap_cold {
                h.cold = if old_cold == last_cold.0 {
                    last_cold.1
                } else if let Some(&cached) = k.cold_remap.get(old_cold as usize - 1) && cached != 0 {
                    let m = cached - 1;
                    last_cold = (old_cold, m);
                    m
                } else {
                    let m = if hover_only {
                        let mapped = intern_inh_cold_with_parent(parent_idx, &paint.inh_scratch, &mut paint.inh_cold, &k.inh_cold[old_cold as usize - 1], false);
                        last_cold = (old_cold, mapped);
                        mapped
                    } else {
                        remap_kept_inh_cold_with_parent(parent_idx, old_parent_idx, &paint.inh_scratch, &mut paint.inh_cold, &k.inh, &k.inh_cold, old_cold, &mut last_cold)
                    };
                    if let Some(enc) = m.checked_add(1) && let Some(slot) = k.cold_remap.get_mut(old_cold as usize - 1) { *slot = enc; }
                    m
                };
            }
        }

        let old_d = k.drawn[old_idx];
        let new_drawn = if !h.snap_off() && !plan.recompute_drawn_y {
            let nx = if plan.ddx == 0.0 { old_d[0] } else if pow2 { old_d[0] + plan.ddx } else { grid(old_d[0] + plan.ddx, s) };
            let ny = if plan.ddy == 0.0 { old_d[1] } else if pow2 { old_d[1] + plan.ddy } else { grid(old_d[1] + plan.ddy, s) };
            [nx, ny, old_d[2], old_d[3]]
        } else {
            let row_h = paint.row_h.get(idx).copied().unwrap_or(-1.0);
            shift_drawn_slow(old_d, &h, plan, (s, pow2), scene_access::SceneReadCtx::from_geom(tree, geom, scene), tree.node(idx), (geom.h(tree.node(idx)), row_h))
        };
        paint.drawn[idx] = new_drawn;

        let parent_cid = parent_idx.map_or(inh::CLIP_DEFAULT, |pr| paint.inh_scratch[pr].clip_id);
        if update_clips {
            plain::update_shifted_clips(
                &mut h, old_h, parent_idx, parent_cid, is_sib_root, d < layer_end, has_clip,
                new_drawn, s, ps.flags, idx, plan, tree, &paint.inh_scratch, &mut paint.inh_clips,
                &mut paint.inh_cold, &k.inh_clips, &k.inh_cold,
                &mut last_no_spill_cold, &mut last_off_clip, &mut last_vis_clip,
            );
        } else if old_h.clip_id != inh::CLIP_DEFAULT && old_h.clip_id != inh::CLIP_OVERFLOW {
            if old_h.clip_id == last_clip.0 {
                h.clip_id = last_clip.1;
            } else if let Some(&cached) = k.clip_remap.get((old_h.clip_id - 1) as usize) && cached != 0 {
                h.clip_id = cached;
                last_clip = (old_h.clip_id, cached);
            } else {
                let (c, pc) = k.inh_clips[(old_h.clip_id - 1) as usize];
                if let Some(cid) = inh::store_inh_clips_inline(&mut paint.inh_clips, parent_cid, c, pc) {
                    h.clip_id = cid;
                    if let Some(slot) = k.clip_remap.get_mut((old_h.clip_id - 1) as usize) { *slot = cid; }
                    last_clip = (old_h.clip_id, cid);
                } else {
                    plain::store_shifted_clips_spill(&mut h, parent_idx, parent_cid, (c, pc), true, &paint.inh_scratch, &mut paint.inh_clips, &mut paint.inh_cold);
                }
            }
        }
        paint.inh_scratch[idx] = h;

        if has_sticky { sticky_frame.copy_shifted_one(idx, old_idx, &k.sticky_frame, plan.ddx, plan.ddy, &mut last_sticky); }
        if plan.origin_rebase_y != 0.0 && idx < k.cur_scene_stamps.len() && k.cur_scene_stamps[idx].rect[0].is_finite() {
            k.cur_scene_stamps[idx].rect[1] = (f64::from(k.cur_scene_stamps[idx].rect[1]) - f64::from(plan.origin_rebase_y)) as f32;
        }

        ps.bounds = [ps.bounds[0] + plan.ddx_px, ps.bounds[1] + plan.ddy_px, ps.bounds[2] + plan.ddx_px, ps.bounds[3] + plan.ddy_px];
        ps.cull = [ps.cull[0] + plan.ddx_px, ps.cull[1] + plan.ddy_px, ps.cull[2] + plan.ddx_px, ps.cull[3] + plan.ddy_px];
        let (new_origin_id, new_inh) = if is_sib_root {
            ps.inh_base = plan.inh_base;
            (root_origin_id, plan.inh_full)
        } else {
            ps.inh_base ^= plan.growth_bottom_base_xor;
            let pr = parent_idx.unwrap();
            if !plan.has_scroll_err {
                let (o_new, oid) = origin_cache.resolve_no_err(ps.origin_id, &k.prev_shift_origins, &mut k.shift_origins, plan.ddx, plan.ddy, s, pow2);
                let key = if fast_clean_child_key {
                    let pc = paint.inh_scratch[pr].cold;
                    let (cp_err, cp_si) = if pc == 0 { ([0.0; 2], 0) } else { let c = &paint.inh_cold[pc as usize - 1]; ([c.scroll_dy_err, c.scroll_rigid_err], c.snap_shift_int) };
                    inh_key_from_base(ps.inh_base, o_new, cp_err, cp_si, [plan.outer_snap_steady_x, plan.outer_snap_contain_x, 0.0, 0.0], plan.outer_group_rect, plan.outer_clip, plan.outer_paint_clip, plan.outer_fade_origin, plan.outer_paint_fade_origin)
                } else {
                    let env = cold::ChildKeyEnv {
                        tree, sticky_frame, pixel_snap, inh_mods: &paint.inh_mods, inh_clips: &paint.inh_clips,
                        inh_cold: &paint.inh_cold, inh_scratch: &paint.inh_scratch, row_dy: &paint.row_dy,
                        motion, virtuals, plan, s, has_sticky, sticky_base_kept, shift_round,
                        row_dy_empty, no_virtual_growth, fast_clean_child_key,
                    };
                    cold::child_key_no_err_slow(&env, idx, pr, &mut ps.inh_base, &mut child_key_cache)
                };
                (oid, key)
            } else {
                let env = cold::ChildKeyEnv {
                    tree, sticky_frame, pixel_snap, inh_mods: &paint.inh_mods, inh_clips: &paint.inh_clips,
                    inh_cold: &paint.inh_cold, inh_scratch: &paint.inh_scratch, row_dy: &paint.row_dy,
                    motion, virtuals, plan, s, has_sticky, sticky_base_kept, shift_round,
                    row_dy_empty, no_virtual_growth, fast_clean_child_key,
                };
                let (o_new, full) = cold::child_key_scroll_err(&env, idx, pr, &mut ps.inh_base, &mut child_key_cache);
                (origin_cache.intern(o_new, &mut k.shift_origins), full)
            }
        };
        ps.origin_id = new_origin_id;
        k.shift[idx] = ps;
        sync_own_inh_handle_to_root(tree, &paint.inh_scratch, &mut k.shift, idx, cur_sib_root, parent_idx, ps.extra_flags, h);
        let parent_slot = parent_idx.map_or(super::super::NONE, |pr| pr as u32);
        k.recs[idx] = p.rebase_with_deltas(deltas, &k.prev_rec_extras, &mut k.rec_extras, parent_slot, new_inh, false);
        d += 1;
    }
}

/// Executes a scroll-translated subtree copy from `o..o+len` into `i..end`.
#[doc(hidden)] pub fn copy_shifted(rt: &mut RuntimeCore, i: usize, o: usize, end: usize, plan: ShiftPlan, glyph_count: &mut usize) {
    let (s, len) = (rt.env.scale, end - i);
    let dense = rt.paint.keep.or_init().subtrees_dense_preorder(i, o, len);
    let (r, bases) = rt.begin_kept_copy(o);
    let has_true_outline = (rt.paint.keep.or_init().prev_shift[o].extra_flags & HAS_TRUE_OUTLINE) != 0;
    if plan.mode == ShiftMode::Visible {
        copy_kept_visible(rt, r, bases, glyph_count, Some(&plan));
        if dense && has_true_outline {
            for j in i..end { let n = rt.tree.node(j); if n.text().is_some() { rt.text.keep_outline_moving(n.id.0); } }
            rt.paint.keep.or_insert().has_outlines = true;
        }
    }
    let mut last_idx = end.saturating_sub(1);
    if dense {
        rt.paint.copy_kept_drawn_scale(i, o, len);
        rt.paint.copy_kept_seen(i, o, len);
        let k = rt.paint.keep.or_insert();
        k.hi = k.hi.max(end);
    } else {
        let same_topo = rt.paint.keep.or_init().last_same_topo;
        let mark_outlines = plan.mode == ShiftMode::Visible && has_true_outline;
        let mut sub = crate::runtime::paint::helpers::SameBandSubtree::new(&rt.tree, i);
        let mut max_hi = rt.paint.keep.or_init().hi;
        while let Some(c) = sub.next(&rt.tree) {
            let oc = if same_topo { c } else { rt.paint.keep.or_init().old[c] as usize };
            if mark_outlines {
                let n = rt.tree.node(c);
                if n.text().is_some() { rt.text.keep_outline_moving(n.id.0); }
            }
            rt.paint.copy_kept_drawn_scale(c, oc, 1);
            rt.paint.copy_kept_seen(c, oc, 1);
            max_hi = max_hi.max(c + 1);
            last_idx = c;
        }
        let k = rt.paint.keep.or_insert();
        k.hi = max_hi;
        if mark_outlines { k.has_outlines = true; }
    }
    let root_parent = rt.tree.node(i).parent();
    let deltas = reclip::RebaseDeltas::new(r.inst_start, r.extra_starts(&rt.paint.keep.or_init().prev_rec_extras), bases, o, i);
    rebase_shifted_metadata(rt, i, o, len, root_parent, &plan, &deltas, false);
    if plan.mode == ShiftMode::Visible && plan.recompute_drawn_y {
        recompute_shifted_hit_y(rt, i, root_parent, bases, &plan, s, false);
    }
    if dense && super::super::bank::ENABLED && plan.origin_rebase_y == 0.0 && end > i {
        let k = rt.paint.keep.or_insert();
        if !k.swapped_from_bank && !k.has_lifted && k.bank.has_prev_guard() {
            k.bank.record_kept_span(i as u32, end as u32, o as u32, &rt.tree);
        }
    }
    if len > 0 && rt.paint.keep.or_init().cycles.has_open_cycle() {
        rt.paint.keep.or_insert().cycles.observe_node(last_idx, false);
    }
    rt.finish_kept_copy(i, o, len, r.inst_start, bases[0], (dense && plan.mode == ShiftMode::Visible).then_some([plan.ddx_px, plan.ddy_px]));
}

/// Recomputes vertical bounds of copied hit entries directly from `Scene` when
/// `plan.recompute_drawn_y` is active so chained fractional scroll shifts never drift.
#[doc(hidden)] pub fn recompute_shifted_hit_y(
    rt: &mut RuntimeCore,
    i: usize,
    root_parent: Option<usize>,
    bases: KeepBases,
    plan: &ShiftPlan,
    s: f32,
    multi_sib: bool,
) {
    let (tree, paint, scene) = (&rt.tree, &rt.paint, &rt.scene);
    let has_scale_hover = tree.has_hover_scale || tree.has_group_scale;
    let node_y = |id: NodeId, for_hit: bool| -> Option<[f32; 2]> {
        let idx = tree.slot_of_id(id)?;
        let (n, h) = (tree.node(idx), paint.inh_scratch[idx]);
        let group_hidden = paint.inh_cold_of(&h).group_hidden;
        if group_hidden && (h.opacity.is_nan() || h.opacity > 0.001) { return None; }
        if for_hit
            && (has_scale_hover || n.text().is_some_and(|t| !t.cold.links.is_empty())
                || n.has_press_scale() || n.handlers.get().is_some_and(|hd| hd.press_offset.is_some()))
        {
            return None;
        }
        let [mut y0, mut y1] = presented_y_edges(scene_access::SceneReadCtx::new(tree, &rt.commit.layout, scene), n, tree.geom(&rt.commit.layout).h(n), h.dy, paint.row_h_at(idx), h.snap_off(), s)?;
        if group_hidden {
            let gr = match n.parent() {
                Some(p) if idx == i || (multi_sib && Some(p) == root_parent) => plan.outer_group_rect,
                Some(p) => paint.inh_cold_of(&paint.inh_scratch[p]).group_rect,
                None => inh::DEFAULT_GROUP_RECT,
            };
            (y0, y1) = (y0.max(gr[1]), y1.min(gr[3]));
        }
        if for_hit {
            (y0, y1) = ((y0 * s) / s, (y1 * s) / s);
            if let Some(slop) = n.handlers.get().and_then(|h| h.rare_get()).map(|r| r.hit_slop).filter(|&e| e != [0.0; 4]) {
                (y0, y1) = (y0 - slop[0], y1 + slop[2]);
            }
        }
        if let Some(p) = n.parent() {
            let c = if idx == i || (multi_sib && Some(p) == root_parent) { plan.outer_clip } else { paint.inh_clip_of(&paint.inh_scratch[p]) };
            (y0, y1) = (y0.max(c[1] / s), y1.min(c[3] / s));
        }
        Some([y0, y1])
    };
    for (id, rect) in &mut rt.hit.hits[bases[1]..] { if let Some([y0, y1]) = node_y(*id, true) { (rect[1], rect[3]) = (y0, y1); } }
    rt.hit.sync_recorded_packed_hit_rects_from(bases[1]);
    for (id, rect) in &mut rt.hit.wheel_hits[bases[2]..] { if let Some([y0, y1]) = node_y(*id, false) { (rect[1], rect[3]) = (y0, y1); } }
    for (id, rect, _, span) in &mut rt.hit.help_hits[bases[4]..] {
        if span.is_none() && let Some([y0, y1]) = node_y(*id, false) { (rect[1], rect[3]) = (y0, y1); }
    }
    for (id, rect, _) in &mut rt.hit.drop_hits[bases[5]..] { if let Some([y0, y1]) = node_y(*id, false) { (rect[1], rect[3]) = (y0, y1); } }
}

/// Advances a descendant's inherited vertical `(dy, scroll_dy_err)` and
/// `(rigid[1], scroll_rigid_err)` across a scroll shift, matching `build()` bit-for-bit.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn shift_scroll_y(
    h: &mut Inh,
    scroll_dy_err: &mut f64,
    scroll_rigid_err: &mut f64,
    plan: &ShiftPlan,
    s: f32,
    pow2: bool,
) {
    if plan.has_scroll_err {
        let total_dy64 = plan.ddy64 + f64::from(plan.origin_rebase_y);
        if f32_same(h.dy, plan.old_dy) && f64_same(*scroll_dy_err, plan.old_scroll_dy_err) {
            (h.dy, *scroll_dy_err) = (plan.new_dy, plan.new_scroll_dy_err);
        } else if total_dy64 != 0.0 {
            inh::add_f64_err(&mut h.dy, scroll_dy_err, total_dy64);
        }
        if f32_same(h.rigid[1], plan.old_rigid_y) && f64_same(*scroll_rigid_err, plan.old_scroll_rigid_err) {
            (h.rigid[1], *scroll_rigid_err) = (plan.new_rigid_y, plan.new_scroll_rigid_err);
        } else if total_dy64 != 0.0 {
            inh::add_f64_err(&mut h.rigid[1], scroll_rigid_err, total_dy64);
        }
    } else {
        h.dy = shift_offset(h.dy, plan.ddy, s, pow2);
        h.rigid[1] = shift_offset(h.rigid[1], plan.ddy, s, pow2);
    }
}

#[inline(always)]
fn presented_y_edges(sctx: scene_access::SceneReadCtx<'_>, n: &Node, local_h: f32, dy: f32, row_h: f32, snap_off: bool, s: f32) -> Option<[f32; 2]> {
    let rect = if snap_off { scene_access::exact_rect(sctx, n.id).or_else(|| scene_access::presented(sctx, n.id).map(|p| p.rect))? } else { scene_access::presented(sctx, n.id)?.rect };
    let mut raw_edges = rect.edges();
    raw_edges[1] += dy;
    raw_edges[3] += dy;
    if row_h >= 0.0 { raw_edges[3] = raw_edges[1] + row_h; }
    let size_frac = crate::runtime::paint::build::pose::size_frac(sctx.scene, n);
    if size_frac[1].is_some() { raw_edges = crate::runtime::paint::build::pose::apply_size_frac(raw_edges, n.vis.origin, size_frac); }
    if !snap_off {
        let target = grid(local_h * size_frac[1].unwrap_or(1.0), s);
        if ((raw_edges[3] - raw_edges[1]) - target).abs() * s < 1.0 / 32.0 { raw_edges[3] = raw_edges[1] + target; }
    }
    Some([raw_edges[1], raw_edges[3]])
}

#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn shift_drawn(
    old: [f32; 4],
    h: &Inh,
    plan: &ShiftPlan,
    s: f32,
    pow2: bool,
    (sctx, n, local_h, row_h): (scene_access::SceneReadCtx<'_>, &Node, f32, f32),
) -> [f32; 4] {
    if h.snap_off() {
        if let Some(exact) = scene_access::exact_rect(sctx, n.id) {
            let mut raw = exact.edges();
            (raw[0], raw[2], raw[1], raw[3]) = (raw[0] + h.dx, raw[2] + h.dx, raw[1] + h.dy, raw[3] + h.dy);
            if row_h >= 0.0 { raw[3] = raw[1] + row_h; }
            let r_exact = raw.map(|v| v * s);
            let sr = [r_exact[0], r_exact[1], r_exact[2].max(r_exact[0]), r_exact[3].max(r_exact[1])];
            return [sr[0] / s, sr[1] / s, (sr[2] - sr[0]) / s, (sr[3] - sr[1]) / s];
        }
        return [if plan.ddx == 0.0 { old[0] } else { old[0] + plan.ddx }, if plan.ddy == 0.0 { old[1] } else { old[1] + plan.ddy }, old[2], old[3]];
    }
    let nx = if plan.ddx == 0.0 { old[0] } else if pow2 { old[0] + plan.ddx } else { grid(old[0] + plan.ddx, s) };
    if plan.recompute_drawn_y && let Some([e1, e3]) = presented_y_edges(sctx, n, local_h, h.dy, row_h, false, s) {
        let y0 = grid(e1, s) * s;
        let y1 = (grid(e3, s) * s).max(y0);
        return [nx, y0 / s, old[2], (y1 - y0) / s];
    }
    let ny = if plan.ddy == 0.0 { old[1] } else if pow2 { old[1] + plan.ddy } else { grid(old[1] + plan.ddy, s) };
    [nx, ny, old[2], old[3]]
}

#[inline(always)]
#[doc(hidden)] pub fn shift_hit(rect: [f32; 4], plan: &ShiftPlan) -> [f32; 4] {
    [rect[0] + plan.ddx, rect[1] + plan.ddy, rect[2] + plan.ddx, rect[3] + plan.ddy]
}
