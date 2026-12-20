//! Rigid 2D `(ddx, ddy)` and single-axis layout-translation `PaintKeep` reuse (`RUNE-2`),
//! scan-flag propagation, twin-buffer headroom helpers, and offscreen dirty-subtree fast-skip.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use crate::frame::stage::PaintKeepMissReason;
use crate::runtime::paint::build::pose;
use crate::runtime::paint::retained::keep::prev_paint_slices;
use crate::runtime::rect::intersect;

mod contain;
#[doc(hidden)] pub mod offscreen;
#[doc(hidden)] pub mod outline;
#[doc(hidden)] pub mod slack_text;
#[doc(hidden)] pub mod verify;

use super::*;
#[doc(hidden)] pub use contain::node_hit_xy_bounds;
use contain::{edges_shifted_ok, has_unrecomputable_text_hit, node_tolerates_ulp_r_exact, recompute_node_drawn, recompute_non_pow2_hits, resting_parent_x_matches, snap_axis_delta, verify_self_origin_node};
use offscreen::{offscreen_node_rect_px, offscreen_still_hidden_xy};
#[cfg(debug_assertions)]
#[doc(hidden)] pub use verify::check_layout_shifted;
use verify::shift_group_rect;
#[doc(hidden)] pub use outline::rebase_outline_glyph_x;
use outline::validate_outline_text_x;
use slack_text::{SlackTextPatch, check_slack_text_leaf};

const MAX_STACK_DEPTH: usize = 64;

impl PaintRec {
    #[inline(always)]
    #[doc(hidden)] pub fn layout_vis(self) -> bool { (self.flags & REC_FLAG_LAYOUT_VIS) != 0 }
    #[inline(always)]
    #[doc(hidden)] pub fn set_layout_vis(&mut self, ok: bool) { if ok { self.flags |= REC_FLAG_LAYOUT_VIS; } else { self.flags &= !REC_FLAG_LAYOUT_VIS; } }
}

#[doc(hidden)] pub use crate::runtime::paint::state::reserve_twin_headroom;

/// Swaps `now` and `was`, optionally clears `now`, and reserves `headroom_for` for `was.len()`.
#[doc(hidden)] pub fn swap_twin<T>(now: &mut Vec<T>, was: &mut Vec<T>, clear: bool, floor: usize) {
    std::mem::swap(now, was);
    if clear { now.clear(); }
    reserve_twin_headroom(now, was.len(), floor);
}

#[cold]
#[inline(never)]
#[doc(hidden)] pub fn clear_layout_cand(scan_flags: &mut [u8]) { for f in scan_flags { *f &= !SCAN_LAYOUT_CAND; } }

/// Propagates missing `SCAN_CLEAN` and `SCAN_LAYOUT_CAND` bottom-up across `0..n`, then strips
/// both when `!prev[o].keep()` *after* notifying `parent` so folded-layer descendants cleared by
/// `unmark_after` do not poison their keepable owner (`keep_close` already propagated real `!keep()`).
#[doc(hidden)] pub fn propagate_scan_flags(same_topo_and_end: bool, nodes: &[Node], prev: &[PaintRec], old: &[u32], end: &[u32], flags: &mut [u8]) {
    const PAIR: u8 = SCAN_CLEAN | SCAN_LAYOUT_CAND;
    let n = nodes.len();
    if same_topo_and_end {
        for i in (0..n).rev() {
            #[cfg(debug_assertions)]
            debug_assert_eq!(prev[i].end, end[i]);
            let f = flags[i];
            let clear = !f & PAIR;
            if clear != 0 && let Some(p) = nodes[i].parent() { flags[p] &= !clear; }
            if (f & PAIR) != 0 && !prev[i].keep() { flags[i] = f & !PAIR; }
        }
        return;
    }
    for i in (0..n).rev() {
        let o = old[i];
        let mut f = flags[i];
        if (f & PAIR) != 0 && prev[o as usize].end - o != end[i] - i as u32 { f &= !PAIR; flags[i] = f; }
        if let Some(p) = nodes[i].parent() {
            let up = (i - p) as u32;
            let same_slot = o != NONE && prev[o as usize].up == up && old[p] != NONE && o >= up && o - up == old[p];
            let clear = if same_slot { !f & PAIR } else { PAIR };
            if clear != 0 { flags[p] &= !clear; }
        }
        if (f & PAIR) != 0 && !prev[o as usize].keep() { flags[i] = f & !PAIR; }
    }
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct LayoutShiftPlan {
    #[doc(hidden)] pub sp: shift::ShiftPlan,
    #[doc(hidden)] pub entering_snap_parent: Option<pixel_snap::Parent>,
    #[doc(hidden)] pub entering_steps: bool,
    #[doc(hidden)] pub entering_dx: f32,
    #[doc(hidden)] pub entering_rigid_x: f32,
    #[doc(hidden)] pub entering_in_scroll: bool,
    #[doc(hidden)] pub any_gliding: bool,
    #[doc(hidden)] pub recompute_drawn: bool,
    #[doc(hidden)] pub slack_text: Option<SlackTextPatch>,
    #[doc(hidden)] pub outline_x_rebase: Option<(f32, f32, f32)>,
}

#[inline(always)]
#[doc(hidden)] pub fn expected_drawn_coord(old: f32, delta: f32, s: f32, pow2: bool) -> f32 {
    if delta == 0.0 { old } else if pow2 { old + delta } else { (grid(old + delta, s) * s) / s }
}
#[inline(always)]
fn drawn_to_rx(d: [f32; 4], s: f32) -> [f32; 2] { [grid(d[0], s) * s, grid(d[0] + d[2], s) * s] }
#[inline(always)]
fn drawn_to_ry(d: [f32; 4], s: f32) -> [f32; 2] { [grid(d[1], s) * s, grid(d[1] + d[3], s) * s] }
#[inline(always)]
fn has_open_edge(clip: [f32; 4]) -> bool { clip.iter().any(|e| e.abs() >= reclip::OPEN_EDGE) }

#[inline(always)]
fn inh_scalars_eq(a: &Inh, am: &inh::InhMod, b: &Inh, bm: &inh::InhMod) -> bool {
    let eq = |x: f32, y: f32| x.to_bits() == y.to_bits() && !x.is_nan();
    eq(a.opacity, b.opacity) && am.eq_bits(bm)
        && eq(a.dx, b.dx) && eq(a.dy, b.dy) && eq(a.rigid[1], b.rigid[1])
        && a.scale_motion == b.scale_motion && a.flags == b.flags
}

#[inline(always)]
fn cold_eq_modulo_layout(cur: &InhCold, old: &InhCold) -> bool {
    let (mut a, mut b) = (*cur, *old);
    (a.snap_parent, b.snap_parent, a.group_rect, b.group_rect) = (None, None, inh::DEFAULT_GROUP_RECT, inh::DEFAULT_GROUP_RECT);
    (a.fade_origin, b.fade_origin, a.paint_fade_origin, b.paint_fade_origin) = (NO_CLIP, NO_CLIP, NO_CLIP, NO_CLIP);
    (a.snap_steady[0], b.snap_steady[0], a.snap_contain[0], b.snap_contain[0]) = (0.0, 0.0, 0.0, 0.0);
    a.eq_sans_clip_spill(&b)
}

#[allow(clippy::too_many_arguments)]
#[inline(always)]
fn glide_by_x(
    rt: &RuntimeCore, n: &Node, p: &rune_motion::Presented, rest_key: rune_motion::Rect,
    cur_r_x: [f32; 2], prev_r_x: [f32; 2], dx: f32, in_scroll: bool, s: f32,
) -> Option<([f32; 2], [f32; 2])> {
    if rest_key.y.to_bits() != p.rect.y.to_bits() || rest_key.h.to_bits() != p.rect.h.to_bits() { return None; }
    let exact_w = if in_scroll {
        let ((exact, y0_raw, _), (exact_rest, rest_y64)) = (rt.scene.exact_scroll_pose(n.id)?, rt.scene.exact_rest_with_y_f64(n.id)?);
        if exact_rest.h.to_bits() != exact.h.to_bits() || rest_y64.to_bits() != y0_raw.to_bits() { return None; }
        exact_rest.w
    } else {
        rt.scene.exact_rest(n.id).map_or(rest_key.w, |r| r.w)
    };
    let (rx0, mut rx1, tx) = (rest_key.x + dx, rest_key.x + rest_key.w + dx, grid(exact_w, s));
    if ((rx1 - rx0) - tx).abs() * s < 1.0 / 32.0 { rx1 = rx0 + tx; }
    let rx = [grid(rx0, s) * s, grid(rx1, s) * s];
    Some(([cur_r_x[0] - rx[0], cur_r_x[1] - rx[1]], [prev_r_x[0] - rx[0], prev_r_x[1] - rx[1]]))
}

