//! Hover `group_rect` shift helper and debug-only parity verifier for 2D rigid layout-translation `PaintKeep` reuse.

use super::*;

/// Translates a hover owner's `group_rect` by `(ddx, ddy)` points, matching `paint/build.rs`'s
/// trailing-edge landing (`origin + grid(size, s)`) on non-power-of-two scales so shifted
/// trailing edges keep the exact `f32` bits of a fresh paint.
#[inline]
pub(super) fn shift_group_rect(g: [f32; 4], ddx: f32, ddy: f32, s: f32, pow2: bool) -> [f32; 4] {
    let shift_axis = |a: f32, b: f32, delta: f32| {
        if delta == 0.0 { return (a, b); }
        let (a1, b_shifted) = (shift_pt_coord(a, delta, s, pow2), shift_pt_coord(b, delta, s, pow2));
        if !pow2 {
            let b_grid = a1 + grid(b - a, s);
            if (b_shifted - b_grid).abs() * s < 1.0 / 32.0 { return (a1, b_grid); }
        }
        (a1, b_shifted)
    };
    let ((x0, x1), (y0, y1)) = (shift_axis(g[0], g[2], ddx), shift_axis(g[1], g[3], ddy));
    [x0, y0, x1, y1]
}

#[cfg(debug_assertions)]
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
                shift_group_rect(exp_cold.group_rect, sp.ddx, sp.ddy, s, pow2)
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

#[cfg(test)]
mod tests {
    use rune_motion::snap::grid;
    use super::shift_group_rect;
    use super::super::shift_pt_coord;

    #[test]
    fn shift_group_rect_matches_trailing_edge_grid_at_3x() {
        let (s, ddx, ddy) = (3.0_f32, 16.0_f32, 48.0_f32);
        let (w, h) = (grid(25.0 / 3.0, s), grid(97.0 / 3.0, s));
        let g = [0.0, 0.0, w, h];
        let (x0, y0) = (shift_pt_coord(g[0], ddx, s, false), shift_pt_coord(g[1], ddy, s, false));
        let expected = [x0, y0, x0 + w, y0 + h];
        let (naive_x, naive_y) = (shift_pt_coord(g[2], ddx, s, false), shift_pt_coord(g[3], ddy, s, false));
        assert_ne!(naive_x.to_bits(), expected[2].to_bits());
        assert_ne!(naive_y.to_bits(), expected[3].to_bits());
        assert_eq!(shift_group_rect(g, ddx, ddy, s, false).map(f32::to_bits), expected.map(f32::to_bits));

        let (fx0, fy0, fw) = (grid(10.0 / 3.0, s), grid(20.0 / 3.0, s), grid(10.0 / 3.0, s));
        let fg = [fx0, fy0, fx0 + fw, fy0 + h];
        let (nx0, ny0) = (shift_pt_coord(fx0, ddx, s, false), shift_pt_coord(fy0, ddy, s, false));
        assert_ne!(shift_pt_coord(fg[2], ddx, s, false).to_bits(), (nx0 + fw).to_bits());
        assert_eq!(shift_group_rect(fg, ddx, ddy, s, false).map(f32::to_bits), [nx0, ny0, nx0 + fw, ny0 + h].map(f32::to_bits));

        let unlanded = [16.0, 48.0, naive_x, naive_y];
        assert_eq!(shift_group_rect(unlanded, 0.0, 0.0, s, false).map(f32::to_bits), unlanded.map(f32::to_bits));
        assert_eq!(
            shift_group_rect([1.25_f32, 2.5, 10.75, 20.125], ddx, ddy, 2.0, true).map(f32::to_bits),
            [17.25_f32, 50.5, 26.75, 68.125].map(f32::to_bits),
        );
    }
}
