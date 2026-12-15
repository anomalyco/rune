//! Rigid horizontal layout-translation `PaintKeep` reuse (`RUNE-2`), scan-flag propagation,
//! twin-buffer headroom helpers, and offscreen dirty-subtree fast-skip.

use crate::frame::stage::PaintKeepMissReason;
use crate::runtime::paint::build::pose;
use crate::runtime::paint::retained::keep::prev_paint_slices;
use crate::runtime::rect::intersect;

mod offscreen;
mod slack_text;
#[cfg(test)]
mod sticky_tests;

use super::*;
use offscreen::{offscreen_node_rect_px, offscreen_still_hidden_x};
use slack_text::{SlackTextPatch, check_slack_text_leaf};

const MAX_STACK_DEPTH: usize = 64;

impl PaintRec {
    #[inline(always)]
    pub(super) fn layout_vis(self) -> bool { (self.flags & REC_FLAG_LAYOUT_VIS) != 0 }
    #[inline(always)]
    pub(super) fn set_layout_vis(&mut self, ok: bool) { if ok { self.flags |= REC_FLAG_LAYOUT_VIS; } else { self.flags &= !REC_FLAG_LAYOUT_VIS; } }
}

/// Ensures `now` has room for `was_len` plus refill slack (`1.125×` below `128 KiB`, `1.25×` quarter-octave above).
#[inline]
pub(in crate::runtime::paint) fn reserve_twin_headroom<T>(now: &mut Vec<T>, was_len: usize, floor: usize) {
    if was_len == 0 { return; }
    let low = was_len.saturating_add((was_len >> 5).max((floor >> 2).min(16)));
    if now.capacity() < low {
        let target = headroom_for::<T>(was_len, floor);
        if target > now.capacity() { let _res = now.try_reserve_exact(target - now.len()); }
    }
}

/// Swaps `now` and `was`, optionally clears `now`, and reserves `headroom_for` for `was.len()`.
pub(super) fn swap_twin<T>(now: &mut Vec<T>, was: &mut Vec<T>, clear: bool, floor: usize) {
    std::mem::swap(now, was);
    if clear { now.clear(); }
    reserve_twin_headroom(now, was.len(), floor);
}

#[cold]
#[inline(never)]
pub(super) fn clear_layout_cand(scan_flags: &mut [u8]) { for f in scan_flags { *f &= !SCAN_LAYOUT_CAND; } }

