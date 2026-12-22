//! Hover `group_rect` shift helper and debug-only parity verifier for 2D rigid layout-translation `PaintKeep` reuse.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use super::*;

/// Recomputes a hover owner's `group_rect` from its fresh presented rect, inherited `(dx, dy)`
/// offset, optional growth `row_h`, and laid-out `(local.w, local.h)` size, matching
/// `paint/build.rs`'s `rect_pt` and trailing-edge `grid(local, s)` landing bit-for-bit (and
/// intersecting with `hidden_parent` when `group_hidden`).
#[inline]
#[doc(hidden)] pub fn shift_group_rect(
    rect: rune_motion::Rect,
    offset: [f32; 2],
    size: [f32; 2],
    row_h: f32,
    s: f32,
    hidden_parent: Option<[f32; 4]>,
) -> [f32; 4] {
    let mut rect_pt = rect.edges();
    rect_pt[0] += offset[0];
    rect_pt[2] += offset[0];
    rect_pt[1] += offset[1];
    rect_pt[3] += offset[1];
    if row_h >= 0.0 {
        rect_pt[3] = rect_pt[1] + row_h;
    }
    for (axis, target) in size.into_iter().enumerate() {
        let target = grid(target, s);
        if ((rect_pt[axis + 2] - rect_pt[axis]) - target).abs() * s < 1.0 / 32.0 {
            rect_pt[axis + 2] = rect_pt[axis] + target;
        }
    }
    hidden_parent.map_or(rect_pt, |parent| intersect(rect_pt, parent))
}

