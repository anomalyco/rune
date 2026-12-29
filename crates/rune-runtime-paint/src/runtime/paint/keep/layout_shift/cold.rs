//! Outlined `#[cold] #[inline(never)]` helpers for `keep::layout_shift`:
//! `InhCold` comparison/mutation/interning, clip-pair spill handling, gliding-X evaluation,
//! slack-text patching, outline-glyph rebasing, entering `snap_parent` checks, and miss telemetry.

use crate::frame::stage::PaintKeepMissReason;
use crate::runtime::paint::PaintSlotExt;
use crate::runtime::paint::keep::slices::prev_paint_slices;
use super::*;

type ClipTables<'a> = (&'a [Inh], &'a mut Vec<([f32; 4], [f32; 4])>, &'a mut Vec<InhCold>);

pub(super) struct GlideX {
    pub(super) rest_key: rune_motion::Rect, pub(super) cur_r_x: [f32; 2], pub(super) prev_r_x: [f32; 2],
    pub(super) old_sp: Option<pixel_snap::Parent>, pub(super) ent_sp: Option<pixel_snap::Parent>,
    pub(super) old_flags: u16, pub(super) dx: f32, pub(super) rigid_x: f32, pub(super) eff_shift_x: f32,
    pub(super) in_scroll: bool, pub(super) s: f32,
}

pub(super) struct EntSnapCtx {
    pub(super) o: usize, pub(super) contain_x_shifted: bool, pub(super) is_visible: bool, pub(super) any_gliding: bool,
    pub(super) ddy: f32, pub(super) ddx_px: f32, pub(super) ddy_px: f32, pub(super) shift_x: f32, pub(super) shift_y: f32,
    pub(super) s: f32, pub(super) ent_old_rigid_x: f32, pub(super) rigid_x: f32,
    pub(super) old_drawn0: [f32; 4], pub(super) sr0: [f32; 4], pub(super) vis_clip: [f32; 4], pub(super) cur_vp: [f32; 4],
    pub(super) root_scroll_y: Option<[f32; 2]>,
}

pub(super) struct MutColdEnv<'a> {
    pub(super) tree: &'a types::TreeState, pub(super) geom: types::NodeGeom<'a>, pub(super) scene: &'a rune_motion::Scene,
    pub(super) inh_scratch: &'a [Inh], pub(super) inh_cold: &'a mut Vec<InhCold>,
    pub(super) prev_cold: &'a [InhCold], pub(super) sp: &'a shift::ShiftPlan,
}

pub(super) struct MutColdNode {
    pub(super) d: usize, pub(super) idx: usize, pub(super) old_cold: u32, pub(super) old_off: [f32; 2],
    pub(super) row_h: f32, pub(super) s: f32, pub(super) pow2: bool,
    pub(super) has_hover: bool, pub(super) shift_node_round: bool, pub(super) shift_contain_x: bool,
    pub(super) sp_changed: bool, pub(super) new_sp: Option<pixel_snap::Parent>,
}

#[inline] pub(super) fn cold_eq_modulo_layout(cur: &InhCold, old: &InhCold) -> bool {
    std::ptr::eq(cur, old) || cur.eq_modulo_layout(old)
}

/// Non-scroll, non-ancestor descendants inherit only the enclosing viewport band (`set_from_parent_band`).
#[cold] #[inline(never)] pub(super) fn check_parent_sticky_band(cur: [f32; 8], prev: [f32; 8]) -> Option<[f32; 8]> {
    let band = |sf: [f32; 8]| [sf[0], sf[1], f32::NEG_INFINITY, f32::INFINITY, sf[4], sf[5], f32::NEG_INFINITY, f32::INFINITY];
    let cb = band(cur);
    (band(prev).map(f32::to_bits) == cb.map(f32::to_bits)).then_some(cb)
}