/// Evaluates one visible node's `(shift_x, out_snap_parent, is_gliding, outline_x_rebase)`.
#[allow(clippy::too_many_arguments)]
fn eval_node_snap_x(
    rt: &RuntimeCore, n: &Node, p: &rune_motion::Presented, cur_r_x: [f32; 2], prev_r_x: [f32; 2],
    old_sp: Option<pixel_snap::Parent>, ent_sp: Option<pixel_snap::Parent>, steps: bool, old_flags: u16,
    (dx, ddx_px, old_rigid_x, rigid_x, eff_shift_x): (f32, f32, f32, f32, f32),
    (in_scroll, allow_glide, allow_ulp, shift_contain_x): (bool, bool, bool, bool), s: f32,
) -> Option<(f32, Option<pixel_snap::Parent>, bool, Option<(f32, f32, f32)>)> {
    let anim = p.flags & (rune_motion::flags::ANIMATED | rune_motion::flags::ANCESTOR_ANIMATED) != 0;
    match if anim && !steps { rt.scene.rest(n.id) } else { None } {
        None => {
            if rt.paint.pixel_snap.or_init().node_gliding(n.id) || ent_sp.is_some_and(|sp| sp.left_moving())
                || ddx_px != ddx_px.trunc() || (old_flags & shift::HAS_OUTLINE_GLYPH) != 0
                || !edges_shifted_ok(prev_r_x, cur_r_x, ddx_px, old_rigid_x, rigid_x, allow_ulp)
            { return None; }
            let next_sp = if shift_contain_x { old_sp } else { old_sp.map(|sp| sp.translate_rest_x(ddx_px, ddx_px)) };
            Some((ddx_px, next_sp, false, None))
        }
        Some(rest_key) if allow_glide => {
            let (by_x, prev_by_x) = glide_by_x(rt, n, p, rest_key, cur_r_x, prev_r_x, dx, in_scroll, s)?;
            let pv = rt.paint.pixel_snap.or_init().preview_kept_x_glide(n.id, rest_key.edges(), cur_r_x, prev_r_x, by_x, prev_by_x, rigid_x, eff_shift_x, ent_sp, !n.in_flow())?;
            let mut outline_rebase = None;
            if let Some(spec) = n.text() {
                let ox = pv.out_x[0] - pv.out_x[0].round();
                if (old_flags & shift::HAS_OUTLINE_GLYPH) != 0 {
                    outline_rebase = Some(validate_outline_text_x(rt, n, spec, &pv, ox, s)?);
                }
                if (old_flags & shift::HAS_ATLAS_GLYPH) != 0
                    && (pv.shift_x != pv.shift_x.trunc() || (rt.text.draws_outline_glides() && ox.abs() >= 1.0 / 256.0))
                { return None; }
            }
            Some((pv.shift_x, old_sp.map(|sp| sp.advance_glide_x([cur_r_x[0] - rigid_x, cur_r_x[1] - rigid_x], [pv.out_x[0] - eff_shift_x, pv.out_x[1] - eff_shift_x], pv.left)), true, outline_rebase))
        }
        Some(_) => None,
    }
}

/// Evaluates one visible node's non-gliding exact integer-pixel 2D snap translation (`ddy != 0.0`).
#[allow(clippy::too_many_arguments)]
#[inline]
fn eval_node_snap_xy_rigid(
    rt: &RuntimeCore, n: &Node, p: &rune_motion::Presented,
    cur_r_x: [f32; 2], prev_r_x: [f32; 2], cur_r_y: [f32; 2], prev_r_y: [f32; 2],
    old_sp: Option<pixel_snap::Parent>, ent_sp: Option<pixel_snap::Parent>, steps: bool, old_flags: u16,
    (ddx_px, ddy_px, rigid_x, rigid_y): (f32, f32, f32, f32), allow_ulp: bool,
) -> Option<Option<pixel_snap::Parent>> {
    let anim = p.flags & (rune_motion::flags::ANIMATED | rune_motion::flags::ANCESTOR_ANIMATED) != 0;
    if (anim && !steps && rt.scene.rest(n.id).is_some())
        || rt.paint.pixel_snap.or_init().node_gliding(n.id) || ent_sp.is_some_and(|sp| sp.left_moving())
        || (old_flags & shift::HAS_OUTLINE_GLYPH) != 0
        || (ddx_px != 0.0 && !edges_shifted_ok(prev_r_x, cur_r_x, ddx_px, rigid_x, rigid_x, allow_ulp))
        || !edges_shifted_ok(prev_r_y, cur_r_y, ddy_px, rigid_y, rigid_y, allow_ulp)
    { return None; }
    Some(old_sp.map(|sp| sp.translate_rest_xy(ddx_px, ddy_px, ddx_px, ddy_px)))
}

#[inline]
fn in_scroll_y_edges_exact(rt: &RuntimeCore, n: &Node, p: &rune_motion::Presented, row_h: f32, s: f32) -> Option<[f32; 2]> {
    let (exact, y0_raw, _) = rt.scene.exact_scroll_pose(n.id)?;
    let h_raw = if row_h >= 0.0 { f64::from(row_h) } else { f64::from(exact.h) };
    if !y0_raw.is_finite() || !h_raw.is_finite() { return None; }
    let s64 = f64::from(s);
    let u0 = inh::quantize_px_f64(y0_raw * s64);
    let u1_raw = inh::quantize_px_f64((y0_raw + h_raw) * s64);
    let target = inh::quantize_px_f64(f64::from(rt.node_h(n)) * s64);
    let u1 = if ((u1_raw - u0) - target).abs() < 1.0 / 32.0 { u0 + target } else { u1_raw };
    let (_, sr_local) = offscreen_node_rect_px(p, n, rt.geom(), 0.0, 0.0, row_h, s);
    (u0.to_bits() == sr_local[1].to_bits() && u1.to_bits() == sr_local[3].to_bits()).then_some([u0, u1])
}

#[allow(clippy::too_many_arguments)]
fn visible_safe_bounds_xy(
    sr: shift::ShiftRec, pcold: &InhCold, (prev_vp, cur_vp): ([f32; 4], [f32; 4]),
    (old_c, old_pc): ([f32; 4], [f32; 4]), (new_c, vis_clip): ([f32; 4], [f32; 4]),
    (old_fo, old_pfo): ([f32; 4], [f32; 4]), (clip_changed, fade_changed, edges): (bool, bool, u8),
    (ddx_px, ddy_px, shift_x, shift_y): (f32, f32, f32, f32), slack_text: Option<SlackTextPatch>,
) -> bool {
    let vp_changed = prev_vp.map(f32::to_bits) != cur_vp.map(f32::to_bits);
    if vp_changed && (!(prev_vp[2] > prev_vp[0] && prev_vp[3] > prev_vp[1]) || !(cur_vp[2] > cur_vp[0] && cur_vp[3] > cur_vp[1])) { return false; }
    let mut new_safe = intersect(intersect(new_c, vis_clip), cur_vp);
    let mut old_safe = if clip_changed { reclip::safe_with_old(prev_vp, old_c, old_pc) } else if vp_changed { intersect(intersect(new_c, vis_clip), prev_vp) } else { new_safe };
    new_safe = reclip::inset_fade_safe(reclip::inset_fade_safe(new_safe, pcold.paint_fade, pcold.paint_fade_origin), pcold.fade, pcold.fade_origin);
    let (fo, pfo) = if fade_changed { (old_fo, old_pfo) } else { (pcold.fade_origin, pcold.paint_fade_origin) };
    old_safe = reclip::inset_fade_safe(reclip::inset_fade_safe(old_safe, pcold.paint_fade, pfo), pcold.fade, fo);
    let (x_moved, y_moved) = (ddx_px != 0.0 || shift_x != 0.0, ddy_px != 0.0 || shift_y != 0.0);
    let (check_x0, check_x1) = (x_moved || (edges & 0b0001) != 0, x_moved || (edges & 0b0100) != 0);
    let (check_y0, check_y1) = (y_moved || (edges & 0b0010) != 0, y_moved || (edges & 0b1000) != 0);
    if let Some((mask, radii)) = pcold.rounded {
        let e = radii.map(crate::render::corner_extent);
        for safe in [&mut old_safe, &mut new_safe] {
            if check_x0 || check_x1 || slack_text.is_some() { (safe[0], safe[2]) = (safe[0].max(mask[0] + e[0].max(e[3])), safe[2].min(mask[2] - e[1].max(e[2]))); }
            if check_y0 || check_y1 || slack_text.is_some() { (safe[1], safe[3]) = (safe[1].max(mask[1] + e[0].max(e[1])), safe[3].min(mask[3] - e[2].max(e[3]))); }
        }
    }
    if let Some(sw) = slack_text {
        let has_round = pcold.rounded.is_some();
        let inside = |b: [f32; 4], safe: [f32; 4]| {
            !(((has_round || (edges & 0b0001) != 0) && b[0] < safe[0] + 3.0)
                || ((has_round || (edges & 0b0010) != 0) && b[1] < safe[1] + 3.0)
                || ((has_round || (edges & 0b0100) != 0) && b[2] > safe[2] - 3.0)
                || ((has_round || (edges & 0b1000) != 0) && b[3] > safe[3] - 3.0))
        };
        return inside(sw.ink_bounds, old_safe)
            && inside(sw.ink_bounds, new_safe)
            && sw.inst_bounds.is_none_or(|ib| inside(ib, old_safe) && inside(ib, new_safe));
    }
    !((check_x0 && (sr.bounds[0] < old_safe[0] + 3.0 || sr.bounds[0] + ddx_px.min(shift_x) < new_safe[0] + 3.0))
        || (check_x1 && (sr.bounds[2] > old_safe[2] - 3.0 || sr.bounds[2] + ddx_px.max(shift_x) > new_safe[2] - 3.0))
        || (check_y0 && (sr.bounds[1] < old_safe[1] + 3.0 || sr.bounds[1] + ddy_px.min(shift_y) < new_safe[1] + 3.0))
        || (check_y1 && (sr.bounds[3] > old_safe[3] - 3.0 || sr.bounds[3] + ddy_px.max(shift_y) > new_safe[3] - 3.0)))
}

