//! Outlined `#[cold] #[inline(never)]` helpers for `cycle::scroll`:
//! rewind-exact verification, non-pow2 baseline capture, horizontal/vertical scroll stepping,
//! bounds/snap bailout validation, hand-scroll hover wake, and slow/non-uniform `apply_scroll_steps`
//! rebasing (inner clips, layers, rounded masks, hover group rects, and sticky frames).

#![forbid(unsafe_code)]

use crate::runtime::paint::PaintSlotExt;
use crate::runtime::paint::inh::InhCold;
use super::super::super::shift::SELF_LAYER;
use super::*;

pub(super) struct SteppedX {
    pub(super) axis: AxisScroll, pub(super) moved_hand: bool, pub(super) source: Option<crate::ScrollSource>,
}

pub(super) struct SteppedY {
    pub(super) offset: f64, pub(super) mode: scroll_mode::ScrollMode,
    pub(super) moving: bool, pub(super) moved_hand: bool, pub(super) source: Option<crate::ScrollSource>,
}

pub(super) struct ValidatedStep {
    pub(super) step: [f32; 2], pub(super) total_step: [f32; 2],
    pub(super) target_snap: [f32; 2], pub(super) next_raw: [f32; 2],
}

pub(super) struct SlowSlot<'a> {
    pub(super) node: usize, pub(super) end: usize, pub(super) hits: HitRanges,
    pub(super) vp_clip: [f32; 4], pub(super) vp_pclip: [f32; 4], pub(super) flags: u16, pub(super) s: f32,
    pub(super) base: Option<&'a PaintedScrollBase>, pub(super) base_clip_ids: &'a [u16],
    pub(super) base_cold_ids: &'a [u32], pub(super) update_sticky_frame: bool,
}

#[cold] #[inline(never)]
fn sign_safe(lo: f32, hi: f32, delta_px: f32) -> bool {
    (lo > 0.0 && lo + delta_px > 0.0) || (hi < 0.0 && hi + delta_px < 0.0)
}

#[cold] #[inline(never)]
pub(super) fn check_rewind_exact(rt: &RuntimeCore, j: usize, id: NodeId, d: [f32; 4], s: f32) -> bool {
    let h = rt.paint.inh_scratch[j];
    rt.scene_presented_at(j, id).is_some_and(|p| {
        let [rx0, ry0, rx1, ry1] = p.rect.edges();
        let (x, y, w, hp) = (rx0 + h.dx, ry0 + h.dy, rx1 - rx0, ry1 - ry0);
        x.to_bits() == d[0].to_bits() && y.to_bits() == d[1].to_bits()
            && w.to_bits() == d[2].to_bits() && hp.to_bits() == d[3].to_bits()
            && grid(x, s) == x && grid(y, s) == y && grid(w, s) == w && grid(hp, s) == hp
            && x.abs() < 32768.0 && y.abs() < 32768.0 && w < 32768.0 && hp < 32768.0
    })
}

#[cold] #[inline(never)]
pub(super) fn capture_painted_base(
    rt: &RuntimeCore, painted_base: Option<PaintedScrollBase>,
    (v, end, agg_flags): (usize, usize, u16), v_inh: [f32; 4], ranges: &HitRanges,
) -> PaintedScrollBase {
    let mut b = painted_base.unwrap_or_default();
    b.v_inh = v_inh;
    b.drawn.clear(); b.drawn.extend(rt.paint.drawn[v + 1..end].iter().map(|d| [d[0], d[1]]));
    b.inh.clear(); b.inh.extend(rt.paint.inh_scratch[v + 1..end].iter().map(|h| [h.dx, h.dy, h.rigid[0], h.rigid[1]]));
    if rt.tree.has_sticky && rt.scroll.sticky_frame.len() == rt.tree.slot_cap() {
        if b.sticky_frame.retained_bytes() == 0 { b.sticky_frame = rt.scroll.sticky_frame.slice_clone(v + 1..end); }
        else { b.sticky_frame.prepare_reusing_ancestors(end - (v + 1), None); b.sticky_frame.copy_range_from(0, v + 1, end - (v + 1), &rt.scroll.sticky_frame); }
    } else { b.sticky_frame.clear(); }
    b.hits.clear(); b.hits.extend(rt.hit.hits[ranges.hits.clone()].iter().map(|&(_, r)| r));
    b.wheel.clear(); b.wheel.extend(rt.hit.wheel_hits[ranges.wheel.clone()].iter().map(|&(_, r)| r));
    b.overlay.clear(); b.overlay.extend_from_slice(&rt.hit.overlay_hits[ranges.overlay.clone()]);
    b.help.clear(); b.help.extend(rt.hit.help_hits[ranges.help.clone()].iter().map(|&(_, r, _, _)| r));
    b.drop.clear(); b.drop.extend(rt.hit.drop_hits[ranges.drop.clone()].iter().map(|&(_, r, _)| r));
    b.group_rects.clear();
    if (agg_flags & INNER_HOVER) != 0 {
        for j in v + 1..end {
            let m = rt.tree.node(j);
            if m.vis.tracks_hover_paint() || m.vis_flags.hover_group() {
                b.group_rects.push((j, rt.paint.inh_cold_of(&rt.paint.inh_scratch[j]).group_rect));
            }
        }
    }
    b
}