#[cold] #[inline(never)] pub(super) fn check_root_entering(rt: &RuntimeCore, pinh: &Inh, pmod: &inh::InhMod, pcold: &InhCold) -> Option<f32> {
    let root = rt.root_inh();
    (inh_scalars_eq(pinh, pmod, &root, &inh::InhMod::DEFAULT) && cold_eq_modulo_layout(pcold, &InhCold::DEFAULT)).then_some(root.rigid[0])
}

#[cold] #[inline(never)] pub(super) fn blocked_by_sticky_or_hold(rt: &RuntimeCore, k: &PaintKeep, (i, end): (usize, usize), clip_or_fade: bool) -> bool {
    (clip_or_fade && reclip::blocked_by_sticky(rt, i))
        || (rt.tree.has_sticky && rt.scroll.holding() && rt.scroll.requests.keeps().any(|kp| {
            kp.hold.as_ref().is_some_and(|h| rt.tree.index_of_path(&h.path).is_none_or(|hi| {
                let he = hi + k.subtree_len.get(hi).copied().unwrap_or(1) as usize;
                (i <= hi && hi < end) || (hi <= i && i < he)
            }))
        }))
}

#[cold] #[inline(never)] pub(super) fn node_extra_blocked(rt: &RuntimeCore, k: &PaintKeep, (j, old_j, n): (usize, usize, &Node), exp_sticky_band: Option<[f32; 8]>, (has_tracks, non_pow2_hits, range_mask): (bool, bool, u8)) -> bool {
    if rt.tree.has_sticky && (rt.scroll.sticky_frame.is_ancestor(j) || exp_sticky_band.is_some_and(|band| k.sticky_frame[old_j].map(f32::to_bits) != band.map(f32::to_bits))) { return true; }
    if non_pow2_hits && super::contain::has_unrecomputable_text_hit(rt, n, range_mask) { return true; }
    if !has_tracks { return false; }
    let store = rt.scene.store();
    store.get(n.id, P_BRIGHTNESS).is_some_and(|b| (b - n.vis.brightness).abs() > 1e-6)
        || store.get(n.id, P_ROTATE_X).is_some_and(|v| v.is_finite() && v != 0.0)
        || store.get(n.id, P_ROTATE_Y).is_some_and(|v| v.is_finite() && v != 0.0)
        || (n.handlers.get().is_some_and(|h| h.press_offset.is_some()) && (store.get(n.id, P_PRESS_OX).unwrap_or(0.0) != 0.0 || store.get(n.id, P_PRESS_OY).unwrap_or(0.0) != 0.0))
}

#[cold] #[inline(never)] pub(super) fn check_paint_contain(rt: &RuntimeCore, pc: crate::el::PaintContain, (n, p, old_h, old_c): (&Node, &rune_motion::Presented, &Inh, &InhCold), (sr_contain, contain_x_shifted, has_self_contain, in_self_before, in_scroll): (u8, bool, bool, bool, bool), (steps, pow2): (bool, bool), (ddx, ddx_px, s): (f32, f32, f32)) -> Option<Option<(f32, f32)>> {
    match pc {
        crate::el::PaintContain::Origin(_) if !contain_x_shifted && !in_self_before && (sr_contain & shift::contain::CONTAIN_ORIGIN) != 0 => Some(None),
        crate::el::PaintContain::SelfOrigin if has_self_contain => {
            let new_rest_x = super::contain::verify_self_origin_node(rt, n, p, old_h, old_c, !in_self_before && in_scroll, steps, (ddx, ddx_px), s, pow2)?;
            Some(Some((pixel_snap::quantize_px(old_h.rigid[0] * s), pixel_snap::quantize_px(new_rest_x * s))))
        }
        _ => None,
    }
}

