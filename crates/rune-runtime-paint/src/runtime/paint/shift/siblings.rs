//! Contiguous shifted-sibling coalescing for `PaintKeep`: greedily merges adjacent clean siblings
//! (`ShiftMode::Offscreen` or unclipped `ShiftMode::Visible`) sharing an identical scroll shift
//! into one bulk slice copy + one fused metadata rebase pass.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

#[inline(always)]
fn shift_rect(rect: [f32; 4], d: [f32; 2]) -> [f32; 4] {
    [rect[0] + d[0], rect[1] + d[1], rect[2] + d[0], rect[3] + d[1]]
}

#[inline(always)]
fn cold_or_default(inh_cold: &[InhCold], idx: u32) -> Option<&InhCold> {
    if idx == 0 {
        Some(&InhCold::DEFAULT)
    } else {
        inh_cold.get(idx as usize - 1)
    }
}

/// True when two siblings' recorded outgoing `InhCold` entries agree bit-for-bit on every field
/// read by `shift::plan`, `copy_shifted_or_siblings`, or `replay::rebase_shifted_metadata` across
/// a coalesced sibling run. Per-row fields such as `group_rect` (`.hover(...)` / `.hover_group()`)
/// and rigid-local `snap_parent` may differ because `replay` shifts or preserves each node's own
/// `old_cold` entry independently.
#[inline(always)]
#[doc(hidden)] pub fn shift_cold_compatible(a: &InhCold, b: &InhCold) -> bool {
    a.snap_layer == b.snap_layer
        && a.snap_shift_int == b.snap_shift_int
        && a.rigid_gliding == b.rigid_gliding
        && a.in_scroll == b.in_scroll
        && a.group_hidden == b.group_hidden
        && a.target_opacity_hidden == b.target_opacity_hidden
        && a.first_fade.to_bits() == b.first_fade.to_bits()
        && a.snap_phase.to_bits() == b.snap_phase.to_bits()
        && a.snap_phase_err.to_bits() == b.snap_phase_err.to_bits()
        && a.snap_phase_exact.to_bits() == b.snap_phase_exact.to_bits()
        && a.scroll_dy_err.to_bits() == b.scroll_dy_err.to_bits()
        && a.scroll_rigid_err.to_bits() == b.scroll_rigid_err.to_bits()
        && a.rigid_corr[0].to_bits() == b.rigid_corr[0].to_bits()
        && a.rigid_corr[1].to_bits() == b.rigid_corr[1].to_bits()
        && contain::opt_f32_bits_eq(a.growth_bottom, b.growth_bottom)
        && a.fade.map(f32::to_bits) == b.fade.map(f32::to_bits)
        && a.paint_fade.map(f32::to_bits) == b.paint_fade.map(f32::to_bits)
        && a.fade_origin.map(f32::to_bits) == b.fade_origin.map(f32::to_bits)
        && a.paint_fade_origin.map(f32::to_bits) == b.paint_fade_origin.map(f32::to_bits)
        && a.snap_steady.map(f32::to_bits) == b.snap_steady.map(f32::to_bits)
        && a.snap_contain.map(f32::to_bits) == b.snap_contain.map(f32::to_bits)
}

/// Resolves 1-based `Inh::cold` indices (`0` = [`InhCold::DEFAULT`]) against `inh_cold` and checks
/// [`shift_cold_compatible`], failing closed on out-of-bounds indices.
#[inline(always)]
#[doc(hidden)] pub fn shift_cold_indices_compatible(inh_cold: &[InhCold], first: u32, next: u32) -> bool {
    let (Some(a), Some(b)) = (cold_or_default(inh_cold, first), cold_or_default(inh_cold, next)) else {
        return false;
    };
    shift_cold_compatible(a, b)
}