#[cfg(debug_assertions)]
#[doc(hidden)] pub fn check_layout_shifted(rt: &mut RuntimeCore, r: usize, o: usize, plan: LayoutShiftPlan) {
    let (s, k, pow2, sp) = (rt.env.scale, rt.paint.keep.or_init(), shift::is_pow2_scale(rt.env.scale), plan.sp);
    let (now, was, len) = (k.recs[r], k.prev[o], k.subtree_len[r] as usize);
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
        } else if plan.recompute_drawn {
            let oh = k.inh[o + d];
            super::contain::recompute_node_drawn(rt, r + d, oh.dx, oh.dy, s)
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
    let has_self_contain = (sp.contain & shift::contain::CONTAIN_SELF) != 0;
    let (rigid_x, mut layer_end, mut round_end, mut self_contain_end, mut depth, mut inh_diff) = (pixel_snap::quantize_px(plan.entering_rigid_x * s), 0usize, 0usize, 0usize, 0usize, false);
    let eff_shift_x = (rigid_x + 0.5).floor();
    let mut stack = [(0usize, None::<pixel_snap::Parent>, false, inh::DEFAULT_GROUP_RECT, (NO_CLIP, NO_CLIP)); MAX_STACK_DEPTH];
    for d in 0..len {
        let (idx, old_idx, n) = (r + d, o + d, rt.tree.node(r + d));
        if has_layer && (k.prev_shift[old_idx].flags & shift::SELF_LAYER) != 0 { layer_end = layer_end.max(d + k.prev[old_idx].subtree_len as usize); }
        if shift_round && (n.vis.clip_radius.is_some() || n.vis.clip_corners.is_some()) { round_end = round_end.max(d + k.prev[old_idx].subtree_len as usize); }
        if has_self_contain && n.vis.cold.get().and_then(|vc| vc.paint_contain) == Some(crate::el::PaintContain::SelfOrigin) {
            self_contain_end = self_contain_end.max(d + k.prev[old_idx].subtree_len as usize);
        }
        let shift_contain_x = sp.ddx != 0.0 && (sp.contain_x_shifted || d < self_contain_end);
        let (ent_sp, ent_steps, ent_gr, ent_clips) = if d == 0 {
            (plan.entering_snap_parent, plan.entering_steps, sp.outer_group_rect, (sp.outer_clip, sp.outer_paint_clip))
        } else {
            let pr = n.parent().unwrap();
            while depth > 0 && stack[depth - 1].0 != pr { depth -= 1; }
            let t = stack[depth - 1]; (t.1, t.2, t.3, t.4)
        };
        let (old_h, steps) = (k.inh[old_idx], ent_steps || n.vis.cold.get().is_some_and(|c| c.motion_snaps));
        let mut exp_h = old_h;
        let mut exp_cold = old_h.cold.checked_sub(1).map_or(InhCold::DEFAULT, |c| k.inh_cold[c as usize]);
        if shift_contain_x {
            exp_h.rigid[0] = shift::shift_offset(old_h.rigid[0], sp.ddx, s, pow2);
            exp_cold.snap_steady[0] = shift::shift_offset(exp_cold.snap_steady[0], sp.ddx, s, pow2);
            exp_cold.snap_contain[0] = shift::shift_offset(exp_cold.snap_contain[0], sp.ddx, s, pow2);
        }
        if has_hover || sp.group_rect_moved {
            exp_cold.group_rect = if n.vis.tracks_hover_paint() || n.vis_flags.hover_group() {
                shift_group_rect(rt.scene_presented_at(idx, n.id).unwrap().rect, [old_h.dx, old_h.dy], { let (w, h) = rt.node_size(n); [w, h] }, rt.paint.row_h_at(idx), s, exp_cold.group_hidden.then_some(ent_gr))
            } else { ent_gr };
        }
        if sp.fade_origin_changed { (exp_cold.fade_origin, exp_cold.paint_fade_origin) = (sp.outer_fade_origin, sp.outer_paint_fade_origin); }
        if shift_round && d < round_end { shift::layers::shift_rounded_mask(&mut exp_cold.rounded, sp.shift_x, sp.shift_y); }
        if !shift_contain_x && sp.mode == shift::ShiftMode::Visible && k.seen.get(old_idx).copied().unwrap_or(false) && exp_cold.snap_parent.is_some() {
            if plan.any_gliding {
                let p = rt.scene_presented_at(idx, n.id).unwrap();
                match eval_node_snap_x(rt, rt.scene_ctx(), idx, n, &p, drawn_to_rx(rt.paint.drawn[idx], s), drawn_to_rx(k.drawn[old_idx], s), exp_cold.snap_parent, ent_sp, steps, k.prev_shift[old_idx].flags, (plan.entering_dx, sp.ddx_px, rigid_x, rigid_x, eff_shift_x), (plan.entering_in_scroll, true, false, false), s) {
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
        let exp_key = inh_keys(&exp_h, k.prev_inh_mod_of(&old_h), &exp_cold, exp_cold.is_default_sans_clip_spill(), (exp_c, exp_pc)).0;
        let act_key = inh_key(&rt.paint.inh_scratch[idx], &rt.paint.inh_mods, &rt.paint.inh_clips, &rt.paint.inh_cold);
        let (cc, cpc) = rt.paint.inh_clips_of(&rt.paint.inh_scratch[idx]);
        if exp_key != act_key || exp_c.map(f32::to_bits) != cc.map(f32::to_bits) || exp_pc.map(f32::to_bits) != cpc.map(f32::to_bits) { inh_diff = true; }
        if crate::runtime::paint::helpers::tree_has_child(&rt.tree, idx) { stack[depth] = (idx, exp_cold.snap_parent, steps, exp_cold.group_rect, (exp_c, exp_pc)); depth += 1; }
    }
    if inh_diff { differ.push("inherited state"); }
    rt.check_kept_common_tails(r, now, was, &mut differ, true, sp.mode == shift::ShiftMode::Visible);
}

#[cfg(test)]
mod tests {
    use rune_motion::Rect;
    use rune_motion::snap::{grid, snap_rect};
    use super::shift_group_rect;

    #[test]
    fn shift_group_rect_matches_trailing_edge_grid_at_3x() {
        let (s, ddx, ddy) = (3.0_f32, 16.0_f32, 48.0_f32);
        let (w, h) = (grid(25.0 / 3.0, s), grid(97.0 / 3.0, s));
        let g = snap_rect(Rect::new(0.0, 0.0, w, h), s);
        let moved = snap_rect(Rect::new(ddx, ddy, w, h), s);
        let expected = [ddx, ddy, ddx + w, ddy + h];
        let (naive_x, naive_y) = (grid(g.edges()[2] + ddx, s), grid(g.edges()[3] + ddy, s));
        assert_ne!(naive_x.to_bits(), expected[2].to_bits());
        assert_ne!(naive_y.to_bits(), expected[3].to_bits());
        assert_eq!(
            shift_group_rect(moved, [0.0, 0.0], [25.0 / 3.0, 97.0 / 3.0], -1.0, s, None).map(f32::to_bits),
            expected.map(f32::to_bits),
        );

        let (fx0, fy0, fw) = (grid(10.0 / 3.0, s), grid(20.0 / 3.0, s), grid(10.0 / 3.0, s));
        let fg_old = snap_rect(Rect::new(fx0, fy0, fw, h), s);
        let fg_moved = snap_rect(Rect::new(fx0 + ddx, fy0 + ddy, fw, h), s);
        let (nx0, ny0) = (fg_moved.x, fg_moved.y);
        assert_ne!(grid(fg_old.edges()[2] + ddx, s).to_bits(), (nx0 + fw).to_bits());
        assert_eq!(
            shift_group_rect(fg_moved, [0.0, 0.0], [fw, h], -1.0, s, None).map(f32::to_bits),
            [nx0, ny0, nx0 + fw, ny0 + h].map(f32::to_bits),
        );

        // Fresh presented origin + inherited `dx` can diverge by 1 ULP from shifting cached edges:
        // at 3x with `x = 31/3`, `dx = -2/3`, `w = 25`, `tx = 16`, fresh paint lands on
        // `0x424a_aaab` while cached-edge reuse and unlanded `new_rect.edges()[2] + dx` produce
        // `0x424a_aaaa`.
        let (x, dx, rw, tx) = (31.0_f32 / 3.0, -2.0_f32 / 3.0, 25.0_f32, 16.0_f32);
        let old_rect = snap_rect(Rect::new(x, 0.0, rw, 10.0), s);
        let new_rect = snap_rect(Rect::new(x + tx, 0.0, rw, 10.0), s);
        let old_group = shift_group_rect(old_rect, [dx, 0.0], [rw, 10.0], -1.0, s, None);
        let cached_x0 = grid(old_group[0] + tx, s);
        let cached_x1 = cached_x0 + grid(old_group[2] - old_group[0], s);
        assert_eq!(cached_x1.to_bits(), 0x424a_aaaa);
        assert_eq!((new_rect.edges()[2] + dx).to_bits(), 0x424a_aaaa);
        let shifted = shift_group_rect(new_rect, [dx, 0.0], [rw, 10.0], -1.0, s, None);
        assert_eq!(shifted.map(f32::to_bits), [0x41cd_5556, 0.0_f32.to_bits(), 0x424a_aaab, 10.0_f32.to_bits()]);

        assert_eq!(
            shift_group_rect(Rect::new(16.0, 48.0, 25.5, 10.5), [0.0, 0.0], [25.0, 10.0], -1.0, s, None).map(f32::to_bits),
            [16.0_f32, 48.0, 41.5, 58.5].map(f32::to_bits),
        );
        assert_eq!(
            shift_group_rect(Rect::new(10.0, 20.0, 40.0, 30.0), [0.0, 0.0], [40.0, 30.0], 12.0, s, Some([15.0, 18.0, 45.0, 35.0])).map(f32::to_bits),
            [15.0_f32, 20.0, 45.0, 32.0].map(f32::to_bits),
        );
        assert_eq!(
            shift_group_rect(Rect::new(1.25 + ddx, 2.5 + ddy, 9.5, 17.625), [0.0, 0.0], [9.5, 17.625], -1.0, 2.0, None).map(f32::to_bits),
            [17.25_f32, 50.5, 26.75, 68.125].map(f32::to_bits),
        );
    }
}