#[cold] #[inline(never)] pub(super) fn check_node_ulp(rt: &RuntimeCore, k: &PaintKeep, (n, old_j): (&Node, usize), (drawn_exact, allow_ulp_xy, check_vis): (bool, bool, bool), (old_rx, cur_r_x, old_ry, cur_r_y): ([f32; 2], [f32; 2], [f32; 2], [f32; 2]), (ddx_px, ddy_px, node_old_rx, node_cur_rx, node_ry): (f32, f32, f32, f32, f32)) -> bool {
    if !drawn_exact && (!allow_ulp_xy || !super::contain::edges_shifted_ok(old_rx, cur_r_x, ddx_px, node_old_rx, node_cur_rx, true) || !super::contain::edges_shifted_ok(old_ry, cur_r_y, ddy_px, node_ry, node_ry, true)) { return false; }
    !check_vis || super::contain::node_tolerates_ulp_r_exact(rt, n, (k.prev[old_j].range_mask, k.prev_shift[old_j].extra_flags), old_rx, old_ry, cur_r_x, cur_r_y)
}

#[cold] #[inline(never)] pub(super) fn unseen_child_stays_hidden(rt: &RuntimeCore, k: &PaintKeep, n: &Node, (d, i, o, old_j, has_out_sp): (usize, usize, usize, usize, bool), (old_outer_paint_clip, vis_clip): ([f32; 4], [f32; 4]), (ddx_px, ddy_px): (f32, f32)) -> bool {
    if rt.paint.pixel_snap.or_init().node_gliding(n.id) || has_out_sp || (k.prev_shift[old_j].flags & shift::ANY_SEEN) != 0 { return false; }
    let (nc, pc) = (k.prev_shift[old_j].cull, if d == 0 { vis_clip } else { k.prev_inh_clips_of(&k.inh[o + (n.parent().unwrap() - i)]).1 });
    let (x_hi, eff_x0) = if pc[0] == old_outer_paint_clip[0] { (nc[2] + ddx_px.max(0.0), pc[0].min(vis_clip[0])) } else { (nc[2], pc[0]) };
    let (y_hi, eff_y0) = if pc[1] == old_outer_paint_clip[1] { (nc[3] + ddy_px.max(0.0), pc[1].min(vis_clip[1])) } else { (nc[3], pc[1]) };
    let (x_lo, eff_x1) = if pc[2] == old_outer_paint_clip[2] { (nc[0] + ddx_px.min(0.0), pc[2].max(vis_clip[2])) } else { (nc[0], pc[2]) };
    let (y_lo, eff_y1) = if pc[3] == old_outer_paint_clip[3] { (nc[1] + ddy_px.min(0.0), pc[3].max(vis_clip[3])) } else { (nc[1], pc[3]) };
    y_hi < eff_y0 - 3.0 || y_lo > eff_y1 + 3.0 || x_hi < eff_x0 - 3.0 || x_lo > eff_x1 + 3.0
}

fn glide_by_x(rt: &RuntimeCore, n: &Node, p: &rune_motion::Presented, a: &GlideX) -> Option<([f32; 2], [f32; 2])> {
    if a.rest_key.y.to_bits() != p.rect.y.to_bits() || a.rest_key.h.to_bits() != p.rect.h.to_bits() { return None; }
    let exact_w = if a.in_scroll {
        let ((exact, y0_raw, _), (exact_rest, rest_y64)) = (rt.scene_exact_scroll_pose(n.id)?, rt.scene_exact_rest_with_y_f64(n.id)?);
        if exact_rest.h.to_bits() != exact.h.to_bits() || rest_y64.to_bits() != y0_raw.to_bits() { return None; }
        exact_rest.w
    } else { rt.scene_exact_rest(n.id).map_or(a.rest_key.w, |r| r.w) };
    let (rx0, mut rx1, tx) = (a.rest_key.x + a.dx, a.rest_key.x + a.rest_key.w + a.dx, grid(exact_w, a.s));
    if ((rx1 - rx0) - tx).abs() * a.s < 1.0 / 32.0 { rx1 = rx0 + tx; }
    let rx = [grid(rx0, a.s) * a.s, grid(rx1, a.s) * a.s];
    Some(([a.cur_r_x[0] - rx[0], a.cur_r_x[1] - rx[1]], [a.prev_r_x[0] - rx[0], a.prev_r_x[1] - rx[1]]))
}