#[cold] #[inline(never)]
pub(super) fn step_scroll_x(
    st: &ScrollState, mut next_x: AxisScroll, step_dt: f32, scale_f64: f64, (land_wheels, settled): (bool, bool),
) -> Result<SteppedX, &'static str> {
    if st.tween[0].is_some() { return Err("motion: a scroll"); }
    let frame = scroll_mode::XFrame { spring: st.spring, dt: step_dt, catch_up: false, scale: scale_f64, land_wheel: land_wheels, settled };
    let stepped = next_x.motion.step(&mut next_x.offset, next_x.max, frame);
    if !stepped.moving || next_x.offset <= 0.0 || next_x.offset >= next_x.max { return Err("motion: a scroll"); }
    Ok(SteppedX { axis: next_x, moved_hand: stepped.by_hand, source: stepped.source })
}

#[cold] #[inline(never)]
pub(super) fn step_scroll_y(st: &ScrollState, x_v: f32, step_dt: f32, scale_f64: f64, land_wheels: bool) -> Result<SteppedY, &'static str> {
    let (mut next_offset, mut next_mode, mut moving, mut moved_hand, mut source) =
        (st.offset, st.mode, false, false, None);
    drop(scroll_mode::step(&mut next_mode, scroll_mode::Event::Step { x_v }));
    let before = next_offset;
    match next_mode {
        scroll_mode::ScrollMode::Glide { v: vel, to: aim, direct, .. } => {
            if st.tween[1].is_some() { return Err("motion: a scroll"); }
            let to = aim.offset().map_or(st.max, |t| t.min(st.max));
            if next_offset >= st.max && to >= st.max { return Err("motion: a scroll"); }
            let mut g = Some(vel);
            if !scroll_offset::glide_axis(st.glide_spring(), &mut next_offset, &mut g, to, step_dt) { return Err("motion: a scroll"); }
            let nv = g.ok_or("motion: a scroll")?;
            next_mode = next_mode.to_glide_with(nv, aim, direct);
            moved_hand = direct;
            if (next_offset - before).abs() > 1e-6 {
                source = Some(if direct { crate::ScrollSource::Direct } else if matches!(aim, GlideTo::Snap(_)) { crate::ScrollSource::Momentum } else { crate::ScrollSource::Programmatic });
            }
            moving = true;
        }
        scroll_mode::ScrollMode::Momentum { v: vel, .. } if vel.abs() > 1.0 => {
            let decay = (-SCROLL_DECAY * step_dt).exp();
            next_offset += f64::from(vel * (1.0 - decay) / SCROLL_DECAY);
            if next_offset <= 0.0 || next_offset >= st.max { return Err("motion: a scroll"); }
            next_mode = next_mode.to_momentum(vel * decay);
            if (next_offset - before).abs() > 1e-6 { source = Some(crate::ScrollSource::Momentum); }
            moving = true;
        }
        scroll_mode::ScrollMode::Wheel { mut curve, .. } => {
            curve.follow(next_offset);
            if curve.target() > st.max { curve.retarget(st.max, scale_f64); }
            if land_wheels { curve.advance(f64::INFINITY, false); } else { curve.advance(f64::from(step_dt), false); }
            next_offset = if curve.done() { scroll_wheel::on_grid_or_end(curve.value(), st.max, scale_f64) } else { curve.value().clamp(0.0, st.max) };
            curve.applied(next_offset);
            moved_hand = true;
            if (next_offset - before).abs() > 1e-6 { source = Some(crate::ScrollSource::Direct); }
            if curve.done() || next_offset <= 0.0 || next_offset >= st.max { return Err("motion: a scroll"); }
            next_mode = next_mode.to_wheel(curve);
            moving = true;
        }
        scroll_mode::ScrollMode::Momentum { .. } | scroll_mode::ScrollMode::Pinned(_) => return Err("motion: a scroll"),
        scroll_mode::ScrollMode::Rest(_) => {}
    }
    if moving && (next_offset.clamp(0.0, st.max) - next_offset).abs() > 1e-6 { return Err("motion: a scroll"); }
    drop(scroll_mode::step(&mut next_mode, scroll_mode::Event::Laid(None)));
    Ok(SteppedY { offset: next_offset, mode: next_mode, moving, moved_hand, source })
}