/// Copies scroll-shifted subtree `i..first_end` (from `o`), greedily coalescing immediately
/// following contiguous clean siblings under the same parent when safe, or delegating to
/// [`copy_shifted`] otherwise. Returns one past the last copied node index.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn copy_shifted_or_siblings(
    rt: &mut RuntimeCore,
    i: usize,
    o: usize,
    first_end: usize,
    plan: ShiftPlan,
    pinh: &Inh,
    pcold_buf: Option<&InhCold>,
    glyph_count: &mut usize,
    tree_order: bool,
) -> usize {
    let (k, has_sticky, node_i) = (rt.paint.keep.or_init(), rt.tree.has_sticky, rt.tree.node(i));
    let r0 = k.prev[o];
    let slot = r0.capture_slot();
    let order_pos = k.cur_paint_index;
    if (tree_order
        && (!k.last_same_topo
            || !k.same_layer_order
            || rt.paint.layer_paint_order.len() != rt.tree.live_len()
            || rt.paint.layer_paint_order.get(order_pos).copied() != Some(i as u32)))
        || !rt.tree.topo_is_synced()
        || !k.subtrees_dense_preorder(i, o, first_end - i)
        || plan.edge_clipped
        || plan.contain != 0
        || plan.contain_x_shifted
        || plan.snap_layer != 0
        || (r0.range_mask & (RANGE_HELP | RANGE_DROP)) != 0
        || (plan.flags & HAS_OUTLINE_GLYPH) != 0
        || k.in_lifted
        || (k.scan_flags[i] & SCAN_LIFTED_EXCL) != 0
        || k.has_prev_dot_cycle_in_subtree(o)
        || k.cycles.has_open_cycle()
        || k.cycles.open.is_some()
        || !rt.motion.flying.is_empty()
        || rt.paint.paint_rank.is_some()
        || rt.paint.fast.get().is_some_and(|fast| fast.snapshot.is_some())
        || slot != 0
        || node_i.sticky.is_some()
        || node_i.scroll.is_some()
        || (has_sticky && (rt.scroll.sticky_frame.is_ancestor(i) || k.sticky_frame.raw_idx(o) == u16::MAX))
        || rt.paint.row_dy_at(i) != 0.0
        || rt.paint.row_dy_exact_at(i) != 0.0
        || rt.paint.row_phase_pt_at(i) != 0.0
    {
        copy_shifted(rt, i, o, first_end, plan, glyph_count);
        return first_end;
    }
    let Some(parent) = node_i.parent().filter(|&p| rt.tree.node(p).text().is_none()) else {
        copy_shifted(rt, i, o, first_end, plan, glyph_count);
        return first_end;
    };
    let n = rt.tree.slot_cap();
    let first_present = rt.tree.is_present(i);
    let allow_jump = !tree_order && first_present;
    let Some(second) = rt.tree.next_sibling(i) else {
        copy_shifted(rt, i, o, first_end, plan, glyph_count);
        return first_end;
    };
    if second >= n
        || (!allow_jump && second != first_end)
        || !rt.tree.is_alive(second)
        || rt.tree.is_present(second) != first_present
        || rt.tree.node(second).parent() != Some(parent)
        || (tree_order
            && rt.paint.layer_paint_order.get(order_pos + (first_end - i)).copied()
                != Some(second as u32))
    {
        copy_shifted(rt, i, o, first_end, plan, glyph_count);
        return first_end;
    }
    let parent_inh = rt.paint.inh_scratch[parent];
    if parent_inh.cold != 0 && rt.paint.inh_cold_of(&parent_inh).first_fade < 1.0 {
        copy_shifted(rt, i, o, first_end, plan, glyph_count);
        return first_end;
    }
    let s = rt.env.scale;
    let first_sub_err = rt.virtual_child_sub_err(i);
    let is_int_shift = plan.shift_x == plan.shift_x.trunc() && plan.shift_y == plan.shift_y.trunc();
    let (
        first_origin_bits,
        first_old_h,
        first_sticky,
        block_atlas_glide,
        prev_vp,
        cur_vp,
        vp_edges,
        old_fade_origin,
        old_paint_fade_origin,
        old_growth_bottom,
        check_edges,
        group_rect_rigid,
        mut merged_ranges,
        inst_lo,
        mut inst_hi,
        mut total_glyphs,
    ) = {
        let pcold = pcold_buf.unwrap_or_else(|| rt.paint.inh_cold_of(pinh));
        let k = rt.paint.keep.or_init();
        let first_origin_bits = k.prev_origin_of(k.prev_shift[o]).map(f32::to_bits);
        let first_old_h = k.inh[o];
        let first_sticky = if has_sticky { k.sticky_frame.raw_idx(o) } else { 0 };
        let next_gliding = pcold.rigid_gliding[0] || pcold.rigid_gliding[1];
        let next_subpx = if next_gliding {
            let new_rx = pixel_snap::quantize_px(pinh.rigid[0] * s);
            let new_ry = inh::quantize_rigid_y(pinh.rigid[1], pcold.scroll_rigid_err, pcold.snap_phase, pcold.snap_phase_err, s);
            let new_eff_x = if pcold.rigid_gliding[0] { new_rx + pcold.rigid_corr[0] } else { (new_rx + 0.5).floor() };
            let new_eff_y = if pcold.rigid_gliding[1] { new_ry + pcold.rigid_corr[1] } else { (new_ry + 0.5).floor() };
            (new_eff_x - new_eff_x.round()).abs() >= 1.0 / 256.0
                || (new_eff_y - new_eff_y.round()).abs() >= 1.0 / 256.0
        } else {
            false
        };
        let block_atlas_glide = next_gliding && next_subpx && rt.text.draws_outline_glides();
        let (prev_vp, cur_vp) = if rt.paint.spatial.cur_sid() != 0 { let c = rt.paint.spatial.active_cull_vp(k.vp); (c, c) } else { (k.prev_vp, k.vp) };
        let vp_edges = super::super::reclip::changed_edges(prev_vp, cur_vp, prev_vp, cur_vp);
        let clip_edges = super::super::reclip::changed_edges(plan.old_outer_clip, plan.outer_clip, plan.old_outer_paint_clip, plan.outer_paint_clip);
        let (old_group_rect, old_fade_origin, old_paint_fade_origin, old_growth_bottom) = match k.inh.get(k.old[parent] as usize) {
            Some(&ph) => {
                let oc = ph.cold.checked_sub(1).map_or(&InhCold::DEFAULT, |c| &k.inh_cold[c as usize]);
                (oc.group_rect, oc.fade_origin, oc.paint_fade_origin, oc.growth_bottom)
            }
            None => (inh::DEFAULT_GROUP_RECT, NO_CLIP, NO_CLIP, None),
        };
        let fade_edges = super::super::reclip::fade_origin_changed_edges(old_fade_origin, pcold.fade_origin, old_paint_fade_origin, pcold.paint_fade_origin);
        let check_edges = clip_edges | fade_edges | vp_edges;
        let group_rect_rigid = pcold.group_rect == [
            old_group_rect[0] + plan.ddx,
            old_group_rect[1] + plan.ddy,
            old_group_rect[2] + plan.ddx,
            old_group_rect[3] + plan.ddy,
        ];
        let mut merged_ranges = [[0u32; 2]; 7];
        let mut rem0 = r0.range_mask & RANGE_STD_MASK;
        while rem0 != 0 {
            let idx = rem0.trailing_zeros() as usize;
            merged_ranges[idx] = r0.range(&k.prev_rec_extras, 1u8 << idx);
            rem0 &= rem0 - 1;
        }
        let r0_inst = r0.inst(&k.prev_rec_extras);
        let total_glyphs = r0.glyphs(&k.prev_rec_extras) as usize;
        (
            first_origin_bits, first_old_h, first_sticky, block_atlas_glide, prev_vp, cur_vp,
            vp_edges, old_fade_origin, old_paint_fade_origin, old_growth_bottom, check_edges,
            group_rect_rigid, merged_ranges, r0_inst[0], r0_inst[1], total_glyphs,
        )
    };
    let mut has_marker = r0.has_marker();
    let mut merged_flags = plan.flags;
    let mut runs: rune_core::SmallVec<(usize, usize, usize), 8> = rune_core::SmallVec::new();
    runs.push((i, o, first_end - i));
    let mut total_len = first_end - i;
    let mut last_sib = i;
    let mut sib_count = 1usize;

    'scan: while let Some(next) = rt.tree.next_sibling(last_sib) {
        if total_len >= n
            || next >= n
            || !rt.tree.is_alive(next)
            || rt.tree.is_present(next) != first_present
        {
            break;
        }
        let k = rt.paint.keep.or_init();
        let next_o_raw = k.old.get(next).copied().unwrap_or(super::super::NONE);
        if next_o_raw == super::super::NONE {
            break;
        }
        let next_o = next_o_raw as usize;
        if !allow_jump {
            let &(li, lo, ll) = runs.as_slice().last().unwrap();
            if next != li + ll || next_o != lo + ll {
                break;
            }
        }
        let node_next = rt.tree.node(next);
        if node_next.parent() != Some(parent)
            || node_next.hidden()
            || node_next.vis_flags.raise()
            || node_next.above.is_some()
            || node_next.material.is_some()
            || node_next.vis.has_surface()
            || node_next.virtual_list()
            || node_next.scroll.is_some()
            || node_next.sticky.is_some()
            || (has_sticky && rt.scroll.sticky_frame.is_ancestor(next))
            || rt.paint.row_dy_at(next) != 0.0
            || rt.paint.row_dy_exact_at(next) != 0.0
            || rt.paint.row_phase_pt_at(next) != 0.0
            || crate::runtime::commit::inline::is_elided_inline_child_tree(&rt.tree, rt.tree.geom(&rt.commit.layout), next)
            || !f64_same(rt.virtual_child_sub_err(next), first_sub_err)
            || (k.scan_flags[next] & (SCAN_CLEAN | SCAN_KEEP | SCAN_LIFTED_EXCL)) != (SCAN_CLEAN | SCAN_KEEP)
            || (tree_order && rt.paint.layer_paint_order.get(order_pos + total_len).copied() != Some(next as u32))
            || next_o >= k.prev.len() || !rt.paint.spatial.can_reuse_keep_node(next, next_o)
        {
            break;
        }
        let (r_next, sr_next) = (k.prev[next_o], k.prev_shift[next_o]);
        let next_len = k.subtree_len[next] as usize;
        let next_end = next + next_len;
        let r_next_inst = r_next.inst(&k.prev_rec_extras);
        if !r_next.keep()
            || r_next.capture_slot() != slot
            || (has_sticky && k.sticky_frame.raw_idx(next_o) != first_sticky)
            || r_next.inh == plan.inh_full
            || (r_next.range_mask & (RANGE_HELP | RANGE_DROP | RANGE_IMAGES)) != 0
            || next_len == 0
            || next_end > n
            || !k.subtrees_dense_preorder(next, next_o, next_len)
            || r_next.subtree_len as usize != next_len
            || k.has_prev_dot_cycle_in_subtree(next_o)
            || r_next_inst[0] != inst_hi
            || (sr_next.inh_base ^ plan.growth_bottom_base_xor) != plan.inh_base
            || (plan.growth_bottom_changed && rt.paint.row_mask_at(next) >= 0.0)
            || ((old_growth_bottom.is_some() || plan.outer_growth_bottom.is_some())
                && !contain::growth_bottom_bounds_ok(sr_next, old_growth_bottom, plan.outer_growth_bottom, plan.ddy_px, plan.shift_y))
            || sr_next.contain != 0
            || (sr_next.flags & HAS_OUTLINE_GLYPH) != 0
            || k.prev_origin_of(sr_next).map(f32::to_bits) != first_origin_bits
        {
            break;
        }
        let next_old_h = k.inh[next_o];
        if !f32_same(next_old_h.dy, first_old_h.dy)
            || !f32_same(next_old_h.rigid[1], first_old_h.rigid[1])
            || (plan.eff_opacity_base_xor != 0
                && ((sr_next.extra_flags & HAS_EFF_OPACITY_SENSITIVE) != 0
                    || (sr_next.flags & INNER_GROUP_HIDDEN) != 0
                    || next_old_h.opacity.to_bits() != first_old_h.opacity.to_bits()
                    || next_old_h.mod_id != first_old_h.mod_id))
            || (next_old_h.cold != first_old_h.cold
                && !shift_cold_indices_compatible(&k.inh_cold, first_old_h.cold, next_old_h.cold))
            || (plan.has_scroll_err && (sr_next.flags & HAS_NON_UNIFORM_SCROLL_CHILD) != 0)
            || (!is_int_shift
                && ((sr_next.flags & (HAS_ATLAS_GLYPH | HAS_UNBOXED_SHAPE)) != 0
                    || (sr_next.extra_flags & (HAS_CLIPPED_SHADOW | HAS_SUB_HALF_PX)) != 0))
            || ((sr_next.extra_flags & HAS_SUB_HALF_PX) != 0
                && (plan.shift_x != plan.ddx_px || plan.shift_y != plan.ddy_px))
            || (block_atlas_glide && (sr_next.flags & HAS_ATLAS_GLYPH) != 0)
            || rt.scene_presented_at(next, node_next.id).is_none()
        {
            break;
        }
        for (axis, d, dpx) in [(1usize, plan.ddy, plan.ddy_px), (0, plan.ddx, plan.ddx_px)] {
            if d != 0.0
                && !((sr_next.cull[axis] > 0.0 && sr_next.cull[axis] + dpx > 0.0)
                    || (sr_next.cull[axis + 2] < 0.0 && sr_next.cull[axis + 2] + dpx < 0.0))
            {
                break 'scan;
            }
        }
        if (sr_next.flags & HAS_LAYER) != 0 {
            let pcold = pcold_buf.unwrap_or_else(|| rt.paint.inh_cold_of(pinh));
            if layers::rounded_layer_keeps_outer_mask(sr_next.flags, pcold.rounded, plan.outer_paint_clip) {
                break;
            }
        }
        if plan.mode == ShiftMode::Offscreen {
            let pcold = pcold_buf.unwrap_or_else(|| rt.paint.inh_cold_of(pinh));
            if (sr_next.flags & ANY_SEEN) != 0
                || (!group_rect_rigid && (sr_next.flags & INNER_GROUP_HIDDEN) != 0)
                || layers::offscreen_inner_clip_hits_rounded(sr_next, pcold.rounded, plan.old_outer_paint_clip, plan.outer_paint_clip, plan.ddx_px, plan.ddy_px)
                || !offscreen_still_hidden(
                    rt, next, r_next, sr_next, plan.outer_paint_clip, cur_vp, vp_edges, plan.fade_origin_changed, plan.ddx_px, plan.ddy_px,
                )
            {
                break;
            }
        } else {
            let pcold = pcold_buf.unwrap_or_else(|| rt.paint.inh_cold_of(pinh));
            let no_inner_clip_or_layer = (sr_next.flags & (INNER_CLIP | HAS_LAYER)) == 0;
            if (sr_next.flags & ANY_SEEN) == 0
                || (sr_next.flags & SHIFT_VIS) == 0
                || (plan.recompute_drawn_y && (sr_next.flags & HAS_UNBOXED_SHAPE) != 0)
                || ((sr_next.flags & INNER_ROUND) != 0 && (sr_next.flags & HAS_TEXT_FADE) != 0)
                || (!group_rect_rigid && (pcold.group_hidden || (sr_next.flags & INNER_GROUP_HIDDEN) != 0))
                || ((plan.clip_changed || plan.fade_origin_changed)
                    && (super::super::reclip::blocked_by_mask_or_fade(
                        pcold,
                        (plan.old_outer_clip, plan.outer_clip),
                        (plan.old_outer_paint_clip, plan.outer_paint_clip),
                        (old_fade_origin, old_paint_fade_origin),
                        no_inner_clip_or_layer,
                    ) || (plan.clip_changed && (sr_next.flags & (HAS_LAYER | INNER_ROUND)) != 0 && layers::has_open_edge(plan.old_outer_paint_clip))))
                || ((sr_next.flags & INNER_CLIP) != 0
                    && ((pcold.rounded.is_some() && plan.clip_changed)
                        || ((sr_next.flags & CLIP_HIT) != 0 && (plan.shift_x != plan.ddx_px || plan.shift_y != plan.ddy_px))))
                || !contain::visible_safe_bounds(
                    sr_next,
                    pcold,
                    pcold.rounded,
                    (prev_vp, cur_vp),
                    (plan.old_outer_clip, plan.old_outer_paint_clip),
                    (plan.outer_clip, plan.outer_paint_clip),
                    (old_fade_origin, old_paint_fade_origin),
                    (plan.clip_changed, plan.fade_origin_changed, check_edges),
                    (plan.ddx, plan.ddy, plan.ddx_px, plan.ddy_px, plan.shift_x, plan.shift_y),
                )
            {
                break;
            }
        }
        let (mut cand, mut rem, mut contiguous) = (merged_ranges, r_next.range_mask & RANGE_STD_MASK, true);
        while rem != 0 {
            let idx = rem.trailing_zeros() as usize;
            let pair = r_next.range(&k.prev_rec_extras, 1u8 << idx);
            if pair[1] > pair[0] {
                if cand[idx][1] == 0 {
                    cand[idx] = pair;
                } else if cand[idx][1] == pair[0] {
                    cand[idx][1] = pair[1];
                } else {
                    contiguous = false;
                    break;
                }
            }
            rem &= rem - 1;
        }
        if !contiguous {
            break;
        }
        let next_glyphs = r_next.glyphs(&k.prev_rec_extras) as usize;
        merged_ranges = cand;
        inst_hi = r_next_inst[1];
        total_glyphs += next_glyphs;
        has_marker |= r_next.has_marker();
        merged_flags |= sr_next.flags;
        let span_len = next_end - next;
        if let Some(last) = runs.last_mut()
            && last.0 + last.2 == next
            && last.1 + last.2 == next_o
        {
            last.2 += span_len;
        } else {
            runs.push((next, next_o, span_len));
        }
        total_len += span_len;
        last_sib = next;
        sib_count += 1;
    }

    if sib_count == 1 {
        copy_shifted(rt, i, o, first_end, plan, glyph_count);
        return first_end;
    }

    let len = total_len;
    let mut merged_plan = plan;
    merged_plan.flags = merged_flags;
    let (_, bases) = rt.begin_kept_copy(o);
    if merged_plan.mode == ShiftMode::Visible {
        let (ilo, ihi) = (inst_lo as usize, inst_hi as usize);
        let d_pt = [merged_plan.ddx, merged_plan.ddy];
        let mut found_marker = false;
        debug_assert_eq!(slot, 0);
        {
            let k = rt.paint.keep.or_init();
            rt.instances.extend_from_slice(&k.instances[ilo..ihi]);
            if merged_plan.shift_x != 0.0 || merged_plan.shift_y != 0.0 || merged_plan.clip_changed {
                layers::shift_instances(&mut rt.instances[bases[0]..], &merged_plan);
            }
            if rt.track_marks {
                rt.marks.resize(bases[0], 0);
                let mhi = ihi.min(k.marks.len());
                if ilo < mhi {
                    let copied = &k.marks[ilo..mhi];
                    found_marker = k.has_marks && !rt.paint.has_compositor_markers && copied.iter().any(|&m| m != 0);
                    rt.marks.extend_from_slice(copied);
                }
            }
            let [hlo, hhi] = merged_ranges[0];
            if hhi > hlo {
                let range = hlo as usize..hhi as usize;
                rt.hit.hits.extend(k.hits[range.clone()].iter().map(|&(id, rect)| (id, shift_rect(rect, d_pt))));
                rt.hit.copy_kept_packed_hits(range, k.hits.len(), bases[1], rt.tree.nodes_gen(), rt.commit.commit_gen(), Some(d_pt));
            }
            let [wlo, whi] = merged_ranges[1];
            if whi > wlo {
                rt.hit.wheel_hits.extend(k.wheel[wlo as usize..whi as usize].iter().map(|&(id, rect)| (id, shift_rect(rect, d_pt))));
            }
            let [olo, ohi] = merged_ranges[2];
            if ohi > olo {
                rt.hit.overlay_hits.extend(k.overlay[olo as usize..ohi as usize].iter().map(|&rect| shift_rect(rect, d_pt)));
            }
        }
        rt.hit.record_spatial_since(bases[1], bases[2], bases[3], bases[4], bases[5], rt.paint.spatial.cur_sid());
        if found_marker || has_marker {
            rt.paint.has_compositor_markers = true;
        }
        let [plo, phi] = merged_ranges[5];
        if phi > plo {
            let pages = plo as usize..phi as usize;
            let k = rt.paint.keep.or_insert();
            k.pages.extend_from_slice(&k.prev_pages[pages.clone()]);
            for &(page, texels) in &k.prev_pages[pages] {
                rt.text.touch_quad(page, texels);
            }
        }
        let [img_lo, img_hi] = merged_ranges[6];
        if img_hi > img_lo {
            let k = rt.paint.keep.or_insert();
            k.images.extend_from_slice(&k.prev_images[img_lo as usize..img_hi as usize]);
        }
        *glyph_count += total_glyphs;
    }

    let root_starts = merged_ranges.map(|r| r[0]);
    for &(ri, ro, rlen) in runs.as_slice() {
        rt.paint.copy_kept_drawn_scale(ri, ro, rlen);
        rt.paint.copy_kept_seen(ri, ro, rlen);
        let deltas = reclip::RebaseDeltas::new(inst_lo, root_starts, bases, ro, ri);
        replay::rebase_shifted_metadata(rt, ri, ro, rlen, Some(parent), &merged_plan, &deltas, true);
    }
    if merged_plan.mode == ShiftMode::Visible && merged_plan.recompute_drawn_y {
        replay::recompute_shifted_hit_y(rt, i, Some(parent), bases, &merged_plan, s, true);
    }

    let k = rt.paint.keep.or_insert();
    let mut sib = i;
    for _ in 0..sib_count {
        let closed = k.recs[sib];
        if !closed.keep() { k.recs[parent].set_keep(false); }
        if !closed.layout_vis() { k.recs[parent].set_layout_vis(false); }
        if closed.has_marker() { k.recs[parent].set_has_marker(true); }
        fold_into_parent_in(&rt.tree, &mut k.shift, closed, sib, parent);
        let Some(next_s) = rt.tree.next_sibling(sib) else { break };
        sib = next_s;
    }
    for &(ri, _, rlen) in runs.as_slice() {
        k.hi = k.hi.max(ri + rlen);
    }
    if runs.len() == 1
        && super::super::bank::ENABLED
        && !k.swapped_from_bank
        && !k.has_lifted
        && k.bank.has_prev_guard()
        && len > 0
        && merged_plan.origin_rebase_y == 0.0
    {
        k.bank.record_kept_span(i as u32, (i + len) as u32, o as u32, &rt.tree);
    }
    k.kept += len;
    #[cfg(any(test, feature = "test-helpers"))]
    note_shifted_sibling_bulk_copy(sib_count);
    i + len
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! {
    static SHIFTED_SIBLING_BULK_COPIES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static SHIFTED_SIBLING_ABSORBED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "test-helpers"))]
fn note_shifted_sibling_bulk_copy(siblings: usize) {
    SHIFTED_SIBLING_BULK_COPIES.with(|c| c.set(c.get().saturating_add(1)));
    SHIFTED_SIBLING_ABSORBED.with(|c| c.set(c.get().saturating_add(siblings)));
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn reset_shifted_sibling_bulk_copy_stats() {
    SHIFTED_SIBLING_BULK_COPIES.with(|c| c.set(0));
    SHIFTED_SIBLING_ABSORBED.with(|c| c.set(0));
}

#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn shifted_sibling_bulk_copy_stats() -> (usize, usize) {
    (
        SHIFTED_SIBLING_BULK_COPIES.with(std::cell::Cell::get),
        SHIFTED_SIBLING_ABSORBED.with(std::cell::Cell::get),
    )
}