#[cold] #[inline(never)] pub(super) fn eval_node_glide_x(rt: &RuntimeCore, n: &Node, p: &rune_motion::Presented, a: &GlideX) -> Option<(f32, Option<pixel_snap::Parent>, bool, Option<(f32, f32, f32)>)> {
    let (by_x, prev_by_x) = glide_by_x(rt, n, p, a)?;
    let pv = rt.paint.pixel_snap.or_init().preview_kept_x_glide(n.id, a.rest_key.edges(), a.cur_r_x, a.prev_r_x, by_x, prev_by_x, a.rigid_x, a.eff_shift_x, a.ent_sp, !n.in_flow())?;
    let mut outline_rebase = None;
    if let Some(spec) = n.text() {
        let ox = pv.out_x[0] - pv.out_x[0].round();
        if (a.old_flags & shift::HAS_OUTLINE_GLYPH) != 0 { outline_rebase = Some(super::outline::validate_outline_text_x(rt, n, spec, &pv, ox, a.s)?); }
        if (a.old_flags & shift::HAS_ATLAS_GLYPH) != 0
            && (pv.shift_x != pv.shift_x.trunc()
                || (rt.text.draws_outline_glides() && ox.abs() >= 1.0 / 256.0)
                || (pv.shift_x != 0.0
                    && !super::outline::atlas_text_bins_invariant_snapped(
                        rt,
                        n,
                        spec,
                        [pv.prev_out_x[0] + pv.exact_off_x, pv.prev_out_x[1] + pv.exact_off_x],
                        [pv.out_x[0] + pv.exact_off_x, pv.out_x[1] + pv.exact_off_x],
                        pv.shift_x,
                        a.s,
                    )))
        {
            return None;
        }
    }
    Some((pv.shift_x, a.old_sp.map(|sp| sp.advance_glide_x([a.cur_r_x[0] - a.rigid_x, a.cur_r_x[1] - a.rigid_x], [pv.out_x[0] - a.eff_shift_x, pv.out_x[1] - a.eff_shift_x], pv.left)), true, outline_rebase))
}

#[cold] #[inline(never)] pub(super) fn in_scroll_y_edges_exact(rt: &RuntimeCore, n: &Node, p: &rune_motion::Presented, row_h: f32, s: f32) -> Option<[f32; 2]> {
    let (exact, y0_raw, _) = rt.scene_exact_scroll_pose(n.id)?;
    let h_raw = if row_h >= 0.0 { f64::from(row_h) } else { f64::from(exact.h) };
    if !y0_raw.is_finite() || !h_raw.is_finite() { return None; }
    let s64 = f64::from(s);
    let (u0, u1_raw, target) = (inh::quantize_px_f64(y0_raw * s64), inh::quantize_px_f64((y0_raw + h_raw) * s64), inh::quantize_px_f64(f64::from(rt.node_h(n)) * s64));
    let u1 = if ((u1_raw - u0) - target).abs() < 1.0 / 32.0 { u0 + target } else { u1_raw };
    let (_, sr_local, _) = node_drawn_px(rt, p, n, (0.0, 0.0), row_h, s);
    (u0.to_bits() == sr_local[1].to_bits() && u1.to_bits() == sr_local[3].to_bits()).then_some([u0, u1])
}