#[cold] #[inline(never)]
pub(super) fn validate_scroll_step(rt: &RuntimeCore, sl: &ScrollSlot, [ddx, ddy, total_ddx, total_ddy]: [f32; 4]) -> Result<ValidatedStep, &'static str> {
    if !total_ddx.is_finite() || !total_ddy.is_finite() || !ddx.is_finite() || !ddy.is_finite() { return Err("motion: a scroll"); }
    let s = sl.s;
    if sl.has_rewind_target
        && (!sl.rewind_exact || grid(ddx, s) != ddx || grid(ddy, s) != ddy || total_ddx.abs() >= 32768.0 || total_ddy.abs() >= 32768.0)
        && rt.motion.rewind_recording()
    { return Err("motion: a scroll"); }
    let (new_rx, new_ry) = (sl.painted_rigid[0] + total_ddx, sl.painted_rigid[1] + total_ddy);
    let max_mag = if is_pow2_scale(s) { 65536.0 } else { 8192.0 };
    if new_rx.abs() >= max_mag || new_ry.abs() >= max_mag { return Err("motion: a scroll"); }
    let target_snap = [effective_coord(new_rx, 0.0, s, sl.rigid_gliding[0]), effective_coord(new_ry, sl.snap_phase, s, sl.rigid_gliding[1])];
    let paint_snap = [effective_coord(sl.painted_rigid[0], 0.0, s, sl.rigid_gliding[0]), effective_coord(sl.painted_rigid[1], sl.snap_phase, s, sl.rigid_gliding[1])];
    let (step_x, step_y) = (target_snap[0] - sl.applied_snap[0], target_snap[1] - sl.applied_snap[1]);
    let is_int_step = step_x == step_x.trunc() && step_y == step_y.trunc();
    if !is_int_step && (sl.flags & (HAS_ATLAS_GLYPH | HAS_UNBOXED_SHAPE)) != 0 { return Err("motion: a scroll"); }
    let next_gliding = sl.rigid_gliding[0] || sl.rigid_gliding[1];
    let next_subpx = (target_snap[0] - target_snap[0].round()).abs() >= 1.0 / 256.0 || (target_snap[1] - target_snap[1].round()).abs() >= 1.0 / 256.0;
    if (sl.flags & HAS_OUTLINE_GLYPH) != 0 && (!rt.text.draws_outline_glides() || !next_gliding || !next_subpx) { return Err("motion: a scroll"); }
    if (sl.flags & HAS_ATLAS_GLYPH) != 0 && next_gliding && next_subpx && rt.text.draws_outline_glides() { return Err("motion: a scroll"); }
    let (tsx, tsy, tdpx, tdpy) = (target_snap[0] - paint_snap[0], target_snap[1] - paint_snap[1], total_ddx * s, total_ddy * s);
    if (sl.flags & INNER_CLIP) != 0 && (sl.flags & CLIP_HIT) != 0 && (tsx != tdpx || tsy != tdpy) { return Err("motion: a scroll"); }
    if sl.has_vis_bounds {
        if total_ddy != 0.0 && (!sign_safe(sl.vis_bounds[1], sl.vis_bounds[3], tdpy)
            || sl.vis_bounds[1] < sl.safe[1] + SAFE_PAD || sl.vis_bounds[3] > sl.safe[3] - SAFE_PAD
            || sl.vis_bounds[1] + tdpy.min(tsy) < sl.safe[1] + SAFE_PAD
            || sl.vis_bounds[3] + tdpy.max(tsy) > sl.safe[3] - SAFE_PAD) { return Err("motion: a scroll"); }
        if total_ddx != 0.0 && (!sign_safe(sl.vis_bounds[0], sl.vis_bounds[2], tdpx)
            || sl.vis_bounds[0] < sl.safe[0] + SAFE_PAD || sl.vis_bounds[2] > sl.safe[2] - SAFE_PAD
            || sl.vis_bounds[0] + tdpx.min(tsx) < sl.safe[0] + SAFE_PAD
            || sl.vis_bounds[2] + tdpx.max(tsx) > sl.safe[2] - SAFE_PAD) { return Err("motion: a scroll"); }
    }
    if sl.has_span {
        if total_ddy != 0.0 && (sl.span_min_hi[1] + tdpy < sl.vis_vp[1] + SAFE_PAD || sl.span_max_lo[1] + tdpy > sl.vis_vp[3] - SAFE_PAD) { return Err("motion: a scroll"); }
        if total_ddx != 0.0 && (sl.span_min_hi[0] + tdpx < sl.vis_vp[0] + SAFE_PAD || sl.span_max_lo[0] + tdpx > sl.vis_vp[2] - SAFE_PAD) { return Err("motion: a scroll"); }
    }
    if total_ddy != 0.0 && ((sl.off_max_lo[1].is_finite() && sl.off_max_lo[1] + tdpy >= sl.vis_vp[1] - SAFE_PAD)
        || (sl.off_min_hi[1].is_finite() && sl.off_min_hi[1] + tdpy <= sl.vis_vp[3] + SAFE_PAD)) { return Err("motion: a scroll"); }
    if total_ddx != 0.0 && ((sl.off_max_lo[0].is_finite() && sl.off_max_lo[0] + tdpx >= sl.vis_vp[0] - SAFE_PAD)
        || (sl.off_min_hi[0].is_finite() && sl.off_min_hi[0] + tdpx <= sl.vis_vp[2] + SAFE_PAD)) { return Err("motion: a scroll"); }
    let next_raw = [pixel_snap::quantize_px(new_rx * s), pixel_snap::quantize_px(new_ry * s + sl.snap_phase)];
    Ok(ValidatedStep { step: [step_x, step_y], total_step: [tsx, tsy], target_snap, next_raw })
}