#[allow(clippy::too_many_arguments)]
fn plan_layout_shift(
    rt: &RuntimeCore, i: usize, o: usize, end: usize, pinh: &Inh,
    pinh_clips: ([f32; 4], [f32; 4]), pcold: &InhCold, inh_full: u64, inh_base: u64,
) -> Option<LayoutShiftPlan> {
    let ((k, len), (r, sr)) = ((rt.paint.keep.or_init(), end - i), (rt.paint.keep.or_init().prev[o], rt.paint.keep.or_init().prev_shift[o]));
    let (pmod, sr_origin) = (rt.paint.inh_mod_of(pinh), k.prev_origin_of(sr));
    if !r.keep() || r.capture_slot() != 0 || r.end as usize - o != len
        || (!rt.tree.has_sticky && o < k.sticky_frame.len() && k.sticky_frame.raw_idx(o) != 0)
        || rt.paint.is_capturing_retained() || rt.paint.is_snapshot()
        || pmod.scale != 1.0 || pinh.scale_motion != ScaleMotion::Still || pmod.turn != 0
        || pinh.in_cache() || pinh.skip_paint() || pinh.anchor_hidden() || pinh.snap_off() || pinh.snap_shifted()
        || pcold.snap_layer != 0 || pcold.anchor != pcold.anchor_to
        || pcold.cover != [0.0; 2] || pcold.press_off_by != [0.0; 2]
        || pcold.snap_offset != [0.0; 2] || pcold.rigid_gliding != [false; 2] || pcold.rigid_corr != [0.0; 2]
        || pcold.growth_bottom.is_some() || pcold.first_fade != 1.0
        || !pcold.scroll_dy_err.is_finite() || !pcold.scroll_rigid_err.is_finite() || !pcold.snap_phase_err.is_finite()
        || !shift::f32_same(pinh.dx, sr_origin[0]) || !shift::f32_same(pinh.dy, sr_origin[1]) || !shift::f32_same(pinh.rigid[1], sr_origin[3])
    { return None; }
    let parent = rt.tree.node(i).parent();
    if let Some(p) = parent && (rt.paint.self_origin_delta.get(p).is_some_and(|&(_, live)| live != [0.0; 2]) || rt.paint.offset_snap_now.get(p).is_some_and(Option::is_some)) { return None; }
    let sticky_band = |sf: [f32; 8]| [sf[0], sf[1], f32::NEG_INFINITY, f32::INFINITY, sf[4], sf[5], f32::NEG_INFINITY, f32::INFINITY];
    let (pinh_clip, vis_clip) = pinh_clips;
    let (old_outer_clip, old_outer_paint_clip, old_ent, old_parent_rigid_x, exp_sticky_band) = match parent {
        Some(p) => {
            let po = k.old[p];
            if po == NONE { return None; }
            let ph = k.inh[po as usize];
            let ocold = ph.cold.checked_sub(1).map_or(&InhCold::DEFAULT, |c| &k.inh_cold[c as usize]);
            if !inh_scalars_eq(pinh, pmod, &ph, k.prev_inh_mod_of(&ph)) || ocold.first_fade != 1.0 || !cold_eq_modulo_layout(pcold, ocold) { return None; }
            // Non-scroll, non-ancestor descendants inherit only the enclosing viewport band
            // `[up[0], up[1], -inf, +inf, up[4], up[5], -inf, +inf]` (see `set_from_parent_band`).
            let cur_band = rt.tree.has_sticky.then(|| sticky_band(rt.scroll.sticky_frame[p]));
            if let Some(cb) = cur_band && sticky_band(k.sticky_frame[po as usize]).map(f32::to_bits) != cb.map(f32::to_bits) { return None; }
            let (oc, opc) = k.prev_inh_clips_of(&ph);
            (oc, opc, ocold, ph.rigid[0], cur_band)
        }
        None => {
            let root = rt.root_inh();
            if !inh_scalars_eq(pinh, pmod, &root, &inh::InhMod::DEFAULT) || !cold_eq_modulo_layout(pcold, &InhCold::DEFAULT) { return None; }
            (pinh_clip, vis_clip, &InhCold::DEFAULT, root.rigid[0], rt.tree.has_sticky.then_some(crate::runtime::scroll::sticky::UNBOUNDED))
        }
    };
    let (s, pow2) = (rt.env.scale, shift::is_pow2_scale(rt.env.scale));
    if !s.is_finite() || s <= 0.0 { return None; }
    let in_contained = sr.contain != 0 || pcold.snap_contain != [0.0; 2] || pcold.snap_steady != [0.0; 2] || old_ent.snap_contain != [0.0; 2] || old_ent.snap_steady != [0.0; 2];
    let (p0, orig0, intent0) = rt.scene.presented_with_parent_origin(rt.tree.node(i).id, None, [0.0; 2], 0)?;
    let (rect_pt0, sr0) = offscreen_node_rect_px(&p0, rt.tree.node(i), rt.geom(), pinh.dx, pinh.dy, rt.paint.row_h_at(i), s);
    let (cur_drawn0, old_drawn0) = ([sr0[0] / s, sr0[1] / s, (sr0[2] - sr0[0]) / s, (sr0[3] - sr0[1]) / s], k.drawn[o]);
    let (ddx, ddy, ddx_px, ddy_px, slack_text) = if len == 1 && !in_contained
        && cur_drawn0[0].to_bits() == old_drawn0[0].to_bits() && cur_drawn0[1].to_bits() == old_drawn0[1].to_bits()
        && cur_drawn0[2].to_bits() != old_drawn0[2].to_bits() && cur_drawn0[3].to_bits() == old_drawn0[3].to_bits()
    {
        let patch = check_slack_text_leaf(rt, i, r, sr, &p0, rect_pt0, old_drawn0, cur_drawn0, sr0, pinh, pcold, old_ent.snap_parent, vis_clip, s)?;
        (0.0f32, 0.0f32, 0.0f32, 0.0f32, Some(patch))
    } else {
        if pow2 && (cur_drawn0[2].to_bits() != old_drawn0[2].to_bits() || cur_drawn0[3].to_bits() != old_drawn0[3].to_bits()) { return None; }
        let max_mag = if pow2 { 65536.0 } else { 8192.0 };
        let (ddx, ddx_px) = snap_axis_delta(cur_drawn0[0], old_drawn0[0], sr.cull[0], sr.cull[2], s, pow2, max_mag)?;
        let (ddy, ddy_px) = snap_axis_delta(cur_drawn0[1], old_drawn0[1], sr.cull[1], sr.cull[3], s, pow2, max_mag)?;
        if ddx == 0.0 && ddy == 0.0 { return None; }
        (ddx, ddy, ddx_px, ddy_px, None)
    };
    if ddy != 0.0 && (ddx_px != ddx_px.trunc() || ddy_px != ddy_px.trunc()) { return None; }
    let contain_plan = shift::contain::verify_layout_shift(rt, sr, sr_origin, pinh, pcold, old_ent, old_parent_rigid_x, k.inh[o].rigid[0], (ddx, ddy, ddx_px, ddy_px), s, pow2)?;
    let (contain_x_shifted, has_self_contain) = (contain_plan.contain_x_shifted, (sr.contain & shift::contain::CONTAIN_SELF) != 0);
    if ddy != 0.0 && pcold.in_scroll
        && (f64::from(ddy) * f64::from(s) != f64::from(ddy_px)
            || pcold.scroll_dy_err != 0.0 || pcold.scroll_rigid_err != 0.0
            || pcold.snap_phase != 0.0 || pcold.snap_phase_err != 0.0 || pcold.snap_phase_exact != 0.0
            || pinh.dy.to_bits() != pinh.rigid[1].to_bits())
    { return None; }
    let (clip_edges, (old_gr, old_fo, old_pfo)) = (reclip::changed_edges(old_outer_clip, pinh_clip, old_outer_paint_clip, vis_clip), (old_ent.group_rect, old_ent.fade_origin, old_ent.paint_fade_origin));
    let (clip_changed, fade_edges) = (clip_edges != 0, reclip::fade_origin_changed_edges(old_fo, pcold.fade_origin, old_pfo, pcold.paint_fade_origin));
    let fade_changed = fade_edges != 0;
    if ((clip_changed || fade_changed) && reclip::blocked_by_sticky(rt, i))
        || (rt.tree.has_sticky && rt.scroll.holding() && rt.scroll.requests.keeps().any(|kp| kp.hold.as_ref().is_some_and(|h| rt.tree.index_of_path(&h.path).is_none_or(|hi| { let he = k.end.get(hi).copied().unwrap_or(hi as u32 + 1) as usize; (i <= hi && hi < end) || (hi <= i && i < he) }))))
    { return None; }
    let group_rect_moved = pcold.group_rect.map(f32::to_bits) != old_gr.map(f32::to_bits);
    if pcold.group_rect != [old_gr[0] + ddx, old_gr[1] + ddy, old_gr[2] + ddx, old_gr[3] + ddy] && (pcold.group_hidden || (sr.flags & shift::INNER_GROUP_HIDDEN) != 0) { return None; }
    let cur_sid = rt.paint.spatial.cur_sid();
    let ((prev_vp, cur_vp), is_visible, non_pow2_hits) = (if cur_sid != 0 { let c = rt.paint.spatial.active_cull_vp(k.vp); (c, c) } else { (k.prev_vp, k.vp) }, (sr.flags & shift::ANY_SEEN) != 0, !pow2 && (r.range_mask & RANGE_HIT_ANY) != 0);
    let vp_edges = reclip::changed_edges(prev_vp, cur_vp, prev_vp, cur_vp);
    if (vp_edges != 0 && !pow2 && slack_text.is_none()) || (is_visible && (!r.layout_vis() || (cur_sid != 0 && rt.paint.spatial.has_soft_fade(cur_sid))))
        || (non_pow2_hits && ((r.range_mask & RANGE_OVERLAY) != 0 || rt.tree.has_hover_scale || rt.tree.has_group_scale))
    { return None; }

    let (store, has_tracks) = (rt.scene.store(), rt.scene.store().track_len() > 0);
    let (ent_old_rigid_x, rigid_x) = (pixel_snap::quantize_px(sr_origin[2] * s), pixel_snap::quantize_px(pinh.rigid[0] * s));
    let ent_rigid_y = inh::quantize_rigid_y(pinh.rigid[1], pcold.scroll_rigid_err, pcold.snap_phase, pcold.snap_phase_err, s);
    let allow_ulp_xy = !pow2 && slack_text.is_none() && ddx_px == ddx_px.trunc() && ddy_px == ddy_px.trunc();
    let (eff_shift_x, mut depth, mut common_shift_x, mut any_gliding, mut any_ulp, mut recompute_drawn, mut self_contain_end, mut root_is_self_contain) = ((rigid_x + 0.5).floor(), 0usize, None::<f32>, false, false, false, 0usize, false);
    let (mut common_outline_rebase, mut root_scroll_y) = (None::<(f32, f32, f32)>, None::<[f32; 2]>);
    let mut stack = [(0usize, None::<pixel_snap::Parent>, false, 1.0f32, 0.0f32, 0.0f32, 0.0f32, 0.0f32); MAX_STACK_DEPTH];
    let mut origins = pose::PresentedOriginStack::new();
    if len > 1 { origins.seed(i, rt.tree.node(i).id, orig0, intent0); }
    for d in 0..len {
        let (j, old_j, n) = (i + d, o + d, rt.tree.node(i + d));
        if rt.paint.spatial.prev_sid_of(old_j) != rt.paint.spatial.cur_sid() || store.is_node_animating(n.id) || store.get(n.id, prop::OFFSET).is_some()
            || pose::size_frac(&rt.scene, n) != [None, None] || rt.paint.row_dy_at(j) != 0.0
            || rt.paint.row_dy_exact_at(j) != 0.0 || rt.paint.row_phase_pt_at(j) != 0.0
            || (ddy != 0.0 && (k.prev[old_j].sub_err() || rt.virtual_child_sub_err(j) != 0.0 || rt.virtual_growth_origin(j) != 0.0))
            || n.above.is_some() || n.sticky.is_some() || n.scroll.is_some() || n.vis_flags.no_pixel_snap()
            || (rt.tree.has_sticky && (rt.scroll.sticky_frame.is_ancestor(j) || exp_sticky_band.is_some_and(|band| k.sticky_frame[old_j].map(f32::to_bits) != band.map(f32::to_bits))))
            || pose::interaction_scale(&rt.scene, n, rt.tree.geom(&rt.commit.layout).target(&rt.tree.nodes, j)) != 1.0 || presented_press_scale_xy(&rt.scene, n, rt.tree.geom(&rt.commit.layout).target(&rt.tree.nodes, j)).is_some()
            || (n.vis.tracks_press() && rt.scene.get(n.id, P_PRESS).unwrap_or(0.0) != 0.0)
            || (non_pow2_hits && has_unrecomputable_text_hit(rt, n, r.range_mask))
            || (has_tracks && (store.get(n.id, P_BRIGHTNESS).is_some_and(|b| (b - n.vis.brightness).abs() > 1e-6)
                || store.get(n.id, P_ROTATE_X).is_some_and(|v| v.is_finite() && v != 0.0) || store.get(n.id, P_ROTATE_Y).is_some_and(|v| v.is_finite() && v != 0.0)
                || (n.handlers.get().is_some_and(|h| h.press_offset.is_some()) && (store.get(n.id, P_PRESS_OX).unwrap_or(0.0) != 0.0 || store.get(n.id, P_PRESS_OY).unwrap_or(0.0) != 0.0))))
        { return None; }
        let (mut ent_sp, ent_steps, ent_op, ent_grp, mut node_old_rx, mut node_cur_rx, node_ry) = if d == 0 {
            (pcold.snap_parent, pinh.snap_steps(), pinh.opacity, pmod.group, ent_old_rigid_x, rigid_x, ent_rigid_y)
        } else {
            let pr = n.parent()?;
            while depth > 0 && stack[depth - 1].0 != pr { depth -= 1; }
            if depth == 0 { return None; }
            let t = stack[depth - 1];
            (t.1, t.2, t.3, t.4, t.5, t.6, t.7)
        };
        let p = if d == 0 { p0 } else { origins.get(&rt.scene, j, n.id, n.parent(), j + 1 < end && rt.tree.node(j + 1).parent() == Some(j))? };
        let row_h = rt.paint.row_h_at(j);
        if (row_h >= 0.0 && (row_h.to_bits() != p.rect.h.to_bits() || rt.paint.row_mask_at(j) >= 0.0 || (ddy != 0.0 && rt.paint.row_after_phase_pt_at(j) != 0.0)))
            || p.phase != rune_motion::Phase::Present || p.blur != 0.0 || p.transform.rotate != 0.0 || p.transform.scale.x != 1.0 || (ddy != 0.0 && p.transform.scale.y != 1.0) || !p.mask.is_none()
        { return None; }
        let (old_h, old_drawn, steps) = (k.inh[old_j], k.drawn[old_j], ent_steps || n.vis.cold.get().is_some_and(|c| c.motion_snaps));
        let old_c = old_h.cold.checked_sub(1).map_or(&InhCold::DEFAULT, |c| &k.inh_cold[c as usize]);
        let eff_op = (p.opacity * group_factor(&rt.scene, rt.kbd.focus.keyboard(), rt.kbd.focus.path(), n, group_lit(&rt.scene, n, ent_grp)) * ent_op).clamp(0.0, 1.0);
        let next_grp = if n.vis.tracks_hover_paint() || n.vis_flags.hover_group() { rt.scene.get(n.id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0) } else { ent_grp };
        if eff_op.to_bits() != old_h.opacity.to_bits() || next_grp.to_bits() != k.prev_inh_mod_of(&old_h).group.to_bits() { return None; }
        let (in_self_before, mut node_in_self) = (d < self_contain_end, d < self_contain_end);
        if let Some(pc) = n.vis.cold.get().and_then(|vc| vc.paint_contain) {
            match pc {
                crate::el::PaintContain::Origin(_) if !contain_x_shifted && !in_self_before && (sr.contain & shift::contain::CONTAIN_ORIGIN) != 0 => {}
                crate::el::PaintContain::SelfOrigin if has_self_contain => {
                    let new_rest_x = verify_self_origin_node(rt, n, &p, &old_h, old_c, !in_self_before && pcold.in_scroll, steps, (ddx, ddx_px), s, pow2)?;
                    self_contain_end = self_contain_end.max((k.prev[old_j].end as usize).saturating_sub(o));
                    (node_in_self, root_is_self_contain, ent_sp) = (true, root_is_self_contain || d == 0, None);
                    (node_old_rx, node_cur_rx) = (pixel_snap::quantize_px(old_h.rigid[0] * s), pixel_snap::quantize_px(new_rest_x * s));
                }
                _ => return None,
            }
        }
        let node_shift_contain_x = contain_x_shifted || node_in_self;
        let (cur_drawn, cur_r_x, cur_r_y) = if d == 0 { (cur_drawn0, [sr0[0], sr0[2]], [sr0[1], sr0[3]]) } else {
            let (_, sr_j) = offscreen_node_rect_px(&p, n, rt.geom(), pinh.dx, pinh.dy, row_h, s);
            ([sr_j[0] / s, sr_j[1] / s, (sr_j[2] - sr_j[0]) / s, (sr_j[3] - sr_j[1]) / s], [sr_j[0], sr_j[2]], [sr_j[1], sr_j[3]])
        };
        if slack_text.is_some() {
            let anim = p.flags & (rune_motion::flags::ANIMATED | rune_motion::flags::ANCESTOR_ANIMATED) != 0;
            if old_c.snap_parent.is_some() || !k.seen.get(old_j).copied().unwrap_or(false) || (anim && !ent_steps && rt.scene.rest(n.id).is_some()) { return None; }
            common_shift_x = Some(0.0);
        } else {
            let (old_rx, old_ry, seen_j) = (drawn_to_rx(old_drawn, s), drawn_to_ry(old_drawn, s), k.seen.get(old_j).copied().unwrap_or(false));
            let drawn_exact = cur_drawn[2].to_bits() == old_drawn[2].to_bits() && cur_drawn[3].to_bits() == old_drawn[3].to_bits()
                && cur_drawn[0].to_bits() == expected_drawn_coord(old_drawn[0], ddx, s, pow2).to_bits()
                && cur_drawn[1].to_bits() == expected_drawn_coord(old_drawn[1], ddy, s, pow2).to_bits();
            let edges_ulp = allow_ulp_xy
                && ((ddx_px != 0.0 && ((old_rx[0] + ddx_px).to_bits() != cur_r_x[0].to_bits() || (old_rx[1] + ddx_px).to_bits() != cur_r_x[1].to_bits()))
                    || (ddy_px != 0.0 && ((old_ry[0] + ddy_px).to_bits() != cur_r_y[0].to_bits() || (old_ry[1] + ddy_px).to_bits() != cur_r_y[1].to_bits())));
            if !drawn_exact {
                if !allow_ulp_xy || !edges_shifted_ok(old_rx, cur_r_x, ddx_px, node_old_rx, node_cur_rx, true) || !edges_shifted_ok(old_ry, cur_r_y, ddy_px, node_ry, node_ry, true) { return None; }
                recompute_drawn = true;
            }
            if !drawn_exact || edges_ulp {
                any_ulp = true;
                if is_visible && seen_j && !node_tolerates_ulp_r_exact(rt, n, (k.prev[old_j].range_mask, k.prev_shift[old_j].extra_flags), old_rx, old_ry, cur_r_x, cur_r_y) { return None; }
            }
            let mut out_sp = old_c.snap_parent;
            if is_visible {
                if !seen_j {
                    if rt.paint.pixel_snap.or_init().node_gliding(n.id) || out_sp.is_some() || (k.prev_shift[old_j].flags & shift::ANY_SEEN) != 0 { return None; }
                    let (nc, pc) = (k.prev_shift[old_j].cull, if d == 0 { vis_clip } else { k.prev_inh_clips_of(&k.inh[o + (n.parent().unwrap() - i)]).1 });
                    let (x_hi, eff_x0) = if pc[0] == old_outer_paint_clip[0] { (nc[2] + ddx_px.max(0.0), pc[0].min(vis_clip[0])) } else { (nc[2], pc[0]) };
                    let (y_hi, eff_y0) = if pc[1] == old_outer_paint_clip[1] { (nc[3] + ddy_px.max(0.0), pc[1].min(vis_clip[1])) } else { (nc[3], pc[1]) };
                    let (x_lo, eff_x1) = if pc[2] == old_outer_paint_clip[2] { (nc[0] + ddx_px.min(0.0), pc[2].max(vis_clip[2])) } else { (nc[0], pc[2]) };
                    let (y_lo, eff_y1) = if pc[3] == old_outer_paint_clip[3] { (nc[1] + ddy_px.min(0.0), pc[3].max(vis_clip[3])) } else { (nc[1], pc[3]) };
                    if !(y_hi < eff_y0 - 3.0 || y_lo > eff_y1 + 3.0 || x_hi < eff_x0 - 3.0 || x_lo > eff_x1 + 3.0) { return None; }
                } else {
                    if (k.prev_shift[old_j].flags & shift::HAS_OUTLINE_GLYPH) != 0 && n.vis.cold.get().is_some_and(|c| c.shape.is_some() || c.shape_builder.is_some()) { return None; }
                    if ddy == 0.0 {
                        let (sx, next_sp, gl, orb) = eval_node_snap_x(rt, n, &p, cur_r_x, old_rx, out_sp, ent_sp, steps, k.prev_shift[old_j].flags, (pinh.dx, ddx_px, node_old_rx, node_cur_rx, eff_shift_x), (pcold.in_scroll, !in_contained && drawn_exact && !edges_ulp, allow_ulp_xy, node_shift_contain_x), s)?;
                        (out_sp, any_gliding) = (next_sp, any_gliding | gl);
                        if let Some(prev_sx) = common_shift_x { if prev_sx.to_bits() != sx.to_bits() { return None; } } else { common_shift_x = Some(sx); }
                        if let Some(rb) = orb {
                            if let Some(prb) = common_outline_rebase {
                                if prb.0.to_bits() != rb.0.to_bits() || prb.1.to_bits() != rb.1.to_bits() || prb.2.to_bits() != rb.2.to_bits() { return None; }
                            } else { common_outline_rebase = Some(rb); }
                        }
                    } else {
                        if pcold.in_scroll {
                            let sy = in_scroll_y_edges_exact(rt, n, &p, row_h, s)?;
                            if d == 0 { root_scroll_y = Some(sy); }
                        }
                        out_sp = eval_node_snap_xy_rigid(rt, n, &p, cur_r_x, old_rx, cur_r_y, old_ry, out_sp, ent_sp, steps, k.prev_shift[old_j].flags, (ddx_px, ddy_px, node_cur_rx, node_ry), allow_ulp_xy)?;
                    }
                }
            } else if rt.paint.pixel_snap.or_init().node_gliding(n.id) || out_sp.is_some() {
                return None;
            }
            if j + 1 < end && rt.tree.node(j + 1).parent() == Some(j) {
                if depth >= MAX_STACK_DEPTH { return None; }
                let child_old_rx = pixel_snap::quantize_px(old_h.rigid[0] * s);
                let child_cur_rx = if node_shift_contain_x { pixel_snap::quantize_px(shift::shift_offset(old_h.rigid[0], ddx, s, pow2) * s) } else { child_old_rx };
                stack[depth] = (j, out_sp, steps, eff_op, next_grp, child_old_rx, child_cur_rx, inh::quantize_rigid_y(old_h.rigid[1], old_c.scroll_rigid_err, old_c.snap_phase, old_c.snap_phase_err, s));
                depth += 1;
            }
        }
    }
    let (shift_x, shift_y) = (common_shift_x.unwrap_or(ddx_px), ddy_px);
    if !shift_x.is_finite() || !shift_y.is_finite() || (any_gliding && (in_contained || any_ulp)) || (in_contained && (shift_x != ddx_px || shift_y != ddy_px)) { return None; }
    // Verify entering `snap_parent` translated identically with the child subtree (slack-width text
    // leaves already checked origin invariance; `SelfOrigin` roots reset `snap_parent` to `None`).
    if slack_text.is_none() && !root_is_self_contain {
        let (rest_ddx_px, rest_shift_x) = if contain_x_shifted { (0.0, 0.0) } else { (ddx_px, shift_x) };
        let ent_sp_ok = match (old_ent.snap_parent, pcold.snap_parent) {
            (None, None) => true,
            (Some(old_sp), Some(cur_sp)) if ddy == 0.0 && !is_visible => cur_sp.eq_bits(&old_sp.translate_rest_x(rest_ddx_px, rest_shift_x)) || old_sp.matches_gliding_x(&cur_sp, rest_ddx_px, rest_shift_x),
            (Some(old_sp), Some(cur_sp)) if ddy == 0.0 && any_gliding => old_sp.matches_gliding_x(&cur_sp, rest_ddx_px, rest_shift_x),
            (Some(old_sp), Some(cur_sp)) if ddy == 0.0 => cur_sp.eq_bits(&old_sp.translate_rest_x(rest_ddx_px, rest_shift_x))
                || resting_parent_x_matches(old_sp, cur_sp, drawn_to_rx(old_drawn0, s), [sr0[0], sr0[2]], ent_old_rigid_x, rigid_x, rest_shift_x),
            (Some(old_sp), Some(cur_sp)) => {
                let shifted = old_sp.translate_rest_xy(ddx_px, ddy_px, shift_x, shift_y);
                cur_sp.eq_bits(&shifted) || (!old_sp.left_moving() && !cur_sp.left_moving() && if !is_visible {
                    vis_clip[2] > vis_clip[0] && vis_clip[3] > vis_clip[1]
                        && cur_vp[2] > cur_vp[0] && cur_vp[3] > cur_vp[1]
                        && k.inh[o].cold.checked_sub(1).is_none_or(|c| k.inh_cold[c as usize].snap_parent.is_none())
                } else {
                    let x_ok = shifted.same_x_bits(&cur_sp) || {
                        let old_rx = drawn_to_rx(old_drawn0, s);
                        let (old_ra, old_rb) = (pixel_snap::quantize_px(old_rx[0] - rigid_x), pixel_snap::quantize_px(old_rx[1] - rigid_x));
                        let (cur_ra, cur_rb) = (pixel_snap::quantize_px(sr0[0] - rigid_x), pixel_snap::quantize_px(sr0[2] - rigid_x));
                        pixel_snap::resting(old_sp.rest(), 0, (old_ra, old_rb)).is_none()
                            && pixel_snap::resting(cur_sp.rest(), 0, (cur_ra, cur_rb)).is_none()
                    };
                    let y_ok = shifted.same_y_bits(&cur_sp) || if pcold.in_scroll {
                        root_scroll_y.is_some_and(|[u0, u1]| {
                            pixel_snap::resting(old_sp.rest(), 1, (u0 - ddy_px, u1 - ddy_px)).is_none()
                                && pixel_snap::resting(cur_sp.rest(), 1, (u0, u1)).is_none()
                        })
                    } else {
                        let rigid_y = inh::quantize_rigid_y(pinh.rigid[1], pcold.scroll_rigid_err, pcold.snap_phase, pcold.snap_phase_err, s);
                        let old_ry = drawn_to_ry(old_drawn0, s);
                        let (old_ra, old_rb) = (pixel_snap::quantize_px(old_ry[0] - rigid_y), pixel_snap::quantize_px(old_ry[1] - rigid_y));
                        let (cur_ra, cur_rb) = (pixel_snap::quantize_px(sr0[1] - rigid_y), pixel_snap::quantize_px(sr0[3] - rigid_y));
                        pixel_snap::resting(old_sp.rest(), 1, (old_ra, old_rb)).is_none()
                            && pixel_snap::resting(cur_sp.rest(), 1, (cur_ra, cur_rb)).is_none()
                    };
                    x_ok && y_ok
                })
            },
            _ => false,
        };
        if !ent_sp_ok { return None; }
    }
    let mode = if !is_visible {
        if !offscreen_still_hidden_xy(rt, i, r, sr, vis_clip, cur_vp, vp_edges, fade_changed, ddx_px, ddy_px) { return None; }
        shift::ShiftMode::Offscreen
    } else {
        let (is_int, no_inner) = (shift_x == shift_x.trunc() && shift_y == shift_y.trunc(), (sr.flags & (shift::INNER_CLIP | shift::HAS_LAYER)) == 0);
        if ((sr.flags & shift::HAS_ATLAS_GLYPH) != 0 && !is_int) || ((sr.flags & shift::HAS_UNBOXED_SHAPE) != 0 && (!is_int || !pow2))
            || (!is_int && (sr.extra_flags & (shift::HAS_CLIPPED_SHADOW | shift::HAS_SUB_HALF_PX)) != 0)
            || ((sr.extra_flags & shift::HAS_SUB_HALF_PX) != 0 && (shift_x != ddx_px || shift_y != ddy_px || any_ulp))
            || ((sr.flags & shift::HAS_OUTLINE_GLYPH) != 0 && (ddy != 0.0 || !any_gliding || !rt.text.draws_outline_glides() || common_outline_rebase.is_none()))
            || ((sr.flags & shift::INNER_ROUND) != 0 && (sr.flags & shift::HAS_TEXT_FADE) != 0)
            || ((clip_changed || fade_changed) && (reclip::blocked_by_mask_or_fade(pcold, (old_outer_clip, pinh_clip), (old_outer_paint_clip, vis_clip), (old_fo, old_pfo), no_inner)
                || (clip_changed && (sr.flags & (shift::HAS_LAYER | shift::INNER_ROUND)) != 0 && has_open_edge(old_outer_paint_clip))))
            || ((sr.flags & shift::INNER_CLIP) != 0 && ((pcold.rounded.is_some() && ((sr.flags & shift::HAS_LAYER) != 0 || clip_changed)) || ((sr.flags & shift::CLIP_HIT) != 0 && (shift_x != ddx_px || shift_y != ddy_px))))
            || !visible_safe_bounds_xy(sr, pcold, (prev_vp, cur_vp), (old_outer_clip, old_outer_paint_clip), (pinh_clip, vis_clip), (old_fo, old_pfo), (clip_changed, fade_changed, clip_edges | fade_edges | vp_edges), (ddx_px, ddy_px, shift_x, shift_y), slack_text)
        { return None; }
        shift::ShiftMode::Visible
    };
    let sp = shift::ShiftPlan {
        mode, ddx, ddy, ddy64: f64::from(ddy), ddx_px, ddy_px, shift_x, shift_y, old_dy: 0.0, new_dy: 0.0, old_rigid_y: 0.0, new_rigid_y: 0.0,
        old_scroll_dy_err: 0.0, new_scroll_dy_err: 0.0, old_scroll_rigid_err: 0.0, new_scroll_rigid_err: 0.0, has_scroll_err: false, recompute_drawn_y: false,
        old_outer_clip, old_outer_paint_clip, outer_clip: pinh_clip, outer_paint_clip: vis_clip, clip_changed, outer_group_rect: pcold.group_rect, group_rect_moved,
        outer_fade_origin: pcold.fade_origin, outer_paint_fade_origin: pcold.paint_fade_origin, fade_origin_changed: fade_changed, inh_base, inh_full, flags: sr.flags,
        contain: sr.contain, contain_x_shifted, outer_snap_steady_x: contain_plan.outer_snap_steady_x, outer_snap_contain_x: contain_plan.outer_snap_contain_x, snap_layer: 0, edge_clipped: false,
        origin_rebase_y: 0.0, snap_shift_int_delta: 0, outer_growth_bottom: None, growth_bottom_changed: false, growth_bottom_base_xor: 0,
    };
    Some(LayoutShiftPlan { sp, entering_snap_parent: pcold.snap_parent, entering_steps: pinh.snap_steps(), entering_dx: pinh.dx, entering_rigid_x: pinh.rigid[0], entering_in_scroll: pcold.in_scroll, any_gliding, recompute_drawn, slack_text, outline_x_rebase: common_outline_rebase })
}