#[cold] #[inline(never)] pub(super) fn entering_snap_parent_ok(k: &PaintKeep, pinh: &Inh, pcold: &InhCold, (old_sp, cur_sp): (pixel_snap::Parent, pixel_snap::Parent), c: &EntSnapCtx) -> bool {
    let (rest_ddx_px, rest_shift_x) = if c.contain_x_shifted { (0.0, 0.0) } else { (c.ddx_px, c.shift_x) };
    if c.ddy == 0.0 {
        if !c.is_visible { return cur_sp.eq_bits(&old_sp.translate_rest_x(rest_ddx_px, rest_shift_x)) || old_sp.matches_gliding_x(&cur_sp, rest_ddx_px, rest_shift_x); }
        if c.any_gliding { return old_sp.matches_gliding_x(&cur_sp, rest_ddx_px, rest_shift_x); }
        return cur_sp.eq_bits(&old_sp.translate_rest_x(rest_ddx_px, rest_shift_x))
            || super::contain::resting_parent_x_matches(old_sp, cur_sp, drawn_to_rx(c.old_drawn0, c.s), [c.sr0[0], c.sr0[2]], c.ent_old_rigid_x, c.rigid_x, rest_shift_x);
    }
    let shifted = old_sp.translate_rest_xy(c.ddx_px, c.ddy_px, c.shift_x, c.shift_y);
    cur_sp.eq_bits(&shifted) || (!old_sp.left_moving() && !cur_sp.left_moving() && if !c.is_visible {
        c.vis_clip[2] > c.vis_clip[0] && c.vis_clip[3] > c.vis_clip[1] && c.cur_vp[2] > c.cur_vp[0] && c.cur_vp[3] > c.cur_vp[1]
            && k.inh[c.o].cold.checked_sub(1).is_none_or(|ci| k.inh_cold[ci as usize].snap_parent.is_none())
    } else {
        let rest_free = |axis: usize, old_r: [f32; 2], cur_r: [f32; 2], rigid: f32| {
            pixel_snap::resting(old_sp.rest(), axis, (pixel_snap::quantize_px(old_r[0] - rigid), pixel_snap::quantize_px(old_r[1] - rigid))).is_none()
                && pixel_snap::resting(cur_sp.rest(), axis, (pixel_snap::quantize_px(cur_r[0] - rigid), pixel_snap::quantize_px(cur_r[1] - rigid))).is_none()
        };
        let x_ok = shifted.same_x_bits(&cur_sp) || rest_free(0, drawn_to_rx(c.old_drawn0, c.s), [c.sr0[0], c.sr0[2]], c.rigid_x);
        let y_ok = shifted.same_y_bits(&cur_sp) || if pcold.in_scroll {
            c.root_scroll_y.is_some_and(|[u0, u1]| pixel_snap::resting(old_sp.rest(), 1, (u0 - c.ddy_px, u1 - c.ddy_px)).is_none() && pixel_snap::resting(cur_sp.rest(), 1, (u0, u1)).is_none())
        } else {
            let rigid_y = inh::quantize_rigid_y(pinh.rigid[1], pcold.scroll_rigid_err, pcold.snap_phase, pcold.snap_phase_err, c.s);
            rest_free(1, drawn_to_ry(c.old_drawn0, c.s), [c.sr0[1], c.sr0[3]], rigid_y)
        };
        x_ok && y_ok
    })
}

#[cold] #[inline(never)] pub(super) fn slack_text_safe_bounds(sw: SlackTextPatch, old_safe: [f32; 4], new_safe: [f32; 4], has_round: bool, edges: u8) -> bool {
    let inside = |b: [f32; 4], safe: [f32; 4]| !(((has_round || (edges & 0b0001) != 0) && b[0] < safe[0] + 3.0)
        || ((has_round || (edges & 0b0010) != 0) && b[1] < safe[1] + 3.0)
        || ((has_round || (edges & 0b0100) != 0) && b[2] > safe[2] - 3.0)
        || ((has_round || (edges & 0b1000) != 0) && b[3] > safe[3] - 3.0));
    inside(sw.ink_bounds, old_safe) && inside(sw.ink_bounds, new_safe) && sw.inst_bounds.is_none_or(|ib| inside(ib, old_safe) && inside(ib, new_safe))
}

#[cold] #[inline(never)] pub(super) fn bump_image_miss(rt: &mut RuntimeCore) {
    if rt.paint.keep.or_init().track_reasons { rt.paint.keep.or_insert().bump_pass_miss_reason(PaintKeepMissReason::ImageOrMedia); }
}

