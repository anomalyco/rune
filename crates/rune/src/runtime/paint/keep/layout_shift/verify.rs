//! Debug-only parity verifier for 2D rigid layout-translation `PaintKeep` reuse.

use super::*;

pub(in crate::runtime::paint::keep) fn check_layout_shifted(rt: &mut RuntimeCore, r: usize, o: usize, plan: LayoutShiftPlan) {
    let (s, k, pow2, sp) = (rt.env.scale, &rt.paint.keep, shift::is_pow2_scale(rt.env.scale), plan.sp);
    let (now, was, len) = (k.recs[r], k.prev[o], k.end[r] as usize - r);
    let mut differ = Vec::new();
    if sp.mode == shift::ShiftMode::Offscreen {
        for (rg, name) in [(now.inst(&k.rec_extras), "instances"), (now.hits(&k.rec_extras), "hits"), (now.wheel(&k.rec_extras), "wheel hits"),
            (now.overlay(&k.rec_extras), "overlay hits"), (now.help(&k.rec_extras), "help hits"), (now.drop_hits(&k.rec_extras), "drop hits")]
        { if rg[0] != rg[1] { differ.push(name); } }
    } else {
        if !rt.instances_match_layout_shift(o, len, now, was, &sp, plan.outline_x_rebase) { differ.push("instances"); }
        rt.check_layout_shifted_hits(r, now, was, [sp.ddx, sp.ddy], sp.outer_clip, s, pow2, &mut differ);
    }
    if (0..len).any(|d| {
        let od = k.drawn[o + d];
        let exp = if let Some(sw) = plan.slack_text {
            [od[0], od[1], sw.new_drawn_w, od[3]]
        } else {
            [expected_drawn_coord(od[0], sp.ddx, s, pow2), expected_drawn_coord(od[1], sp.ddy, s, pow2), od[2], od[3]]
        };
        rt.paint.drawn[r + d].map(f32::to_bits) != exp.map(f32::to_bits)
    })
        || !rt.paint.kept_drawn_scale_eq(r, o, len) || !rt.paint.kept_seen_eq(r, o, len) { differ.push("drawn rects"); }
    if let Some(sw) = plan.slack_text {
        let act_sr = k.shift[r];
        if act_sr.bounds.map(f32::to_bits) != sw.new_bounds.map(f32::to_bits)
            || act_sr.cull.map(f32::to_bits) != sw.new_cull.map(f32::to_bits)
            || act_sr.flags != sp.flags
            || act_sr.contain != sp.contain
            || !now.layout_vis()
        {
            differ.push("shift bounds");
        }
    }
    if rt.tree.has_sticky && (0..len).any(|d| {
        let (a, sf) = (rt.scroll.sticky_frame[r + d], k.sticky_frame[o + d]);
        let b = [sf[0], sf[1], sf[2] + sp.ddy, sf[3] + sp.ddy, sf[4], sf[5], sf[6] + sp.ddx, sf[7] + sp.ddx];
        if pow2 { a != b } else { (0..8).any(|e| a[e] != b[e] && !reclip::near_coord(a[e], b[e], sf[e])) }
    }) { differ.push("sticky frames"); }
    let (has_clip, has_layer, has_hover) = ((sp.flags & shift::INNER_CLIP) != 0, (sp.flags & shift::HAS_LAYER) != 0, (sp.flags & shift::INNER_HOVER) != 0);
    let shift_round = (sp.flags & shift::INNER_ROUND) != 0 && sp.mode == shift::ShiftMode::Visible;
    let (rigid_x, mut layer_end, mut round_end, mut depth, mut inh_diff) = (pixel_snap::quantize_px(plan.entering_rigid_x * s), 0usize, 0usize, 0usize, false);
    let eff_shift_x = (rigid_x + 0.5).floor();
    let mut stack = [(0usize, None::<pixel_snap::Parent>, false, inh::DEFAULT_GROUP_RECT, (NO_CLIP, NO_CLIP)); MAX_STACK_DEPTH];
    for d in 0..len {
        let (idx, old_idx, n) = (r + d, o + d, &rt.tree.nodes[r + d]);
        if has_layer && (k.prev_shift[old_idx].flags & shift::SELF_LAYER) != 0 { layer_end = layer_end.max((k.prev[old_idx].end as usize).saturating_sub(o)); }
        if shift_round && (n.vis.clip_radius.is_some() || n.vis.clip_corners.is_some()) { round_end = round_end.max((k.prev[old_idx].end as usize).saturating_sub(o)); }
        let (ent_sp, ent_steps, ent_gr, ent_clips) = if d == 0 {
            (plan.entering_snap_parent, plan.entering_steps, sp.outer_group_rect, (sp.outer_clip, sp.outer_paint_clip))
        } else {
            let pr = n.parent().unwrap();
            while depth > 0 && stack[depth - 1].0 != pr { depth -= 1; }
            let t = stack[depth - 1]; (t.1, t.2, t.3, t.4)
        };
        let (old_h, steps) = (k.inh[old_idx], ent_steps || n.vis.cold.get().is_some_and(|c| c.motion_snaps));
        let mut exp_cold = old_h.cold.checked_sub(1).map_or(InhCold::DEFAULT, |c| k.inh_cold[c as usize]);
        if has_hover || sp.group_rect_moved {
            exp_cold.group_rect = if n.vis.tracks_hover_paint() || n.vis_flags.hover_group() {
                [
                    shift_pt_coord(exp_cold.group_rect[0], sp.ddx, s, pow2),
                    shift_pt_coord(exp_cold.group_rect[1], sp.ddy, s, pow2),
                    shift_pt_coord(exp_cold.group_rect[2], sp.ddx, s, pow2),
                    shift_pt_coord(exp_cold.group_rect[3], sp.ddy, s, pow2),
                ]
            } else { ent_gr };
        }
        if sp.fade_origin_changed { (exp_cold.fade_origin, exp_cold.paint_fade_origin) = (sp.outer_fade_origin, sp.outer_paint_fade_origin); }
        if shift_round && d < round_end { shift::layers::shift_rounded_mask(&mut exp_cold.rounded, sp.shift_x, sp.shift_y); }
        if sp.mode == shift::ShiftMode::Visible && k.seen.get(old_idx).copied().unwrap_or(false) && exp_cold.snap_parent.is_some() {
            if sp.ddy == 0.0 {
                let p = rt.scene.presented(n.id).unwrap();
                match eval_node_snap_x(rt, n, &p, drawn_to_rx(rt.paint.drawn[idx], s), drawn_to_rx(k.drawn[old_idx], s), exp_cold.snap_parent, ent_sp, steps, k.prev_shift[old_idx].flags, (plan.entering_dx, sp.ddx_px, rigid_x, eff_shift_x), plan.entering_in_scroll, s) {
                    Some((_, next_sp, _, _)) => exp_cold.snap_parent = next_sp,
                    None => inh_diff = true,
                }
            } else {
                exp_cold.snap_parent = exp_cold.snap_parent.map(|osp| osp.translate_rest_xy(sp.ddx_px, sp.ddy_px, sp.ddx_px, sp.ddy_px));
            }
        }
        let (exp_c, exp_pc) = if has_clip || has_layer || sp.clip_changed {
            if sp.mode == shift::ShiftMode::Visible {
                let (mut c, mut pc) = k.prev_inh_clips_of(&old_h);
                patch_visible_clips_xy(&mut c, &mut pc, &sp, has_clip, d < layer_end);
                (c, pc)
            } else {
                let (lc, mut pc) = ent_clips;
                let nd = rt.paint.drawn[idx];
                if let Some(axes) = if n.vis.clip_radius.is_some() || n.vis.clip_corners.is_some() { Some(crate::el::ClipAxes::Both) } else { n.clip_axes() } {
                    pc = axes.intersect(pc, [nd[0] * s, nd[1] * s, (nd[0] + nd[2]) * s, (nd[1] + nd[3]) * s]);
                }
                (intersect(lc, pc), pc)
            }
        } else { k.prev_inh_clips_of(&old_h) };
        let exp_key = inh_keys(&old_h, k.prev_inh_mod_of(&old_h), &exp_cold, exp_cold.is_default_sans_clip_spill(), (exp_c, exp_pc)).0;
        let act_key = inh_key(&rt.paint.inh_scratch[idx], &rt.paint.inh_mods, &rt.paint.inh_clips, &rt.paint.inh_cold);
        let (cc, cpc) = rt.paint.inh_clips_of(&rt.paint.inh_scratch[idx]);
        if exp_key != act_key || exp_c.map(f32::to_bits) != cc.map(f32::to_bits) || exp_pc.map(f32::to_bits) != cpc.map(f32::to_bits) { inh_diff = true; }
        if idx + 1 < r + len && rt.tree.nodes[idx + 1].parent() == Some(idx) { stack[depth] = (idx, exp_cold.snap_parent, steps, exp_cold.group_rect, (exp_c, exp_pc)); depth += 1; }
    }
    if inh_diff { differ.push("inherited state"); }
    rt.check_kept_common_tails(r, now, was, &mut differ, true, sp.mode == shift::ShiftMode::Visible);
}