fn patch_visible_clips_xy(clip: &mut [f32; 4], paint_clip: &mut [f32; 4], sp: &shift::ShiftPlan, has_clip: bool, in_layer: bool) {
    if in_layer {
        if sp.clip_changed {
            for e in 0..4 {
                if clip[e].to_bits() == sp.old_outer_clip[e].to_bits() { clip[e] = sp.outer_clip[e]; }
                else if has_clip && clip[e].abs() < reclip::OPEN_EDGE { clip[e] += if e % 2 == 0 { sp.shift_x } else { sp.shift_y }; }
            }
        } else if has_clip { shift::layers::shift_clip_against_outer(clip, sp.outer_clip, sp.shift_x, sp.shift_y); }
        shift::layers::shift_open_clip(paint_clip, sp.shift_x, sp.shift_y);
    } else if sp.clip_changed {
        reclip::patch_inh_clips(clip, paint_clip, sp.old_outer_clip, sp.outer_clip, sp.old_outer_paint_clip, sp.outer_paint_clip, has_clip, sp.shift_x, sp.shift_y);
    } else if has_clip {
        shift::layers::shift_clip_against_outer(clip, sp.outer_clip, sp.shift_x, sp.shift_y);
        shift::layers::shift_clip_against_outer(paint_clip, sp.outer_paint_clip, sp.shift_x, sp.shift_y);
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
    if closed.has_marker() { k.recs[parent].set_has_marker(true); }
    shift::fold_into_parent(nodes, &mut k.shift, closed, child, parent);
}


impl PaintKeepLayoutShiftCoreExt for RuntimeCore {
    /// Attempts rigid 2D layout-translation reuse: `Some(Some(len))` copied,
    /// `Some(None)` queued for debug verify, `None` rejected.
    #[allow(clippy::too_many_arguments)]
    fn try_keep_layout_shifted(
        &mut self, i: usize, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]),
        pcold_buf: Option<&InhCold>, inh: u64, inh_base: u64, glyph_count: &mut usize,
    ) -> Option<Option<usize>> {
        let (o, end) = (self.paint.keep.or_init().old[i] as usize, self.paint.keep.or_init().end[i] as usize);
        let plan = plan_layout_shift(self, i, o, end, pinh, pinh_clips, pcold_buf.unwrap_or_else(|| self.paint.inh_cold_of(pinh)), inh, inh_base)?;
        let r_imgs = self.paint.keep.or_init().prev[o].images(&self.paint.keep.or_init().prev_rec_extras);
        let (needs_images, imgs) = (r_imgs[1] > r_imgs[0] && plan.sp.mode == shift::ShiftMode::Visible, r_imgs[0] as usize..r_imgs[1] as usize);
        #[cfg(debug_assertions)]
        if !self.paint.keep.or_init().force_copy {
            if needs_images && !self.paint.keep.or_init().prev_images[imgs].iter().all(|h| self.images.can_hold(h)) {
                if self.paint.keep.or_init().track_reasons { self.paint.keep.or_insert().bump_pass_miss_reason(PaintKeepMissReason::ImageOrMedia); }
                return Some(None);
            }
            if !(self.paint.keep.or_init().verify_span.0..self.paint.keep.or_init().verify_span.1).contains(&i) {
                let n = self.tree.nodes.len();
                let k = self.paint.keep.or_insert();
                if k.verify_layout_shift.len() != n { k.verify_layout_shift.resize(n, None); }
                #[cfg(any(test, feature = "test-helpers"))]
                let had_slack = plan.slack_text.is_some();
                (k.verify[i], k.verify_layout_shift[i], k.verify_span) = (o as u32, Some(plan), (i, end));
                k.kept += end - i;
                #[cfg(any(test, feature = "test-helpers"))]
                if had_slack { k.last_slack_text_hits += 1; }
            }
            return Some(None);
        }
        if needs_images && !self.images.hold_all(&self.paint.keep.or_init().prev_images[imgs]) {
            if self.paint.keep.or_init().track_reasons { self.paint.keep.or_insert().bump_pass_miss_reason(PaintKeepMissReason::ImageOrMedia); }
            return Some(None);
        }
        self.copy_layout_shifted(i, o, end, plan, glyph_count);
        #[cfg(any(test, feature = "test-helpers"))]
        if plan.slack_text.is_some() { self.paint.keep.or_insert().last_slack_text_hits += 1; }
        let k = self.paint.keep.or_insert();
        k.hi = k.hi.max(end);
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
                if (self.paint.keep.or_init().prev_shift[o].extra_flags & shift::HAS_TRUE_OUTLINE) != 0 {
                    for j in i..end { if self.tree.node(j).text().is_some() { self.text.keep_outline_moving(self.tree.node(j).id.0); } }
                    self.paint.keep.or_insert().has_outlines = true;
                }
            }
        }
        self.paint.copy_kept_drawn_scale(i, o, len);
        self.paint.copy_kept_seen(i, o, len);
        self.paint.keep.or_insert().invalidate_scene_stamps(i, len);
        let (has_clip, has_layer, has_hover, has_sticky, has_self_contain) = ((sp.flags & shift::INNER_CLIP) != 0, (sp.flags & shift::HAS_LAYER) != 0, (sp.flags & shift::INNER_HOVER) != 0, self.tree.has_sticky, (sp.contain & shift::contain::CONTAIN_SELF) != 0);
        let (shift_round, rigid_x, n_nodes) = ((sp.flags & shift::INNER_ROUND) != 0 && sp.mode == shift::ShiftMode::Visible, pixel_snap::quantize_px(plan.entering_rigid_x * s), self.tree.nodes.len());
        let root_self_origin = self.tree.node(i).parent().and_then(|pr| self.paint.self_origin_delta.get(pr).copied()).map_or([0.0; 2], |(r, _)| r);
        let has_mods = !self.paint.keep.or_init().inh_mods.is_empty();
        let (eff_shift_x, mut last_cold, mut last_clip, mut last_mod, mut last_sticky) = ((rigid_x + 0.5).floor(), (0u32, 0u32), (0u16, 0u16), (0u32, 0u32), (0u16, 0u16));
        let (mut layer_end, mut round_end, mut self_contain_end, mut depth, mut stack) = (0usize, 0usize, 0usize, 0usize, [(0usize, None::<pixel_snap::Parent>, false, [0.0f32; 2]); MAX_STACK_DEPTH]);
        for d in 0..len {
            let (idx, old_idx) = (i + d, o + d);
            if has_layer && (self.paint.keep.or_init().prev_shift[old_idx].flags & shift::SELF_LAYER) != 0 { layer_end = layer_end.max((self.paint.keep.or_init().prev[old_idx].end as usize).saturating_sub(o)); }
            if shift_round && (self.tree.node(idx).vis.clip_radius.is_some() || self.tree.node(idx).vis.clip_corners.is_some()) { round_end = round_end.max((self.paint.keep.or_init().prev[old_idx].end as usize).saturating_sub(o)); }
            let is_self_origin = has_self_contain && self.tree.node(idx).vis.cold.get().and_then(|vc| vc.paint_contain) == Some(crate::el::PaintContain::SelfOrigin);
            if is_self_origin { self_contain_end = self_contain_end.max((self.paint.keep.or_init().prev[old_idx].end as usize).saturating_sub(o)); }
            let shift_contain_x = sp.ddx != 0.0 && (sp.contain_x_shifted || d < self_contain_end);
            let (ent_sp, ent_steps, ent_self_origin) = if d == 0 { (plan.entering_snap_parent, plan.entering_steps, root_self_origin) } else {
                let pr = self.tree.node(idx).parent().unwrap();
                while depth > 0 && stack[depth - 1].0 != pr { depth -= 1; }
                (stack[depth - 1].1, stack[depth - 1].2, stack[depth - 1].3)
            };
            let (old_drawn, old_h) = { let k = self.paint.keep.or_init(); (k.drawn[old_idx], k.inh[old_idx]) };
            let new_drawn = if let Some(sw) = plan.slack_text { [old_drawn[0], old_drawn[1], sw.new_drawn_w, old_drawn[3]] }
                else if plan.recompute_drawn { recompute_node_drawn(self, idx, old_h.dx, old_h.dy, s) }
                else { [expected_drawn_coord(old_drawn[0], sp.ddx, s, pow2), expected_drawn_coord(old_drawn[1], sp.ddy, s, pow2), old_drawn[2], old_drawn[3]] };
            self.paint.drawn[idx] = new_drawn;
            let (steps, mut h, old_cold) = (ent_steps || self.tree.node(idx).vis.cold.get().is_some_and(|c| c.motion_snaps), old_h, old_h.cold);
            if shift_contain_x { h.rigid[0] = shift::shift_offset(old_h.rigid[0], sp.ddx, s, pow2); }
            if has_mods && h.mod_id != 0 {
                let old_m = h.mod_id;
                h.mod_id = if old_m == last_mod.0 { last_mod.1 } else {
                    let pm = self.tree.node(idx).parent().map_or(0, |pr| self.paint.inh_scratch[pr].mod_id);
                    let m = inh::store_inh_mod_in(&mut self.paint.inh_mods, pm, self.paint.keep.or_init().inh_mods[old_m as usize - 1]);
                    last_mod = (old_m, m);
                    m
                };
            }
            let old_c = old_cold.checked_sub(1).map_or(InhCold::DEFAULT, |c| self.paint.keep.or_init().inh_cold[c as usize]);
            let (mut new_sp, mut sp_changed) = (old_c.snap_parent, false);
            if plan.slack_text.is_none() && !shift_contain_x && sp.mode == shift::ShiftMode::Visible && self.paint.keep.or_init().seen.get(old_idx).copied().unwrap_or(false) {
                if plan.any_gliding {
                    let node_id = self.tree.node(idx).id;
                    let p = self.scene.presented(node_id).unwrap();
                    let (_, next_sp, gl, _) = eval_node_snap_x(self, self.tree.node(idx), &p, drawn_to_rx(new_drawn, s), drawn_to_rx(old_drawn, s), old_c.snap_parent, ent_sp, steps, self.paint.keep.or_init().prev_shift[old_idx].flags, (plan.entering_dx, sp.ddx_px, rigid_x, rigid_x, eff_shift_x), (plan.entering_in_scroll, true, false, false), s).unwrap();
                    if gl { self.paint.pixel_snap.or_insert().commit_kept_x_glide(node_id, ent_sp); }
                    if old_c.snap_parent.is_some() { (new_sp, sp_changed) = (next_sp, true); }
                } else if let Some(old_sp) = old_c.snap_parent {
                    (new_sp, sp_changed) = (Some(old_sp.translate_rest_xy(sp.ddx_px, sp.ddy_px, sp.ddx_px, sp.ddy_px)), true);
                }
            }
            let shift_node_round = shift_round && d < round_end;
            if has_hover || shift_node_round || sp.group_rect_moved || sp.fade_origin_changed || sp_changed || shift_contain_x {
                let (mut cold, n) = (old_c, self.tree.node(idx));
                if has_hover || sp.group_rect_moved {
                    let ent_gr = if d == 0 { sp.outer_group_rect } else { let pc = self.paint.inh_scratch[n.parent().unwrap()].cold; if pc == 0 { inh::DEFAULT_GROUP_RECT } else { self.paint.inh_cold[pc as usize - 1].group_rect } };
                    cold.group_rect = if n.vis.tracks_hover_paint() || n.vis_flags.hover_group() {
                        shift_group_rect(self.scene.presented(n.id).unwrap().rect, [old_h.dx, old_h.dy], { let (w, h) = self.tree.geom(&self.commit.layout).size(n); [w, h] }, self.paint.row_h_at(idx), s, cold.group_hidden.then_some(ent_gr))
                    } else { ent_gr };
                }
                if sp.fade_origin_changed { (cold.fade_origin, cold.paint_fade_origin) = (sp.outer_fade_origin, sp.outer_paint_fade_origin); }
                if shift_node_round { shift::layers::shift_rounded_mask(&mut cold.rounded, sp.shift_x, sp.shift_y); }
                if shift_contain_x {
                    cold.snap_steady[0] = shift::shift_offset(cold.snap_steady[0], sp.ddx, s, pow2);
                    cold.snap_contain[0] = shift::shift_offset(cold.snap_contain[0], sp.ddx, s, pow2);
                }
                if sp_changed { cold.snap_parent = new_sp; }
                h.cold = intern_cold(&self.tree.nodes, &self.paint.inh_scratch, &mut self.paint.inh_cold, idx, cold);
            } else if old_cold != 0 {
                h.cold = shift::remap_kept_inh_cold_one(&self.tree.nodes, &self.paint.inh_scratch, &mut self.paint.inh_cold, self.paint.keep.or_init(), (i, o, idx), old_cold, &mut last_cold);
            }
            let cur_self_origin = if is_self_origin { [h.rigid[0], h.rigid[1]] } else { ent_self_origin };
            if cur_self_origin != [0.0; 2] { crate::runtime::paint::build::motion_cold::store_self_origin_delta_cold(&mut self.paint.self_origin_delta, n_nodes, idx, (cur_self_origin, [0.0; 2])); }
            let parent_cid = self.tree.node(idx).parent().map_or(inh::CLIP_DEFAULT, |pr| self.paint.inh_scratch[pr].clip_id);
            if has_clip || has_layer || sp.clip_changed {
                let (cur_c, cur_pc) = if sp.mode == shift::ShiftMode::Visible {
                    let (mut c, mut pc) = self.paint.keep.or_init().prev_inh_clips_of(&old_h);
                    patch_visible_clips_xy(&mut c, &mut pc, &sp, has_clip, d < layer_end);
                    (c, pc)
                } else {
                    let n = self.tree.node(idx);
                    let (lc, mut pc) = if d == 0 { (sp.outer_clip, sp.outer_paint_clip) } else { inh::resolve_inh_clips(&self.paint.inh_scratch[n.parent().unwrap()], &self.paint.inh_clips, &self.paint.inh_cold) };
                    if let Some(axes) = if n.vis.clip_radius.is_some() || n.vis.clip_corners.is_some() { Some(crate::el::ClipAxes::Both) } else { n.clip_axes() } {
                        pc = axes.intersect(pc, [new_drawn[0] * s, new_drawn[1] * s, (new_drawn[0] + new_drawn[2]) * s, (new_drawn[1] + new_drawn[3]) * s]);
                    }
                    (intersect(lc, pc), pc)
                };
                store_clip_pair(&self.tree.nodes, &mut self.paint, idx, &mut h, parent_cid, cur_c, cur_pc);
            } else if old_h.clip_id != inh::CLIP_DEFAULT && old_h.clip_id != inh::CLIP_OVERFLOW {
                if old_h.clip_id == last_clip.0 { h.clip_id = last_clip.1; } else {
                    let (c, pc) = self.paint.keep.or_init().inh_clips[(old_h.clip_id - 1) as usize];
                    store_clip_pair(&self.tree.nodes, &mut self.paint, idx, &mut h, parent_cid, c, pc);
                    if h.clip_id != inh::CLIP_OVERFLOW { last_clip = (old_h.clip_id, h.clip_id); }
                }
            }
            self.paint.inh_scratch[idx] = h;
            if has_sticky { self.scroll.sticky_frame.copy_shifted_one(idx, old_idx, &self.paint.keep.or_init().sticky_frame, sp.ddx, sp.ddy, &mut last_sticky); }
            if idx + 1 < end && self.tree.node(idx + 1).parent() == Some(idx) { stack[depth] = (idx, new_sp, steps, cur_self_origin); depth += 1; }
        }
        if sp.mode == shift::ShiftMode::Visible && !pow2 && (r.range_mask & RANGE_HIT_ANY) != 0 { recompute_non_pow2_hits(self, i, sp.outer_clip, bases, s); }
        let (root_up, k) = (self.tree.node(i).parent().map_or(0, |pr| (i - pr) as u32), self.paint.keep.or_insert());
        let deltas = reclip::RebaseDeltas::new(r.inst_start, r.extra_starts(&k.prev_rec_extras), bases, o, i);
        for d in 0..len {
            let (idx, p, mut ps) = (i + d, k.prev[o + d], k.prev_shift[o + d]);
            if let Some(sw) = plan.slack_text { (ps.bounds, ps.cull) = (sw.new_bounds, sw.new_cull); } else {
                ps.bounds = [ps.bounds[0] + sp.ddx_px, ps.bounds[1] + sp.ddy_px, ps.bounds[2] + sp.ddx_px, ps.bounds[3] + sp.ddy_px];
                ps.cull = [ps.cull[0] + sp.ddx_px, ps.cull[1] + sp.ddy_px, ps.cull[2] + sp.ddx_px, ps.cull[3] + sp.ddy_px];
            }
            let rewrite_origin_x = (d == 0 && sp.contain_x_shifted) || (d > 0 && (sp.contain_x_shifted || has_self_contain));
            if rewrite_origin_x || ps.origin_id != 0 {
                let mut prev_o = shift::resolve_shift_origin(&k.prev_shift_origins, ps.origin_id);
                if rewrite_origin_x { prev_o[2] = if d == 0 { plan.entering_rigid_x } else { self.paint.inh_scratch[self.tree.node(idx).parent().unwrap()].rigid[0] }; }
                ps.origin_id = shift::intern_shift_origin(&mut k.shift_origins, prev_o);
            }
            let new_inh = if d == 0 { ps.inh_base = sp.inh_base; sp.inh_full } else {
                let cpinh = self.paint.inh_scratch[self.tree.node(idx).parent().unwrap()];
                let cp_cold = if cpinh.cold == 0 { &InhCold::DEFAULT } else { &self.paint.inh_cold[cpinh.cold as usize - 1] };
                let cp_clips = inh::resolve_inh_clips(&cpinh, &self.paint.inh_clips, &self.paint.inh_cold);
                if !has_sticky && !shift_round && cp_cold.snap_parent.is_none() {
                    inh_key_from_base(ps.inh_base, [cpinh.dx, cpinh.dy, cpinh.rigid[0], cpinh.rigid[1]], [cp_cold.scroll_dy_err, cp_cold.scroll_rigid_err], cp_cold.snap_shift_int, [cp_cold.snap_steady[0], cp_cold.snap_contain[0], 0.0, 0.0], cp_cold.group_rect, cp_clips.0, cp_clips.1, cp_cold.fade_origin, cp_cold.paint_fade_origin)
                } else {
                    let mut cold = *cp_cold; cold.first_fade = 1.0;
                    let cp_mod = inh::resolve_inh_mod(&cpinh, &self.paint.inh_mods);
                    let (full, base) = inh_keys_for(&self.tree.nodes, has_sticky, &self.scroll.sticky_frame, self.paint.pixel_snap.or_init(), idx, &cpinh, cp_mod, cp_clips, &cold, cold.is_default_sans_clip_spill());
                    ps.inh_base = base; full
                }
            };
            k.shift[idx] = ps;
            k.recs[idx] = p.rebase_with_deltas(&deltas, &k.prev_rec_extras, &mut k.rec_extras, if d == 0 { root_up } else { p.up }, new_inh, false);
        }
        self.finish_kept_copy(i, o, len, r.inst_start, bases[0], (sp.mode == shift::ShiftMode::Visible).then_some([sp.shift_x, sp.shift_y]));
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintKeepLayoutShiftCoreExt {
    fn try_keep_layout_shifted(&mut self, i: usize, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]), pcold_buf: Option<&InhCold>, inh: u64, inh_base: u64, glyph_count: &mut usize) -> Option<Option<usize>>;
    fn copy_layout_shifted(&mut self, i: usize, o: usize, end: usize, plan: LayoutShiftPlan, glyph_count: &mut usize);
}