#[cold] #[inline(never)] pub(super) fn rebase_outline_glyphs(rt: &mut RuntimeCore, (i, o, end): (usize, usize, usize), r: PaintRec, inst_base: usize, outline_x_rebase: Option<(f32, f32, f32)>) {
    if let Some((prev_ox, cur_ox, d_int)) = outline_x_rebase {
        let prev_inst = prev_paint_slices(&rt.paint, r).instances;
        for (q, src) in rt.instances[inst_base..].iter_mut().zip(prev_inst) { rebase_outline_glyph_x(q, src, prev_ox, cur_ox, d_int); }
    }
    if (rt.paint.keep.or_init().prev_shift[o].extra_flags & shift::HAS_TRUE_OUTLINE) != 0 {
        for j in i..end { if rt.tree.node(j).text().is_some() { rt.text.keep_outline_moving(rt.tree.node(j).id.0); } }
        rt.paint.keep.or_insert().has_outlines = true;
    }
}

#[cold] #[inline(never)] pub(super) fn eval_glide_x_copy(rt: &RuntimeCore, plan: &LayoutShiftPlan, idx: usize, (new_drawn, old_drawn): ([f32; 4], [f32; 4]), (old_sp, ent_sp): (Option<pixel_snap::Parent>, Option<pixel_snap::Parent>), (steps, old_flags): (bool, u16), (rigid_x, eff_shift_x, s): (f32, f32, f32)) -> (Option<pixel_snap::Parent>, bool) {
    let n = rt.tree.node(idx);
    let p = rt.scene_presented_at(idx, n.id).unwrap();
    let (_, next_sp, gl, _) = eval_node_snap_x(rt, rt.scene_ctx(), idx, n, &p, drawn_to_rx(new_drawn, s), drawn_to_rx(old_drawn, s), old_sp, ent_sp, steps, old_flags, (plan.entering_dx, plan.sp.ddx_px, rigid_x, rigid_x, eff_shift_x), (plan.entering_in_scroll, true, false, false), s).unwrap();
    (next_sp, gl)
}

#[cold] #[inline(never)] fn intern_cold(tree: &types::TreeState, inh_scratch: &[Inh], inh_cold: &mut Vec<InhCold>, idx: usize, val: &InhCold) -> u32 {
    inh::store_inh_cold_in(inh_cold, tree.node(idx).parent().map_or(0, |p| inh_scratch[p].cold), val, true)
}

#[cold] #[inline(never)] pub(super) fn mutate_node_cold(env: &mut MutColdEnv<'_>, node: &MutColdNode) -> u32 {
    let (mut cold, n) = (node.old_cold.checked_sub(1).map_or(InhCold::DEFAULT, |c| env.prev_cold[c as usize]), env.tree.node(node.idx));
    if node.has_hover || env.sp.group_rect_moved {
        let ent_gr = if node.d == 0 { env.sp.outer_group_rect } else { let pc = env.inh_scratch[n.parent().unwrap()].cold; if pc == 0 { inh::DEFAULT_GROUP_RECT } else { env.inh_cold[pc as usize - 1].group_rect } };
        cold.group_rect = if n.vis.tracks_hover_paint() || n.vis_flags.hover_group() {
            let (w, h) = env.geom.size(n);
            super::verify::shift_group_rect(scene_access::presented_at(scene_access::SceneReadCtx::from_geom(env.tree, env.geom, env.scene), node.idx, n.id).unwrap().rect, node.old_off, [w, h], node.row_h, node.s, cold.group_hidden.then_some(ent_gr))
        } else { ent_gr };
    }
    if env.sp.fade_origin_changed { (cold.fade_origin, cold.paint_fade_origin) = (env.sp.outer_fade_origin, env.sp.outer_paint_fade_origin); }
    if node.shift_node_round { shift::layers::shift_rounded_mask(&mut cold.rounded, env.sp.shift_x, env.sp.shift_y); }
    if node.shift_contain_x {
        cold.snap_steady[0] = shift::shift_offset(cold.snap_steady[0], env.sp.ddx, node.s, node.pow2);
        cold.snap_contain[0] = shift::shift_offset(cold.snap_contain[0], env.sp.ddx, node.s, node.pow2);
    }
    if node.sp_changed { cold.snap_parent = node.new_sp; }
    intern_cold(env.tree, env.inh_scratch, env.inh_cold, node.idx, &cold)
}