/// Propagates missing `SCAN_CLEAN` and `SCAN_LAYOUT_CAND` bits bottom-up across `0..n`.
pub(super) fn propagate_scan_flags(same_topo_and_end: bool, nodes: &[Node], prev: &[PaintRec], old: &[u32], end: &[u32], flags: &mut [u8]) {
    const PAIR: u8 = SCAN_CLEAN | SCAN_LAYOUT_CAND;
    let n = nodes.len();
    if same_topo_and_end {
        for i in (0..n).rev() {
            #[cfg(debug_assertions)]
            debug_assert_eq!(prev[i].end, end[i]);
            let clear = !flags[i] & PAIR;
            if clear != 0 && let Some(p) = nodes[i].parent() { flags[p] &= !clear; }
        }
        return;
    }
    for i in (0..n).rev() {
        let o = old[i];
        if (flags[i] & PAIR) != 0 && prev[o as usize].end - o != end[i] - i as u32 { flags[i] &= !PAIR; }
        if let Some(p) = nodes[i].parent() {
            let up = (i - p) as u32;
            let same_slot = o != NONE && prev[o as usize].up == up && old[p] != NONE && o >= up && o - up == old[p];
            let clear = if same_slot { !flags[i] & PAIR } else { PAIR };
            if clear != 0 { flags[p] &= !clear; }
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct LayoutShiftPlan {
    pub(super) sp: shift::ShiftPlan,
    pub(super) entering_snap_parent: Option<pixel_snap::Parent>,
    pub(super) entering_steps: bool,
    pub(super) entering_dx: f32,
    pub(super) entering_rigid_x: f32,
    pub(super) entering_in_scroll: bool,
    pub(super) slack_text: Option<SlackTextPatch>,
    pub(super) outline_x_rebase: Option<(f32, f32, f32)>,
}

/// Rebases a copied unscaled Windfoil outline glyph (`KIND_GLYPH && radii[3] == 1.0`) from
/// `(prev_ox, cur_ox, d_int)` to match `push_outline` bit-for-bit across both quarter-pixel and
/// 1/60-pixel CoreText subpixel quantization.
#[inline]
pub(super) fn rebase_outline_glyph_x(q: &mut Instance, src: &Instance, prev_ox: f32, cur_ox: f32, d_int: f32) {
    if src.params[1] == crate::render::KIND_GLYPH && src.radii[3] == 1.0 {
        let raw_pen = src.radii[0] - prev_ox;
        let mut pen_i = raw_pen.floor();
        let mut subpx = ((raw_pen - pen_i) * 60.0).round();
        if subpx >= 60.0 {
            pen_i += 1.0;
            subpx = 0.0;
        }
        q.radii[0] = ((pen_i + d_int) + subpx / 60.0) + cur_ox;
        q.rect[0] = ((src.rect[0] - prev_ox).round() + d_int) + cur_ox;
    }
}

#[inline(always)]
pub(super) fn expected_drawn_x(old_x: f32, ddx: f32, s: f32, pow2: bool) -> f32 { if pow2 { old_x + ddx } else { (grid(old_x + ddx, s) * s) / s } }
#[inline(always)]
pub(super) fn shift_pt_x(old_x: f32, ddx: f32, s: f32, pow2: bool) -> f32 { if pow2 { old_x + ddx } else { grid(old_x + ddx, s) } }
#[inline(always)]
fn drawn_to_rx(d: [f32; 4], s: f32) -> [f32; 2] { [grid(d[0], s) * s, grid(d[0] + d[2], s) * s] }
#[inline(always)]
fn has_open_edge(clip: [f32; 4]) -> bool { clip.iter().any(|e| e.abs() >= reclip::OPEN_EDGE) }

#[inline(always)]
fn inh_scalars_eq(a: &Inh, am: &inh::InhMod, b: &Inh, bm: &inh::InhMod) -> bool {
    let eq = |x: f32, y: f32| x.to_bits() == y.to_bits() && !x.is_nan();
    eq(a.opacity, b.opacity) && am.eq_bits(bm)
        && eq(a.dx, b.dx) && eq(a.dy, b.dy)
        && eq(a.rigid[0], b.rigid[0]) && eq(a.rigid[1], b.rigid[1])
        && a.scale_motion == b.scale_motion && a.flags == b.flags
}

#[inline(always)]
fn cold_eq_modulo_layout(cur: &InhCold, old: &InhCold) -> bool {
    let (mut a, mut b) = (*cur, *old);
    (a.snap_parent, b.snap_parent, a.group_rect, b.group_rect) = (None, None, inh::DEFAULT_GROUP_RECT, inh::DEFAULT_GROUP_RECT);
    (a.fade_origin, b.fade_origin, a.paint_fade_origin, b.paint_fade_origin) = (NO_CLIP, NO_CLIP, NO_CLIP, NO_CLIP);
    a.eq_sans_clip_spill(&b)
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn glide_by_x(
    rt: &RuntimeCore, n: &Node, p: &rune_motion::Presented, rest_key: rune_motion::Rect,
    cur_r_x: [f32; 2], prev_r_x: [f32; 2], dx: f32, ddx: f32, in_scroll: bool, s: f32, pow2: bool,
) -> Option<([f32; 2], [f32; 2])> {
    if rest_key.y.to_bits() != p.rect.y.to_bits() || rest_key.h.to_bits() != p.rect.h.to_bits() { return None; }
    if in_scroll {
        let ((exact, y0_raw, _), (exact_rest, rest_y64)) = (rt.scene.exact_scroll_pose(n.id)?, rt.scene.exact_rest_with_y_f64(n.id)?);
        if exact_rest.h.to_bits() != exact.h.to_bits() || rest_y64.to_bits() != y0_raw.to_bits() { return None; }
        let (rx0, mut rx1, tx) = (rest_key.x + dx, rest_key.x + rest_key.w + dx, grid(exact_rest.w, s));
        if ((rx1 - rx0) - tx).abs() * s < 1.0 / 32.0 { rx1 = rx0 + tx; }
        let rx = [grid(rx0, s) * s, grid(rx1, s) * s];
        return Some(([cur_r_x[0] - rx[0], cur_r_x[1] - rx[1]], [prev_r_x[0] - rx[0], prev_r_x[1] - rx[1]]));
    }
    let (pe, re) = (p.rect.edges(), rest_key.edges());
    let (px0, px1) = if pow2 { (pe[0] - ddx, pe[2] - ddx) } else { (grid(pe[0] - ddx, s), grid(pe[2] - ddx, s)) };
    Some(([(pe[0] - re[0]) * s, (pe[2] - re[2]) * s], [(px0 - re[0]) * s, (px1 - re[2]) * s]))
}

/// Evaluates one visible node's `(shift_x, out_snap_parent, is_gliding, outline_x_rebase)`.
#[allow(clippy::too_many_arguments)]
fn eval_node_snap_x(
    rt: &RuntimeCore, n: &Node, p: &rune_motion::Presented, cur_r_x: [f32; 2], prev_r_x: [f32; 2],
    old_sp: Option<pixel_snap::Parent>, ent_sp: Option<pixel_snap::Parent>, steps: bool, old_flags: u16,
    (dx, ddx, ddx_px, rigid_x, eff_shift_x): (f32, f32, f32, f32, f32), in_scroll: bool, s: f32, pow2: bool,
) -> Option<(f32, Option<pixel_snap::Parent>, bool, Option<(f32, f32, f32)>)> {
    let anim = p.flags & (rune_motion::flags::ANIMATED | rune_motion::flags::ANCESTOR_ANIMATED) != 0;
    match if anim && !steps { rt.scene.rest(n.id) } else { None } {
        None => {
            if rt.paint.pixel_snap.node_gliding(n.id) || ent_sp.is_some_and(|sp| sp.left_moving())
                || ddx_px != ddx_px.trunc() || (old_flags & shift::HAS_OUTLINE_GLYPH) != 0
                || (prev_r_x[0] + ddx_px).to_bits() != cur_r_x[0].to_bits() || (prev_r_x[1] + ddx_px).to_bits() != cur_r_x[1].to_bits()
            { return None; }
            Some((ddx_px, old_sp.map(|sp| sp.translate_rest_x(ddx_px, ddx_px)), false, None))
        }
        Some(rest_key) => {
            let (by_x, prev_by_x) = glide_by_x(rt, n, p, rest_key, cur_r_x, prev_r_x, dx, ddx, in_scroll, s, pow2)?;
            let pv = rt.paint.pixel_snap.preview_kept_x_glide(n.id, rest_key.edges(), cur_r_x, prev_r_x, by_x, prev_by_x, rigid_x, eff_shift_x, ent_sp, !n.in_flow())?;
            let mut outline_rebase = None;
            if let Some(spec) = n.text() {
                let ox = pv.out_x[0] - pv.out_x[0].round();
                if (old_flags & shift::HAS_OUTLINE_GLYPH) != 0 {
                    let prev_ox = pv.prev_out_x[0] - pv.prev_out_x[0].round();
                    let d_int = pv.out_x[0].round() - pv.prev_out_x[0].round();
                    if !rt.text.draws_outline_glides() || n.input.is_some()
                        || ox.abs() < 1.0 / 256.0 || prev_ox.abs() < 1.0 / 256.0 || !d_int.is_finite()
                    { return None; }
                    let flow = n.text_layout()?.view();
                    let raw_ins = rt.tree.tables.node_inset(n);
                    let (ins0, ins2) = (raw_ins[0] * s, raw_ins[2] * s);
                    let tw = crate::runtime::text_width(flow.full_width());
                    let prev_rest = crate::runtime::commit::text_layout::text_x_flow(
                        spec, pv.prev_out_x[0] + pv.exact_off_x + ins0, pv.prev_out_x[1] + pv.exact_off_x - ins2, tw, flow, 1.0,
                    ) - prev_ox;
                    let cur_rest = crate::runtime::commit::text_layout::text_x_flow(
                        spec, pv.out_x[0] + pv.exact_off_x + ins0, pv.out_x[1] + pv.exact_off_x - ins2, tw, flow, 1.0,
                    ) - ox;
                    if (prev_rest + d_int).to_bits() != cur_rest.to_bits() { return None; }
                    outline_rebase = Some((prev_ox, ox, d_int));
                }
                if (old_flags & shift::HAS_ATLAS_GLYPH) != 0
                    && (pv.shift_x != pv.shift_x.trunc() || (rt.text.draws_outline_glides() && ox.abs() >= 1.0 / 256.0))
                { return None; }
            }
            Some((pv.shift_x, old_sp.map(|sp| sp.advance_glide_x([cur_r_x[0] - rigid_x, cur_r_x[1] - rigid_x], [pv.out_x[0] - eff_shift_x, pv.out_x[1] - eff_shift_x], pv.left)), true, outline_rebase))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn visible_safe_bounds_x(
    sr: shift::ShiftRec, pcold: &InhCold, (prev_vp, cur_vp): ([f32; 4], [f32; 4]),
    (old_c, old_pc): ([f32; 4], [f32; 4]), (new_c, vis_clip): ([f32; 4], [f32; 4]),
    (old_fo, old_pfo): ([f32; 4], [f32; 4]), (clip_changed, fade_changed, edges): (bool, bool, u8),
    (ddx_px, shift_x): (f32, f32), slack_text: Option<SlackTextPatch>,
) -> bool {
    let vp_changed = prev_vp.map(f32::to_bits) != cur_vp.map(f32::to_bits);
    if vp_changed && (!(prev_vp[2] > prev_vp[0] && prev_vp[3] > prev_vp[1]) || !(cur_vp[2] > cur_vp[0] && cur_vp[3] > cur_vp[1])) { return false; }
    let mut new_safe = intersect(intersect(new_c, vis_clip), cur_vp);
    let mut old_safe = if clip_changed { reclip::safe_with_old(prev_vp, old_c, old_pc) } else if vp_changed { intersect(intersect(new_c, vis_clip), prev_vp) } else { new_safe };
    new_safe = reclip::inset_fade_safe(reclip::inset_fade_safe(new_safe, pcold.paint_fade, pcold.paint_fade_origin), pcold.fade, pcold.fade_origin);
    let (fo, pfo) = if fade_changed { (old_fo, old_pfo) } else { (pcold.fade_origin, pcold.paint_fade_origin) };
    old_safe = reclip::inset_fade_safe(reclip::inset_fade_safe(old_safe, pcold.paint_fade, pfo), pcold.fade, fo);
    if let Some((mask, radii)) = pcold.rounded {
        let e = radii.map(crate::render::corner_extent);
        for safe in [&mut old_safe, &mut new_safe] {
            (safe[0], safe[2]) = (safe[0].max(mask[0] + e[0].max(e[3])), safe[2].min(mask[2] - e[1].max(e[2])));
            if (edges & 0b1010) != 0 { (safe[1], safe[3]) = (safe[1].max(mask[1] + e[0].max(e[1])), safe[3].min(mask[3] - e[2].max(e[3]))); }
        }
    }
    let inside = |b: [f32; 4], safe: [f32; 4]| {
        !(b[0] < safe[0] + 3.0 || b[2] > safe[2] - 3.0
            || ((edges & 0b0010) != 0 && b[1] < safe[1] + 3.0)
            || ((edges & 0b1000) != 0 && b[3] > safe[3] - 3.0))
    };
    if let Some(sw) = slack_text {
        return inside(sr.bounds, old_safe)
            && inside(sw.new_bounds, new_safe)
            && sw.inst_bounds.is_none_or(|ib| inside(ib, old_safe) && inside(ib, new_safe));
    }
    !(sr.bounds[0] < old_safe[0] + 3.0 || sr.bounds[0] + ddx_px.min(shift_x) < new_safe[0] + 3.0
        || sr.bounds[2] > old_safe[2] - 3.0 || sr.bounds[2] + ddx_px.max(shift_x) > new_safe[2] - 3.0
        || ((edges & 0b0010) != 0 && (sr.bounds[1] < old_safe[1] + 3.0 || sr.bounds[1] < new_safe[1] + 3.0))
        || ((edges & 0b1000) != 0 && (sr.bounds[3] > old_safe[3] - 3.0 || sr.bounds[3] > new_safe[3] - 3.0)))
}

#[allow(clippy::too_many_arguments)]
fn plan_layout_shift(
    rt: &RuntimeCore, i: usize, o: usize, end: usize, pinh: &Inh,
    pinh_clips: ([f32; 4], [f32; 4]), pcold: &InhCold, inh_full: u64, inh_base: u64,
) -> Option<LayoutShiftPlan> {
    let ((k, len), (r, sr)) = ((&rt.paint.keep, end - i), (rt.paint.keep.prev[o], rt.paint.keep.prev_shift[o]));
    let (pmod, sr_origin) = (rt.paint.inh_mod_of(pinh), k.prev_origin_of(sr));
    if !r.keep() || r.capture_slot() != 0 || r.end as usize - o != len || sr.contain != 0
        || rt.paint.is_capturing_retained() || rt.paint.is_snapshot()
        || pmod.scale != 1.0 || pinh.scale_motion != ScaleMotion::Still || pmod.turn != 0
        || pinh.in_cache() || pinh.skip_paint() || pinh.anchor_hidden() || pinh.snap_off() || pinh.snap_shifted()
        || pcold.snap_layer != 0 || pcold.anchor != pcold.anchor_to || pcold.snap_contain != [0.0; 2]
        || pcold.snap_steady != [0.0; 2] || pcold.cover != [0.0; 2] || pcold.press_off_by != [0.0; 2]
        || pcold.snap_offset != [0.0; 2] || pcold.rigid_gliding != [false; 2] || pcold.rigid_corr != [0.0; 2]
        || pcold.growth_bottom.is_some() || pcold.first_fade != 1.0
        || !pcold.scroll_dy_err.is_finite() || !pcold.scroll_rigid_err.is_finite() || !pcold.snap_phase_err.is_finite()
        || !shift::f32_same(pinh.dx, sr_origin[0]) || !shift::f32_same(pinh.dy, sr_origin[1])
        || !shift::f32_same(pinh.rigid[0], sr_origin[2]) || !shift::f32_same(pinh.rigid[1], sr_origin[3])
    { return None; }
    let parent = rt.tree.nodes[i].parent();
    if let Some(p) = parent && (rt.paint.self_origin_delta.get(p).is_some_and(|&v| v != ([0.0; 2], [0.0; 2])) || rt.paint.offset_snap_now.get(p).is_some_and(Option::is_some)) { return None; }
    let sticky_band = |sf: [f32; 8]| {
        [sf[0], sf[1], f32::NEG_INFINITY, f32::INFINITY, sf[4], sf[5], f32::NEG_INFINITY, f32::INFINITY]
    };
    let (pinh_clip, vis_clip) = pinh_clips;
    let (old_outer_clip, old_outer_paint_clip, old_ent, exp_sticky_band) = match parent {
        Some(p) => {
            let po = k.old[p];
            if po == NONE { return None; }
            let ph = k.inh[po as usize];
            let ocold = ph.cold.checked_sub(1).map_or(&InhCold::DEFAULT, |c| &k.inh_cold[c as usize]);
            if !inh_scalars_eq(pinh, pmod, &ph, k.prev_inh_mod_of(&ph)) || ocold.first_fade != 1.0 || !cold_eq_modulo_layout(pcold, ocold) { return None; }
            // Non-scroll, non-ancestor descendants inherit only the enclosing viewport band
            // `[up[0], up[1], -inf, +inf, up[4], up[5], -inf, +inf]` (see `set_from_parent_band`).
            let cur_band = rt.tree.has_sticky.then(|| sticky_band(rt.scroll.sticky_frame[p]));
            if let Some(cb) = cur_band
                && sticky_band(k.sticky_frame[po as usize]).map(f32::to_bits) != cb.map(f32::to_bits)
            {
                return None;
            }
            let (oc, opc) = k.prev_inh_clips_of(&ph);
            (oc, opc, ocold, cur_band)
        }
        None => {
            let root = rt.root_inh();
            if !inh_scalars_eq(pinh, pmod, &root, &inh::InhMod::DEFAULT) || !cold_eq_modulo_layout(pcold, &InhCold::DEFAULT) { return None; }
            (pinh_clip, vis_clip, &InhCold::DEFAULT, rt.tree.has_sticky.then_some(crate::runtime::scroll::sticky::UNBOUNDED))
        }
    };
    let (s, pow2) = (rt.env.scale, shift::is_pow2_scale(rt.env.scale));
    if !s.is_finite() || s <= 0.0 { return None; }
    let p0 = rt.scene.presented(rt.tree.nodes[i].id)?;
    let (rect_pt0, sr0) = offscreen_node_rect_px(&p0, &rt.tree.nodes[i], pinh.dx, pinh.dy, rt.paint.row_h_at(i), s);
    let (cur_drawn0, old_drawn0) = ([sr0[0] / s, sr0[1] / s, (sr0[2] - sr0[0]) / s, (sr0[3] - sr0[1]) / s], k.drawn[o]);
    if cur_drawn0[1].to_bits() != old_drawn0[1].to_bits() || cur_drawn0[3].to_bits() != old_drawn0[3].to_bits() { return None; }
    let (ddx, ddx_px, slack_text) = if len == 1
        && cur_drawn0[0].to_bits() == old_drawn0[0].to_bits()
        && cur_drawn0[2].to_bits() != old_drawn0[2].to_bits()
    {
        let patch = check_slack_text_leaf(rt, i, r, sr, &p0, rect_pt0, old_drawn0, cur_drawn0, sr0, pinh, pcold, old_ent.snap_parent, s)?;
        (0.0f32, 0.0f32, Some(patch))
    } else {
        let ddx = if pow2 { cur_drawn0[0] - old_drawn0[0] } else { grid(cur_drawn0[0] - old_drawn0[0], s) };
        let (ddx_px, max_mag) = (ddx * s, if pow2 { 65536.0 } else { 8192.0 });
        if cur_drawn0[2].to_bits() != old_drawn0[2].to_bits() || !ddx.is_finite() || ddx == 0.0 || grid(ddx, s) != ddx
            || !ddx_px.is_finite() || ddx.abs() >= max_mag || cur_drawn0[0].abs() >= max_mag || old_drawn0[0].abs() >= max_mag
            || !((sr.cull[0] > 0.0 && sr.cull[0] + ddx_px > 0.0) || (sr.cull[2] < 0.0 && sr.cull[2] + ddx_px < 0.0))
        { return None; }
        (ddx, ddx_px, None)
    };
    let (clip_edges, (old_gr, old_fo, old_pfo)) = (reclip::changed_edges(old_outer_clip, pinh_clip, old_outer_paint_clip, vis_clip), (old_ent.group_rect, old_ent.fade_origin, old_ent.paint_fade_origin));
    let (clip_changed, fade_edges) = (clip_edges != 0, reclip::fade_origin_changed_edges(old_fo, pcold.fade_origin, old_pfo, pcold.paint_fade_origin));
    let fade_changed = fade_edges != 0;
    if ((clip_changed || fade_changed) && reclip::blocked_by_sticky(rt, i))
        || (rt.tree.has_sticky && rt.scroll.holding() && rt.scroll.requests.keeps().any(|kp| kp.hold.as_ref().is_some_and(|h| rt.tree.index_of_path(&h.path).is_none_or(|hi| { let he = k.end.get(hi).copied().unwrap_or(hi as u32 + 1) as usize; (i <= hi && hi < end) || (hi <= i && i < he) }))))
    { return None; }
    let group_rect_moved = pcold.group_rect.map(f32::to_bits) != old_gr.map(f32::to_bits);
    if pcold.group_rect != [old_gr[0] + ddx, old_gr[1], old_gr[2] + ddx, old_gr[3]] && (pcold.group_hidden || (sr.flags & shift::INNER_GROUP_HIDDEN) != 0) { return None; }
    let ((prev_vp, cur_vp), is_visible, non_pow2_hits) = ((k.prev_vp, k.vp), (sr.flags & shift::ANY_SEEN) != 0, !pow2 && (r.range_mask & RANGE_HIT_ANY) != 0);
    let vp_edges = reclip::changed_edges(prev_vp, cur_vp, prev_vp, cur_vp);
    if (vp_edges != 0 && !pow2 && slack_text.is_none()) || (is_visible && !r.layout_vis())
        || (non_pow2_hits && ((r.range_mask & RANGE_OVERLAY) != 0 || rt.tree.has_hover_scale || rt.tree.has_group_scale || pcold.group_hidden || (sr.flags & shift::INNER_GROUP_HIDDEN) != 0))
    { return None; }

    let (store, has_tracks, rigid_x) = (rt.scene.store(), rt.scene.store().track_len() > 0, pixel_snap::quantize_px(pinh.rigid[0] * s));
    let (eff_shift_x, mut depth, mut common_shift_x, mut any_gliding, mut common_outline_rebase) = ((rigid_x + 0.5).floor(), 0usize, None::<f32>, false, None::<(f32, f32, f32)>);
    let mut stack = [(0usize, None::<pixel_snap::Parent>, false, 1.0f32, 0.0f32); MAX_STACK_DEPTH];
    for d in 0..len {
        let (j, old_j, n) = (i + d, o + d, &rt.tree.nodes[i + d]);
        if store.is_node_animating(n.id) || store.get(n.id, prop::OFFSET).is_some()
            || pose::size_frac(&rt.scene, n) != [None, None] || rt.paint.row_dy_at(j) != 0.0
            || rt.paint.row_dy_exact_at(j) != 0.0 || rt.paint.row_phase_pt_at(j) != 0.0
            || n.above.is_some() || n.sticky.is_some() || n.scroll.is_some() || n.vis_flags.no_pixel_snap()
            || (rt.tree.has_sticky
                && (rt.scroll.sticky_frame.is_ancestor(j)
                    || exp_sticky_band.is_some_and(|band| {
                        k.sticky_frame[old_j].map(f32::to_bits) != band.map(f32::to_bits)
                    })))
            || n.vis.cold.get().is_some_and(|vc| vc.paint_contain.is_some()) || pose::interaction_scale(&rt.scene, n) != 1.0
            || (n.vis.tracks_press() && rt.scene.get(n.id, P_PRESS).unwrap_or(0.0) != 0.0)
            || (non_pow2_hits && n.text().and_then(|t| t.cold.get()).is_some_and(|tc| !tc.links.is_empty() || !tc.helps.is_empty() || !tc.line_layouts.is_empty() || tc.pills.iter().any(|p| p.bare.as_deref().is_some_and(|b| b.help.is_some()))))
            || (has_tracks && (store.get(n.id, P_BRIGHTNESS).is_some_and(|b| (b - n.vis.brightness).abs() > 1e-6)
                || store.get(n.id, P_ROTATE_X).is_some_and(|v| v.is_finite() && v != 0.0) || store.get(n.id, P_ROTATE_Y).is_some_and(|v| v.is_finite() && v != 0.0)
                || (n.handlers.get().is_some_and(|h| h.press_offset.is_some()) && (store.get(n.id, P_PRESS_OX).unwrap_or(0.0) != 0.0 || store.get(n.id, P_PRESS_OY).unwrap_or(0.0) != 0.0))))
        { return None; }
        let (ent_sp, ent_steps, ent_op, ent_grp) = if d == 0 { (pcold.snap_parent, pinh.snap_steps(), pinh.opacity, pmod.group) } else {
            let pr = n.parent()?;
            while depth > 0 && stack[depth - 1].0 != pr { depth -= 1; }
            if depth == 0 { return None; }
            let t = stack[depth - 1];
            (t.1, t.2, t.3, t.4)
        };
        let p = if d == 0 { p0 } else { rt.scene.presented(n.id)? };
        let row_h = rt.paint.row_h_at(j);
        if (row_h >= 0.0 && (row_h.to_bits() != p.rect.h.to_bits() || rt.paint.row_mask_at(j) >= 0.0))
            || p.phase != rune_motion::Phase::Present || p.blur != 0.0 || p.transform.rotate != 0.0 || p.transform.scale.x != 1.0 || !p.mask.is_none()
        { return None; }
        let (old_h, old_drawn) = (k.inh[old_j], k.drawn[old_j]);
        let old_c = old_h.cold.checked_sub(1).map_or(&InhCold::DEFAULT, |c| &k.inh_cold[c as usize]);
        let eff_op = (p.opacity * group_factor(&rt.scene, rt.kbd.focus.keyboard(), rt.kbd.focus.path(), n, group_lit(&rt.scene, n, ent_grp)) * ent_op).clamp(0.0, 1.0);
        let next_grp = if n.vis.tracks_hover_paint() || n.vis_flags.hover_group() { rt.scene.get(n.id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0) } else { ent_grp };
        if eff_op.to_bits() != old_h.opacity.to_bits() || next_grp.to_bits() != k.prev_inh_mod_of(&old_h).group.to_bits() { return None; }
        let (cur_drawn, cur_r_x) = if d == 0 { (cur_drawn0, [sr0[0], sr0[2]]) } else {
            let (_, sr_j) = offscreen_node_rect_px(&p, n, pinh.dx, pinh.dy, row_h, s);
            ([sr_j[0] / s, sr_j[1] / s, (sr_j[2] - sr_j[0]) / s, (sr_j[3] - sr_j[1]) / s], [sr_j[0], sr_j[2]])
        };
        if slack_text.is_some() {
            let anim = p.flags & (rune_motion::flags::ANIMATED | rune_motion::flags::ANCESTOR_ANIMATED) != 0;
            if old_c.snap_parent.is_some() || !k.seen.get(old_j).copied().unwrap_or(false)
                || (anim && !ent_steps && rt.scene.rest(n.id).is_some())
            { return None; }
            common_shift_x = Some(0.0);
        } else {
            if cur_drawn[1].to_bits() != old_drawn[1].to_bits() || cur_drawn[2].to_bits() != old_drawn[2].to_bits()
                || cur_drawn[3].to_bits() != old_drawn[3].to_bits() || cur_drawn[0].to_bits() != expected_drawn_x(old_drawn[0], ddx, s, pow2).to_bits()
            { return None; }
            let (steps, mut out_sp) = (ent_steps || n.vis.cold.get().is_some_and(|c| c.motion_snaps), old_c.snap_parent);
            if is_visible {
                if !k.seen.get(old_j).copied().unwrap_or(false) {
                    if rt.paint.pixel_snap.node_gliding(n.id) || out_sp.is_some() || (k.prev_shift[old_j].flags & shift::ANY_SEEN) != 0 { return None; }
                    let (nc, pc) = (k.prev_shift[old_j].cull, if d == 0 { vis_clip } else { k.prev_inh_clips_of(&k.inh[o + (n.parent().unwrap() - i)]).1 });
                    let (x_lo, x_hi, eff_pc) = if pc == old_outer_paint_clip { (nc[0] + ddx_px.min(0.0), nc[2] + ddx_px.max(0.0), [pc[0].min(vis_clip[0]), pc[1].min(vis_clip[1]), pc[2].max(vis_clip[2]), pc[3].max(vis_clip[3])]) } else { (nc[0], nc[2], pc) };
                    if !(nc[3] < eff_pc[1] - 3.0 || nc[1] > eff_pc[3] + 3.0 || x_hi < eff_pc[0] - 3.0 || x_lo > eff_pc[2] + 3.0) { return None; }
                } else {
                    if (k.prev_shift[old_j].flags & shift::HAS_OUTLINE_GLYPH) != 0
                        && n.vis.cold.get().is_some_and(|c| c.shape.is_some() || c.shape_builder.is_some())
                    { return None; }
                    let (sx, next_sp, gl, orb) = eval_node_snap_x(rt, n, &p, cur_r_x, drawn_to_rx(old_drawn, s), out_sp, ent_sp, steps, k.prev_shift[old_j].flags, (pinh.dx, ddx, ddx_px, rigid_x, eff_shift_x), pcold.in_scroll, s, pow2)?;
                    (out_sp, any_gliding) = (next_sp, any_gliding | gl);
                    if let Some(prev_sx) = common_shift_x { if prev_sx.to_bits() != sx.to_bits() { return None; } } else { common_shift_x = Some(sx); }
                    if let Some(rb) = orb {
                        if let Some(prb) = common_outline_rebase {
                            if prb.0.to_bits() != rb.0.to_bits() || prb.1.to_bits() != rb.1.to_bits() || prb.2.to_bits() != rb.2.to_bits() { return None; }
                        } else { common_outline_rebase = Some(rb); }
                    }
                }
            }
            if j + 1 < end && rt.tree.nodes[j + 1].parent() == Some(j) {
                if depth >= MAX_STACK_DEPTH { return None; }
                stack[depth] = (j, out_sp, steps, eff_op, next_grp);
                depth += 1;
            }
        }
    }
    let shift_x = common_shift_x.unwrap_or(ddx_px);
    if !shift_x.is_finite() { return None; }
    // Verify entering `snap_parent` translated identically with the child subtree (slack-width text
    // leaves already verified snapped origin invariance directly against `old_ent.snap_parent`).
    if slack_text.is_none() {
        let ent_sp_ok = match (old_ent.snap_parent, pcold.snap_parent) {
            (None, None) => true,
            (Some(old_sp), Some(cur_sp)) if !is_visible => cur_sp.eq_bits(&old_sp.translate_rest_x(ddx_px, shift_x)) || old_sp.matches_gliding_x(&cur_sp, ddx_px, shift_x),
            (Some(old_sp), Some(cur_sp)) if any_gliding => old_sp.matches_gliding_x(&cur_sp, ddx_px, shift_x),
            (Some(old_sp), Some(cur_sp)) => cur_sp.eq_bits(&old_sp.translate_rest_x(ddx_px, shift_x)) || {
                let old_rx = drawn_to_rx(old_drawn0, s);
                let (old_ra, old_rb) = (pixel_snap::quantize_px(old_rx[0] - rigid_x), pixel_snap::quantize_px(old_rx[1] - rigid_x));
                let (cur_ra, cur_rb) = (pixel_snap::quantize_px(sr0[0] - rigid_x), pixel_snap::quantize_px(sr0[2] - rigid_x));
                !old_sp.left_moving() && !cur_sp.left_moving() && old_sp.same_y_bits(&cur_sp)
                    && pixel_snap::resting(old_sp.rest(), 0, (old_ra, old_rb)).is_none()
                    && pixel_snap::resting(cur_sp.rest(), 0, (cur_ra, cur_rb)).is_none()
            },
            _ => false,
        };
        if !ent_sp_ok { return None; }
    }
    let mode = if !is_visible {
        if !offscreen_still_hidden_x(rt, i, r, sr, vis_clip, cur_vp, vp_edges, fade_changed, ddx_px) { return None; }
        shift::ShiftMode::Offscreen
    } else {
        let (is_int, no_inner) = (shift_x == shift_x.trunc(), (sr.flags & (shift::INNER_CLIP | shift::HAS_LAYER)) == 0);
        if ((sr.flags & shift::HAS_ATLAS_GLYPH) != 0 && !is_int) || ((sr.flags & shift::HAS_UNBOXED_SHAPE) != 0 && (!is_int || !pow2))
            || ((sr.flags & shift::HAS_OUTLINE_GLYPH) != 0 && (!any_gliding || !rt.text.draws_outline_glides() || common_outline_rebase.is_none()))
            || ((sr.flags & shift::INNER_ROUND) != 0 && (sr.flags & shift::HAS_TEXT_FADE) != 0)
            || ((clip_changed || fade_changed) && (reclip::blocked_by_mask_or_fade(pcold, (old_outer_clip, pinh_clip), (old_outer_paint_clip, vis_clip), (old_fo, old_pfo), no_inner)
                || (clip_changed && (sr.flags & (shift::HAS_LAYER | shift::INNER_ROUND)) != 0 && has_open_edge(old_outer_paint_clip))))
            || ((sr.flags & shift::INNER_CLIP) != 0 && ((pcold.rounded.is_some() && ((sr.flags & shift::HAS_LAYER) != 0 || clip_changed)) || ((sr.flags & shift::CLIP_HIT) != 0 && shift_x != ddx_px)))
            || !visible_safe_bounds_x(sr, pcold, (prev_vp, cur_vp), (old_outer_clip, old_outer_paint_clip), (pinh_clip, vis_clip), (old_fo, old_pfo), (clip_changed, fade_changed, clip_edges | fade_edges | vp_edges), (ddx_px, shift_x), slack_text)
        { return None; }
        shift::ShiftMode::Visible
    };
    let sp = shift::ShiftPlan {
        mode, ddx, ddy: 0.0, ddy64: 0.0, ddx_px, ddy_px: 0.0, shift_x, shift_y: 0.0, old_dy: 0.0, new_dy: 0.0, old_rigid_y: 0.0, new_rigid_y: 0.0,
        old_scroll_dy_err: 0.0, new_scroll_dy_err: 0.0, old_scroll_rigid_err: 0.0, new_scroll_rigid_err: 0.0, has_scroll_err: false, recompute_drawn_y: false,
        old_outer_clip, old_outer_paint_clip, outer_clip: pinh_clip, outer_paint_clip: vis_clip, clip_changed, outer_group_rect: pcold.group_rect, group_rect_moved,
        outer_fade_origin: pcold.fade_origin, outer_paint_fade_origin: pcold.paint_fade_origin, fade_origin_changed: fade_changed, inh_base, inh_full, flags: sr.flags,
        contain: 0, contain_x_shifted: false, outer_snap_steady_x: 0.0, outer_snap_contain_x: 0.0, snap_layer: 0, edge_clipped: false,
    };
    Some(LayoutShiftPlan { sp, entering_snap_parent: pcold.snap_parent, entering_steps: pinh.snap_steps(), entering_dx: pinh.dx, entering_rigid_x: pinh.rigid[0], entering_in_scroll: pcold.in_scroll, slack_text, outline_x_rebase: common_outline_rebase })
}

fn patch_visible_clips_x(clip: &mut [f32; 4], paint_clip: &mut [f32; 4], sp: &shift::ShiftPlan, has_clip: bool, in_layer: bool) {
    if in_layer {
        if sp.clip_changed {
            for e in 0..4 {
                if clip[e].to_bits() == sp.old_outer_clip[e].to_bits() { clip[e] = sp.outer_clip[e]; }
                else if has_clip && e % 2 == 0 && clip[e].abs() < reclip::OPEN_EDGE { clip[e] += sp.shift_x; }
            }
        } else if has_clip { shift::layers::shift_clip_against_outer(clip, sp.outer_clip, sp.shift_x, 0.0); }
        shift::layers::shift_open_clip(paint_clip, sp.shift_x, 0.0);
    } else if sp.clip_changed {
        reclip::patch_inh_clips(clip, paint_clip, sp.old_outer_clip, sp.outer_clip, sp.old_outer_paint_clip, sp.outer_paint_clip, has_clip, sp.shift_x, 0.0);
    } else if has_clip {
        shift::layers::shift_clip_against_outer(clip, sp.outer_clip, sp.shift_x, 0.0);
        shift::layers::shift_clip_against_outer(paint_clip, sp.outer_paint_clip, sp.shift_x, 0.0);
    }
}

#[inline(always)]
fn intern_cold(nodes: &[Node], inh_scratch: &[Inh], inh_cold: &mut Vec<InhCold>, idx: usize, val: InhCold) -> u32 {
    if val == InhCold::DEFAULT { return 0; }
    let pc = nodes[idx].parent().map_or(0, |p| inh_scratch[p].cold);
    if pc != 0 && inh_cold.get(pc as usize - 1) == Some(&val) { return pc; }
    let start = inh_cold.len().saturating_sub(8);
    if let Some(off) = inh_cold[start..].iter().rposition(|c| *c == val) { return (start + off) as u32 + 1; }
    inh_cold.push(val);
    inh_cold.len() as u32
}

#[inline(always)]
fn store_clip_pair(nodes: &[Node], paint: &mut super::state::PaintState, idx: usize, h: &mut Inh, parent_cid: u16, c: [f32; 4], pc: [f32; 4]) {
    let has_spill = h.cold != 0 && paint.inh_cold[h.cold as usize - 1].clip_spill.is_some();
    if !has_spill && let Some(cid) = inh::store_inh_clips_inline(&mut paint.inh_clips, parent_cid, c, pc) { h.clip_id = cid; return; }
    let mut cur_cold = if h.cold == 0 { InhCold::DEFAULT } else { paint.inh_cold[h.cold as usize - 1] };
    h.clip_id = inh::store_inh_clips_into(&mut paint.inh_clips, parent_cid, c, pc, &mut cur_cold);
    if has_spill || h.clip_id == inh::CLIP_OVERFLOW { h.cold = intern_cold(nodes, &paint.inh_scratch, &mut paint.inh_cold, idx, cur_cold); }
}

#[inline(always)]
fn fold_child_rec(nodes: &[Node], k: &mut PaintKeep, child: usize, parent: usize) {
    let closed = k.recs[child];
    if !closed.keep() { k.recs[parent].set_keep(false); }
    if !closed.layout_vis() { k.recs[parent].set_layout_vis(false); }
    shift::fold_into_parent(nodes, &mut k.shift, closed, child, parent);
}

/// Reconstructs exact `[x0, x1]` hit bounds matching `build.rs:366-373` + `register_node_hits`
/// bit-for-bit at non-power-of-two DPI scales (preserving `x0 + grid(local.w, s)` right-edge bits).
#[allow(clippy::too_many_arguments)]
#[inline]
pub(super) fn node_hit_x_bounds(
    tree: &types::TreeState, paint: &state::PaintState, scene: &Scene,
    id: NodeId, root_i: usize, outer_clip: [f32; 4], s: f32, for_hit: bool,
) -> Option<[f32; 2]> {
    let &idx = tree.node_index.get(&id)?;
    let (n, h, p) = (&tree.nodes[idx], paint.inh_scratch[idx], scene.presented(id)?);
    let (rect_pt, _) = offscreen_node_rect_px(&p, n, h.dx, h.dy, -1.0, s);
    let (mut x0, mut x1) = if for_hit { ((rect_pt[0] * s) / s, (rect_pt[2] * s) / s) } else { (rect_pt[0], rect_pt[2]) };
    if let Some(pr) = n.parent() {
        let c = if idx == root_i { outer_clip } else { paint.inh_clip_of(&paint.inh_scratch[pr]) };
        (x0, x1) = (x0.max(c[0] / s), x1.min(c[2] / s));
    }
    Some([x0, x1])
}

#[inline]
fn recompute_non_pow2_hits(rt: &mut RuntimeCore, root_i: usize, outer_clip: [f32; 4], bases: KeepBases, s: f32) {
    let (tree, paint, scene) = (&rt.tree, &rt.paint, &rt.scene);
    for (id, rect) in &mut rt.hit.hits[bases[1]..] {
        if let Some([x0, x1]) = node_hit_x_bounds(tree, paint, scene, *id, root_i, outer_clip, s, true) { (rect[0], rect[2]) = (x0, x1); }
    }
    rt.hit.sync_recorded_packed_hit_rects_from(bases[1]);
    for (id, rect) in &mut rt.hit.wheel_hits[bases[2]..] {
        if let Some([x0, x1]) = node_hit_x_bounds(tree, paint, scene, *id, root_i, outer_clip, s, false) { (rect[0], rect[2]) = (x0, x1); }
    }
    for (id, rect, _, _) in &mut rt.hit.help_hits[bases[4]..] {
        if let Some([x0, x1]) = node_hit_x_bounds(tree, paint, scene, *id, root_i, outer_clip, s, false) { (rect[0], rect[2]) = (x0, x1); }
    }
    for (id, rect, _) in &mut rt.hit.drop_hits[bases[5]..] {
        if let Some([x0, x1]) = node_hit_x_bounds(tree, paint, scene, *id, root_i, outer_clip, s, false) { (rect[0], rect[2]) = (x0, x1); }
    }
}

impl RuntimeCore {
    /// Attempts rigid horizontal layout-translation reuse: `Some(Some(len))` copied,
    /// `Some(None)` queued for debug verify, `None` rejected.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn try_keep_layout_shifted(
        &mut self, i: usize, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]),
        pcold_buf: Option<&InhCold>, inh: u64, inh_base: u64, glyph_count: &mut usize,
    ) -> Option<Option<usize>> {
        let (o, end) = (self.paint.keep.old[i] as usize, self.paint.keep.end[i] as usize);
        let plan = plan_layout_shift(self, i, o, end, pinh, pinh_clips, pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh)), inh, inh_base)?;
        let r_imgs = self.paint.keep.prev[o].images(&self.paint.keep.prev_rec_extras);
        let (needs_images, imgs) = (r_imgs[1] > r_imgs[0] && plan.sp.mode == shift::ShiftMode::Visible, r_imgs[0] as usize..r_imgs[1] as usize);
        #[cfg(debug_assertions)]
        if !self.paint.keep.force_copy {
            if needs_images && !self.paint.keep.prev_images[imgs].iter().all(|h| self.images.can_hold(h)) {
                if self.paint.keep.track_reasons { self.paint.keep.bump_pass_miss_reason(PaintKeepMissReason::ImageOrMedia); }
                return Some(None);
            }
            if !(self.paint.keep.verify_span.0..self.paint.keep.verify_span.1).contains(&i) {
                let n = self.tree.nodes.len();
                if self.paint.keep.verify_layout_shift.len() != n { self.paint.keep.verify_layout_shift.resize(n, None); }
                (self.paint.keep.verify[i], self.paint.keep.verify_layout_shift[i], self.paint.keep.verify_span) = (o as u32, Some(plan), (i, end));
                self.paint.keep.kept += end - i;
                #[cfg(test)]
                if plan.slack_text.is_some() { self.paint.keep.last_slack_text_hits += 1; }
            }
            return Some(None);
        }
        if needs_images && !self.images.hold_all(&self.paint.keep.prev_images[imgs]) {
            if self.paint.keep.track_reasons { self.paint.keep.bump_pass_miss_reason(PaintKeepMissReason::ImageOrMedia); }
            return Some(None);
        }
        self.copy_layout_shifted(i, o, end, plan, glyph_count);
        #[cfg(test)]
        if plan.slack_text.is_some() { self.paint.keep.last_slack_text_hits += 1; }
        self.paint.keep.hi = self.paint.keep.hi.max(end);
        Some(Some(end - i))
    }

    fn copy_layout_shifted(&mut self, i: usize, o: usize, end: usize, plan: LayoutShiftPlan, glyph_count: &mut usize) {
        let (s, len, pow2, sp) = (self.env.scale, end - i, shift::is_pow2_scale(self.env.scale), plan.sp);
        let (r, bases) = self.begin_kept_copy(o);
        if sp.mode == shift::ShiftMode::Visible {
            shift::copy_kept_visible(self, r, bases, glyph_count, Some(&sp));
            if (sp.flags & shift::HAS_OUTLINE_GLYPH) != 0 {
                if let Some((prev_ox, cur_ox, d_int)) = plan.outline_x_rebase {
                    let prev_inst = prev_paint_slices(&self.paint, r).instances;
                    for (q, src) in self.instances[bases[0]..].iter_mut().zip(prev_inst) {
                        rebase_outline_glyph_x(q, src, prev_ox, cur_ox, d_int);
                    }
                }
                for j in i..end { if self.tree.nodes[j].text().is_some() { self.text.keep_outline_moving(self.tree.nodes[j].id.0); } }
                self.paint.keep.has_outlines = true;
            }
        }
        self.paint.copy_kept_drawn_scale(i, o, len);
        self.paint.copy_kept_seen(i, o, len);
        let (has_clip, has_layer, has_hover, has_sticky) = ((sp.flags & shift::INNER_CLIP) != 0, (sp.flags & shift::HAS_LAYER) != 0, (sp.flags & shift::INNER_HOVER) != 0, self.tree.has_sticky);
        let (shift_round, rigid_x) = ((sp.flags & shift::INNER_ROUND) != 0 && sp.mode == shift::ShiftMode::Visible, pixel_snap::quantize_px(plan.entering_rigid_x * s));
        let has_mods = !self.paint.keep.inh_mods.is_empty();
        let (eff_shift_x, mut last_cold, mut last_clip, mut last_mod, mut last_sticky) = ((rigid_x + 0.5).floor(), (0u32, 0u32), (0u16, 0u16), (0u32, 0u32), (0u16, 0u16));
        let (mut layer_end, mut round_end, mut depth, mut stack) = (0usize, 0usize, 0usize, [(0usize, None::<pixel_snap::Parent>, false); MAX_STACK_DEPTH]);
        for d in 0..len {
            let (idx, old_idx) = (i + d, o + d);
            if has_layer && (self.paint.keep.prev_shift[old_idx].flags & shift::SELF_LAYER) != 0 { layer_end = layer_end.max((self.paint.keep.prev[old_idx].end as usize).saturating_sub(o)); }
            if shift_round && (self.tree.nodes[idx].vis.clip_radius.is_some() || self.tree.nodes[idx].vis.clip_corners.is_some()) { round_end = round_end.max((self.paint.keep.prev[old_idx].end as usize).saturating_sub(o)); }
            let (ent_sp, ent_steps) = if d == 0 { (plan.entering_snap_parent, plan.entering_steps) } else {
                let pr = self.tree.nodes[idx].parent().unwrap();
                while depth > 0 && stack[depth - 1].0 != pr { depth -= 1; }
                (stack[depth - 1].1, stack[depth - 1].2)
            };
            let old_drawn = self.paint.keep.drawn[old_idx];
            let new_drawn = if let Some(sw) = plan.slack_text {
                [old_drawn[0], old_drawn[1], sw.new_drawn_w, old_drawn[3]]
            } else {
                [expected_drawn_x(old_drawn[0], sp.ddx, s, pow2), old_drawn[1], old_drawn[2], old_drawn[3]]
            };
            self.paint.drawn[idx] = new_drawn;
            let (old_h, steps) = (self.paint.keep.inh[old_idx], ent_steps || self.tree.nodes[idx].vis.cold.get().is_some_and(|c| c.motion_snaps));
            let (mut h, old_cold) = (old_h, old_h.cold);
            if has_mods && h.mod_id != 0 {
                let old_m = h.mod_id;
                h.mod_id = if old_m == last_mod.0 { last_mod.1 } else {
                    let pm = self.tree.nodes[idx].parent().map_or(0, |pr| self.paint.inh_scratch[pr].mod_id);
                    let m = inh::store_inh_mod_in(&mut self.paint.inh_mods, pm, self.paint.keep.inh_mods[old_m as usize - 1]);
                    last_mod = (old_m, m);
                    m
                };
            }
            let old_c = old_cold.checked_sub(1).map_or(InhCold::DEFAULT, |c| self.paint.keep.inh_cold[c as usize]);
            let (mut new_sp, mut sp_changed) = (old_c.snap_parent, false);
            if plan.slack_text.is_none() && sp.mode == shift::ShiftMode::Visible && self.paint.keep.seen.get(old_idx).copied().unwrap_or(false) {
                let node_id = self.tree.nodes[idx].id;
                let p = self.scene.presented(node_id).unwrap();
                let (_, next_sp, gl, _) = eval_node_snap_x(self, &self.tree.nodes[idx], &p, drawn_to_rx(new_drawn, s), drawn_to_rx(old_drawn, s), old_c.snap_parent, ent_sp, steps, self.paint.keep.prev_shift[old_idx].flags, (plan.entering_dx, sp.ddx, sp.ddx_px, rigid_x, eff_shift_x), plan.entering_in_scroll, s, pow2).unwrap();
                if gl { self.paint.pixel_snap.commit_kept_x_glide(node_id, ent_sp); }
                if old_c.snap_parent.is_some() { (new_sp, sp_changed) = (next_sp, true); }
            }
            let shift_node_round = shift_round && d < round_end;
            if has_hover || shift_node_round || sp.group_rect_moved || sp.fade_origin_changed || sp_changed {
                let (mut cold, n) = (old_c, &self.tree.nodes[idx]);
                if has_hover || sp.group_rect_moved {
                    cold.group_rect = if n.vis.tracks_hover_paint() || n.vis_flags.hover_group() { [shift_pt_x(cold.group_rect[0], sp.ddx, s, pow2), cold.group_rect[1], shift_pt_x(cold.group_rect[2], sp.ddx, s, pow2), cold.group_rect[3]] }
                        else if d == 0 { sp.outer_group_rect }
                        else { let pc = self.paint.inh_scratch[n.parent().unwrap()].cold; if pc == 0 { inh::DEFAULT_GROUP_RECT } else { self.paint.inh_cold[pc as usize - 1].group_rect } };
                }
                if sp.fade_origin_changed { (cold.fade_origin, cold.paint_fade_origin) = (sp.outer_fade_origin, sp.outer_paint_fade_origin); }
                if shift_node_round { shift::layers::shift_rounded_mask(&mut cold.rounded, sp.shift_x, 0.0); }
                if sp_changed { cold.snap_parent = new_sp; }
                h.cold = intern_cold(&self.tree.nodes, &self.paint.inh_scratch, &mut self.paint.inh_cold, idx, cold);
            } else if old_cold != 0 {
                h.cold = shift::remap_kept_inh_cold_one(&self.tree.nodes, &self.paint.inh_scratch, &mut self.paint.inh_cold, &self.paint.keep, (i, o, idx), old_cold, &mut last_cold);
            }
            let parent_cid = self.tree.nodes[idx].parent().map_or(inh::CLIP_DEFAULT, |pr| self.paint.inh_scratch[pr].clip_id);
            if has_clip || has_layer || sp.clip_changed {
                let (cur_c, cur_pc) = if sp.mode == shift::ShiftMode::Visible {
                    let (mut c, mut pc) = self.paint.keep.prev_inh_clips_of(&old_h);
                    patch_visible_clips_x(&mut c, &mut pc, &sp, has_clip, d < layer_end);
                    (c, pc)
                } else {
                    let n = &self.tree.nodes[idx];
                    let (lc, mut pc) = if d == 0 { (sp.outer_clip, sp.outer_paint_clip) } else { inh::resolve_inh_clips(&self.paint.inh_scratch[n.parent().unwrap()], &self.paint.inh_clips, &self.paint.inh_cold) };
                    if let Some(axes) = if n.vis.clip_radius.is_some() || n.vis.clip_corners.is_some() { Some(crate::el::ClipAxes::Both) } else { n.clip_axes() } {
                        pc = axes.intersect(pc, [new_drawn[0] * s, new_drawn[1] * s, (new_drawn[0] + new_drawn[2]) * s, (new_drawn[1] + new_drawn[3]) * s]);
                    }
                    (intersect(lc, pc), pc)
                };
                store_clip_pair(&self.tree.nodes, &mut self.paint, idx, &mut h, parent_cid, cur_c, cur_pc);
            } else if old_h.clip_id != inh::CLIP_DEFAULT && old_h.clip_id != inh::CLIP_OVERFLOW {
                if old_h.clip_id == last_clip.0 { h.clip_id = last_clip.1; } else {
                    let (c, pc) = self.paint.keep.inh_clips[(old_h.clip_id - 1) as usize];
                    store_clip_pair(&self.tree.nodes, &mut self.paint, idx, &mut h, parent_cid, c, pc);
                    if h.clip_id != inh::CLIP_OVERFLOW { last_clip = (old_h.clip_id, h.clip_id); }
                }
            }
            self.paint.inh_scratch[idx] = h;
            if has_sticky { self.scroll.sticky_frame.copy_shifted_one(idx, old_idx, &self.paint.keep.sticky_frame, sp.ddx, 0.0, &mut last_sticky); }
            if idx + 1 < end && self.tree.nodes[idx + 1].parent() == Some(idx) { stack[depth] = (idx, new_sp, steps); depth += 1; }
        }
        if sp.mode == shift::ShiftMode::Visible && !pow2 && (r.range_mask & RANGE_HIT_ANY) != 0 {
            recompute_non_pow2_hits(self, i, sp.outer_clip, bases, s);
        }
        let (root_up, k) = (self.tree.nodes[i].parent().map_or(0, |pr| (i - pr) as u32), &mut self.paint.keep);
        let deltas = reclip::RebaseDeltas::new(r.inst_start, r.extra_starts(&k.prev_rec_extras), bases, o, i);
        for d in 0..len {
            let (idx, p, mut ps) = (i + d, k.prev[o + d], k.prev_shift[o + d]);
            if let Some(sw) = plan.slack_text {
                (ps.bounds, ps.cull) = (sw.new_bounds, sw.new_cull);
            } else {
                (ps.bounds[0], ps.bounds[2], ps.cull[0], ps.cull[2]) = (ps.bounds[0] + sp.ddx_px, ps.bounds[2] + sp.ddx_px, ps.cull[0] + sp.ddx_px, ps.cull[2] + sp.ddx_px);
            }
            if ps.origin_id != 0 {
                let prev_o = shift::resolve_shift_origin(&k.prev_shift_origins, ps.origin_id);
                ps.origin_id = shift::intern_shift_origin(&mut k.shift_origins, prev_o);
            }
            let new_inh = if d == 0 { ps.inh_base = sp.inh_base; sp.inh_full } else {
                let cpinh = self.paint.inh_scratch[self.tree.nodes[idx].parent().unwrap()];
                let cp_cold = if cpinh.cold == 0 { &InhCold::DEFAULT } else { &self.paint.inh_cold[cpinh.cold as usize - 1] };
                let cp_clips = inh::resolve_inh_clips(&cpinh, &self.paint.inh_clips, &self.paint.inh_cold);
                if !has_sticky && !shift_round && cp_cold.snap_parent.is_none() {
                    inh_key_from_base(ps.inh_base, [cpinh.dx, cpinh.dy, cpinh.rigid[0], cpinh.rigid[1]], [cp_cold.scroll_dy_err, cp_cold.scroll_rigid_err], [cp_cold.snap_steady[0], cp_cold.snap_contain[0], 0.0, 0.0], cp_cold.group_rect, cp_clips.0, cp_clips.1, cp_cold.fade_origin, cp_cold.paint_fade_origin)
                } else {
                    let mut cold = *cp_cold; cold.first_fade = 1.0;
                    let cp_mod = inh::resolve_inh_mod(&cpinh, &self.paint.inh_mods);
                    let (full, base) = inh_keys_for(&self.tree.nodes, has_sticky, &self.scroll.sticky_frame, &self.paint.pixel_snap, idx, &cpinh, cp_mod, cp_clips, &cold, cold.is_default_sans_clip_spill());
                    ps.inh_base = base; full
                }
            };
            k.shift[idx] = ps;
            k.recs[idx] = p.rebase_with_deltas(&deltas, &k.prev_rec_extras, &mut k.rec_extras, if d == 0 { root_up } else { p.up }, new_inh, false);
        }
        self.finish_kept_copy(i, o, len, r.inst_start, bases[0], (sp.mode == shift::ShiftMode::Visible).then_some([sp.shift_x, 0.0]));
    }
}

#[cfg(debug_assertions)]
pub(super) fn check_layout_shifted(rt: &mut RuntimeCore, r: usize, o: usize, plan: LayoutShiftPlan) {
    let (s, k, pow2, sp) = (rt.env.scale, &rt.paint.keep, shift::is_pow2_scale(rt.env.scale), plan.sp);
    let (now, was, len) = (k.recs[r], k.prev[o], k.end[r] as usize - r);
    let mut differ = Vec::new();
    if sp.mode == shift::ShiftMode::Offscreen {
        for (rg, name) in [(now.inst(&k.rec_extras), "instances"), (now.hits(&k.rec_extras), "hits"), (now.wheel(&k.rec_extras), "wheel hits"),
            (now.overlay(&k.rec_extras), "overlay hits"), (now.help(&k.rec_extras), "help hits"), (now.drop_hits(&k.rec_extras), "drop hits")]
        { if rg[0] != rg[1] { differ.push(name); } }
    } else {
        if !rt.instances_match_layout_shift(o, len, now, was, &sp, plan.outline_x_rebase) { differ.push("instances"); }
        rt.check_layout_shifted_hits(r, now, was, sp.ddx, sp.outer_clip, s, pow2, &mut differ);
    }
    if (0..len).any(|d| {
        let od = k.drawn[o + d];
        let exp = if let Some(sw) = plan.slack_text { [od[0], od[1], sw.new_drawn_w, od[3]] } else { [expected_drawn_x(od[0], sp.ddx, s, pow2), od[1], od[2], od[3]] };
        rt.paint.drawn[r + d].map(f32::to_bits) != exp.map(f32::to_bits)
    })
        || !rt.paint.kept_drawn_scale_eq(r, o, len) || !rt.paint.kept_seen_eq(r, o, len) { differ.push("drawn rects"); }
    if let Some(sw) = plan.slack_text {
        let act_sr = k.shift[r];
        if act_sr.bounds.map(f32::to_bits) != sw.new_bounds.map(f32::to_bits)
            || act_sr.cull.map(f32::to_bits) != sw.new_cull.map(f32::to_bits)
        {
            differ.push("shift bounds");
        }
    }
    if rt.tree.has_sticky && (0..len).any(|d| {
        let (a, sf) = (rt.scroll.sticky_frame[r + d], k.sticky_frame[o + d]);
        let b = [sf[0], sf[1], sf[2], sf[3], sf[4], sf[5], sf[6] + sp.ddx, sf[7] + sp.ddx];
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
                [shift_pt_x(exp_cold.group_rect[0], sp.ddx, s, pow2), exp_cold.group_rect[1], shift_pt_x(exp_cold.group_rect[2], sp.ddx, s, pow2), exp_cold.group_rect[3]]
            } else { ent_gr };
        }
        if sp.fade_origin_changed { (exp_cold.fade_origin, exp_cold.paint_fade_origin) = (sp.outer_fade_origin, sp.outer_paint_fade_origin); }
        if shift_round && d < round_end { shift::layers::shift_rounded_mask(&mut exp_cold.rounded, sp.shift_x, 0.0); }
        if sp.mode == shift::ShiftMode::Visible && k.seen.get(old_idx).copied().unwrap_or(false) && exp_cold.snap_parent.is_some() {
            let p = rt.scene.presented(n.id).unwrap();
            match eval_node_snap_x(rt, n, &p, drawn_to_rx(rt.paint.drawn[idx], s), drawn_to_rx(k.drawn[old_idx], s), exp_cold.snap_parent, ent_sp, steps, k.prev_shift[old_idx].flags, (plan.entering_dx, sp.ddx, sp.ddx_px, rigid_x, eff_shift_x), plan.entering_in_scroll, s, pow2) {
                Some((_, next_sp, _, _)) => exp_cold.snap_parent = next_sp,
                None => inh_diff = true,
            }
        }
        let (exp_c, exp_pc) = if has_clip || has_layer || sp.clip_changed {
            if sp.mode == shift::ShiftMode::Visible {
                let (mut c, mut pc) = k.prev_inh_clips_of(&old_h);
                patch_visible_clips_x(&mut c, &mut pc, &sp, has_clip, d < layer_end);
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