#[cold] #[inline(never)]
fn earliest_scroll_hold_due(rt: &RuntimeCore, now: f64) -> Option<f64> {
    let phased_hold_due = (rt.pointer.hover_held() && rt.tracks_hand_scroll_hover())
        .then(|| rt.scroll.wheel_phased_hover_hold_due(now))
        .flatten();
    rt.scroll.scrolls.values()
        .flat_map(|st| [st.nudge.due(), st.hand.due()])
        .flatten()
        .chain(phased_hold_due)
        .min_by(f64::total_cmp)
}

#[cold] #[inline(never)]
pub(super) fn note_hand_scroll_hover(rt: &mut RuntimeCore, node_id: NodeId) {
    rt.note_hand_scroll_frame(node_id, rt.clock);
    let due = earliest_scroll_hold_due(rt, rt.clock);
    rt.wake_for_scroll_hold(due);
}

#[cold] #[inline(never)]
pub(super) fn apply_scroll_slow(rt: &mut RuntimeCore, sl: &SlowSlot<'_>, step: &ScrollStep, (base_clips_len, base_cold_len, base_sticky_len): (usize, usize, usize)) {
    let (s, pow2) = (sl.s, is_pow2_scale(sl.s));
    let (has_inner, has_layer, has_round, has_hover) =
        ((sl.flags & INNER_CLIP) != 0, (sl.flags & HAS_LAYER) != 0, (sl.flags & INNER_ROUND) != 0, (sl.flags & INNER_HOVER) != 0);
    if let Some(b) = sl.base {
        for ((_, r), &br) in rt.hit.hits[sl.hits.hits.clone()].iter_mut().zip(&b.hits) { *r = shift_rect(br, step.total_ddx, step.total_ddy); }
        for ((_, r), &br) in rt.hit.wheel_hits[sl.hits.wheel.clone()].iter_mut().zip(&b.wheel) { *r = shift_rect(br, step.total_ddx, step.total_ddy); }
        for (r, &br) in rt.hit.overlay_hits[sl.hits.overlay.clone()].iter_mut().zip(&b.overlay) { *r = shift_rect(br, step.total_ddx, step.total_ddy); }
        for ((_, r, _, _), &br) in rt.hit.help_hits[sl.hits.help.clone()].iter_mut().zip(&b.help) { *r = shift_rect(br, step.total_ddx, step.total_ddy); }
        for ((_, r, _), &br) in rt.hit.drop_hits[sl.hits.drop.clone()].iter_mut().zip(&b.drop) { *r = shift_rect(br, step.total_ddx, step.total_ddy); }
    } else {
        shift_hit_rects(rt, &sl.hits, step.ddx, step.ddy);
    }
    rt.hit.invalidate_grids();
    if has_inner || has_layer { rt.paint.inh_clips.truncate(base_clips_len); }
    if has_round || has_hover { rt.paint.inh_cold.truncate(base_cold_len); }
    if sl.update_sticky_frame && sl.base.is_some() { rt.scroll.sticky_frame.truncate_frames(base_sticky_len); }
    let mut layer_root: Option<usize> = None;
    for (d, j) in (sl.node + 1..sl.end).enumerate() {
        if has_layer && (rt.paint.keep.or_init().shift[j].flags & SELF_LAYER) != 0 && layer_root.is_none_or(|lr| !rt.tree.contains_descendant(lr, j)) {
            layer_root = Some(j);
        }
        let mut h = rt.paint.inh_scratch[j];
        let old_d = rt.paint.drawn[j];
        if let Some(b) = sl.base {
            shift_inh_from(&mut h, b.inh[d], (step.total_ddx, step.total_ddy), s, false);
            let bd = b.drawn[d];
            let nx = if step.total_ddx == 0.0 { bd[0] } else { grid(bd[0] + step.total_ddx, s) };
            let ny = if step.total_ddy == 0.0 { bd[1] } else { grid(bd[1] + step.total_ddy, s) };
            rt.paint.drawn[j] = [nx, ny, old_d[2], old_d[3]];
        } else {
            let src = [h.dx, h.dy, h.rigid[0], h.rigid[1]];
            shift_inh_from(&mut h, src, (step.ddx, step.ddy), s, pow2);
            rt.paint.drawn[j] = [old_d[0] + step.ddx, old_d[1] + step.ddy, old_d[2], old_d[3]];
        }
        if has_inner || has_layer {
            let mut orig = h;
            orig.clip_id = sl.base_clip_ids[d];
            let (mut c, mut pc) = rt.paint.inh_clips_of(&orig);
            shift::layers::shift_clip_against_outer(&mut c, sl.vp_clip, step.total_step_x, step.total_step_y);
            if layer_root.is_some_and(|lr| rt.tree.contains_descendant(lr, j)) { shift::layers::shift_open_clip(&mut pc, step.total_step_x, step.total_step_y); }
            else { shift::layers::shift_clip_against_outer(&mut pc, sl.vp_pclip, step.total_step_x, step.total_step_y); }
            let parent_cid = rt.tree.node(j).parent().map_or(inh::CLIP_DEFAULT, |p| rt.paint.inh_scratch[p].clip_id);
            rt.paint.set_inh_clips(&mut h, parent_cid, c, pc);
        }
        if has_round || has_hover {
            let m = rt.tree.node(j);
            let parent_cold = m.parent().map_or(0, |p| rt.paint.inh_scratch[p].cold);
            let src_cold = sl.base_cold_ids[d];
            let mut cold = if src_cold == 0 { InhCold::DEFAULT } else { rt.paint.inh_cold[src_cold as usize - 1] };
            if has_hover {
                if m.vis.tracks_hover_paint() || m.vis_flags.hover_group() {
                    let br = sl.base.and_then(|b| b.group_rects.binary_search_by_key(&j, |&(idx, _)| idx).ok().map(|k| b.group_rects[k].1)).unwrap_or(cold.group_rect);
                    cold.group_rect = shift_rect(br, step.total_ddx, step.total_ddy);
                } else {
                    cold.group_rect = if parent_cold == 0 { inh::DEFAULT_GROUP_RECT } else { rt.paint.inh_cold[parent_cold as usize - 1].group_rect };
                }
            }
            if has_round { shift::layers::shift_rounded_mask(&mut cold.rounded, step.total_step_x, step.total_step_y); }
            h.cold = if cold == InhCold::DEFAULT { 0 }
                else if parent_cold != 0 && rt.paint.inh_cold[parent_cold as usize - 1] == cold { parent_cold }
                else { let nc = rt.paint.inh_cold.len() as u32 + 1; rt.paint.inh_cold.push(cold); nc };
        }
        rt.paint.inh_scratch[j] = h;
        if sl.update_sticky_frame {
            let (sf, dx, dy) = sl.base.and_then(|b| b.sticky_frame.get(d).copied()).map_or_else(|| (rt.scroll.sticky_frame[j], step.ddx, step.ddy), |sf| (sf, step.total_ddx, step.total_ddy));
            rt.scroll.sticky_frame.set(j, [sf[0], sf[1], sf[2] + dy, sf[3] + dy, sf[4], sf[5], sf[6] + dx, sf[7] + dx]);
        }
    }
    if sl.node + 1 < sl.end { rt.paint.bump_drawn_gen(); }
    let vh = rt.paint.inh_scratch[sl.node];
    let (src, delta, p2) = if let Some(b) = sl.base { (b.v_inh, (step.total_ddx, step.total_ddy), false) } else { ([vh.dx, vh.dy, vh.rigid[0], vh.rigid[1]], (step.ddx, step.ddy), pow2) };
    shift_inh_from(&mut rt.paint.inh_scratch[sl.node], src, delta, s, p2);
}