#[cold] #[inline(never)] fn store_clip_pair(tree: &types::TreeState, (inh_scratch, inh_clips, inh_cold): ClipTables<'_>, idx: usize, h: &mut Inh, parent_cid: u16, (c, pc): ([f32; 4], [f32; 4])) {
    let has_spill = h.cold != 0 && inh_cold[h.cold as usize - 1].clip_spill.is_some();
    if !has_spill && let Some(cid) = inh::store_inh_clips_inline(inh_clips, parent_cid, c, pc) { h.clip_id = cid; return; }
    let mut cur_cold = if h.cold == 0 { InhCold::DEFAULT } else { inh_cold[h.cold as usize - 1] };
    h.clip_id = inh::store_inh_clips_into(inh_clips, parent_cid, c, pc, &mut cur_cold);
    if has_spill || h.clip_id == inh::CLIP_OVERFLOW { h.cold = intern_cold(tree, inh_scratch, inh_cold, idx, &cur_cold); }
}

#[cold] #[inline(never)] pub(super) fn patch_and_store_clips(tree: &types::TreeState, (inh_scratch, inh_clips, inh_cold): ClipTables<'_>, k: &PaintKeep, h: &mut Inh, (sp, old_h, new_drawn, s): (&shift::ShiftPlan, &Inh, [f32; 4], f32), (d, idx, parent_cid, has_clip, in_layer): (usize, usize, u16, bool, bool)) {
    let pair = if sp.mode == shift::ShiftMode::Visible {
        let (mut c, mut pc) = k.prev_inh_clips_of(old_h);
        patch_visible_clips_xy(&mut c, &mut pc, sp, has_clip, in_layer);
        (c, pc)
    } else {
        let n = tree.node(idx);
        let (lc, mut pc) = if d == 0 { (sp.outer_clip, sp.outer_paint_clip) } else { inh::resolve_inh_clips(&inh_scratch[n.parent().unwrap()], inh_clips, inh_cold) };
        if let Some(axes) = if n.vis.clip_radius.is_some() || n.vis.clip_corners.is_some() { Some(crate::el::ClipAxes::Both) } else { n.clip_axes() } {
            pc = axes.intersect(pc, [new_drawn[0] * s, new_drawn[1] * s, (new_drawn[0] + new_drawn[2]) * s, (new_drawn[1] + new_drawn[3]) * s]);
        }
        (intersect(lc, pc), pc)
    };
    store_clip_pair(tree, (inh_scratch, inh_clips, inh_cold), idx, h, parent_cid, pair);
}

#[cold] #[inline(never)] pub(super) fn remap_clip_id(tree: &types::TreeState, tables: ClipTables<'_>, prev_clips: &[([f32; 4], [f32; 4])], h: &mut Inh, (idx, parent_cid, old_cid): (usize, u16, u16), last_clip: &mut (u16, u16)) {
    store_clip_pair(tree, tables, idx, h, parent_cid, prev_clips[(old_cid - 1) as usize]);
    if h.clip_id != inh::CLIP_OVERFLOW { *last_clip = (old_cid, h.clip_id); }
}

#[cold] #[inline(never)] pub(super) fn slow_child_inh_keys(tree: &types::TreeState, (has_sticky, sticky_frame): (bool, &inh::StickyFrameTable), pixel_snap: &state::PixelSnapSlot, idx: usize, (cpinh, cp_cold, cp_clips): (&Inh, &InhCold, ([f32; 4], [f32; 4])), inh_mods: &[inh::InhMod], inh_base: &mut u64) -> u64 {
    let mut cold = *cp_cold;
    cold.first_fade = 1.0;
    let (full, base) = crate::runtime::paint::keep::scan::inh_keys_for_in(tree, has_sticky, sticky_frame, pixel_snap.or_init(), idx, cpinh, inh::resolve_inh_mod(cpinh, inh_mods), cp_clips, &cold, cold.is_default_sans_clip_spill());
    *inh_base = base;
    full
}
