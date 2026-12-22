//! Eligibility guards, stepped-origin delta helpers, and rigid-glide checks for `shift::plan`.

use crate::runtime::paint::PaintSlotExt;

use super::{
    HAS_ATLAS_GLYPH, HAS_CLIPPED_SHADOW, HAS_OUTLINE_GLYPH, HAS_SUB_HALF_PX, HAS_UNBOXED_SHAPE,
    Inh, InhCold, PaintKeep, RuntimeCore, ShiftPlan, ShiftRec, contain, cycle, f32_same, f64_same,
    grid, inh, is_pow2_scale, pixel_snap,
};

#[derive(Clone, Copy)]
pub(super) struct VisibleRigidPx {
    pub(super) new_r: [f32; 2],
    pub(super) old_r: [f32; 2],
    pub(super) new_eff: [f32; 2],
    pub(super) old_eff: [f32; 2],
    pub(super) dpx: [f32; 2],
    pub(super) shift: [f32; 2],
}

#[inline(always)]
pub(super) fn pinh_can_shift(pmod: &inh::InhMod, pinh: &Inh, pcold: &InhCold) -> bool {
    !(pmod.scale != 1.0
        || pcold.anchor != pcold.anchor_to
        || pmod.turn != 0
        || pinh.in_cache()
        || pinh.skip_paint()
        || pinh.anchor_hidden()
        || pcold.cover != [0.0; 2]
        || pcold.press_off_by != [0.0; 2]
        || !pcold.scroll_dy_err.is_finite()
        || !pcold.scroll_rigid_err.is_finite()
        || !pcold.snap_phase_err.is_finite()
        || pcold.snap_parent.is_some_and(|p| p.left_moving()))
}

#[cold]
#[inline(never)]
pub(super) fn touches_scroll_hold(rt: &RuntimeCore, k: &PaintKeep, i: usize) -> bool {
    let i_end = i + k.subtree_len[i] as usize;
    rt.scroll.requests.keeps().any(|keep| {
        let Some(hold) = &keep.hold else { return false; };
        let Some(h_idx) = rt.tree.index_of_path(&hold.path) else { return true; };
        let h_end = h_idx + k.subtree_len.get(h_idx).copied().unwrap_or(1) as usize;
        (i <= h_idx && h_idx < i_end) || (h_idx <= i && i < h_end)
    })
}

#[inline(always)]
pub(super) fn stepped_origin_delta(k: &PaintKeep, i: usize, old_cold: &InhCold, pcold: &InhCold, s: f32) -> Option<(f64, f32, i64)> {
    match k.stepped_origin_for(i) {
        Some(delta) if delta.is_finite() => {
            let (rebase_y, delta_px) = (delta as f32, delta * f64::from(s));
            if f64::from(rebase_y) != delta
                || !pcold.in_scroll
                || pcold.snap_layer != 0
                || old_cold.snap_layer != 0
                || !delta_px.is_finite()
                || delta_px != delta_px.trunc()
            {
                return None;
            }
            let shift_int = delta_px as i64;
            if (shift_int as f32) as i64 != shift_int
                || pcold.snap_shift_int != old_cold.snap_shift_int.saturating_sub(shift_int)
            {
                return None;
            }
            Some((delta, rebase_y, shift_int))
        }
        Some(_) => None,
        None if pcold.snap_shift_int != old_cold.snap_shift_int => None,
        None => Some((0.0, 0.0, 0)),
    }
}

#[inline(always)]
pub(super) fn resolve_scroll_deltas(
    pinh: &Inh, sr_origin: [f32; 4], pcold: &InhCold, old_cold: &InhCold,
    (delta_origin, origin_rebase_y): (f64, f32), has_scroll_err: bool,
) -> Option<(f32, f32, f64)> {
    let ddx = pinh.dx - sr_origin[0];
    let ddy = if origin_rebase_y != 0.0 {
        (f64::from(pinh.dy) - (f64::from(sr_origin[1]) + delta_origin)) as f32
    } else {
        pinh.dy - sr_origin[1]
    };
    if !ddx.is_finite() || !ddy.is_finite() || (pinh.rigid[0] - sr_origin[2]) != ddx {
        return None;
    }
    let ddy64 = if has_scroll_err {
        let ddy64 = (f64::from(pinh.dy) + pcold.scroll_dy_err) - (f64::from(sr_origin[1]) + old_cold.scroll_dy_err + delta_origin);
        let dr64 = (f64::from(pinh.rigid[1]) + pcold.scroll_rigid_err) - (f64::from(sr_origin[3]) + old_cold.scroll_rigid_err + delta_origin);
        if !ddy64.is_finite() || !dr64.is_finite() || (ddy64 - dr64).abs() > 1e-11 || (ddy64 != 0.0) != (ddy != 0.0) {
            return None;
        }
        ddy64
    } else {
        if (pinh.rigid[1] - sr_origin[3]) != ddy { return None; }
        f64::from(ddy)
    };
    Some((ddx, ddy, ddy64))
}

#[inline(always)]
pub(super) fn check_grid_and_recompute_y(
    pinh: &Inh, sr_origin: [f32; 4], pcold: &InhCold, old_cold: &InhCold,
    (ddy, ddy64, origin_rebase_y): (f32, f64, f32), (s, stationary_fade, has_scroll_err): (f32, bool, bool),
) -> Option<bool> {
    if !stationary_fade && (grid(pinh.dx, s) != pinh.dx || grid(sr_origin[0], s) != sr_origin[0]) { return None; }
    let recompute_drawn_y = if has_scroll_err {
        let exact_pow2_delta = is_pow2_scale(s) && f64_same(pcold.scroll_dy_err, old_cold.scroll_dy_err)
            && f64::from(ddy) == ddy64 && grid(pinh.dy, s) == pinh.dy && grid(sr_origin[1], s) == sr_origin[1];
        (ddy != 0.0 || origin_rebase_y != 0.0) && !exact_pow2_delta
    } else {
        if !stationary_fade && (grid(pinh.dy, s) != pinh.dy || grid(sr_origin[1], s) != sr_origin[1]) { return None; }
        false
    };
    let max_mag_x = if is_pow2_scale(s) { 65536.0 } else { 8192.0 };
    let max_mag_y = if is_pow2_scale(s) || (has_scroll_err && pcold.in_scroll) { 65536.0 } else { 8192.0 };
    if !stationary_fade && (pinh.dx.abs() >= max_mag_x || pinh.dy.abs() >= max_mag_y
        || sr_origin[0].abs() >= max_mag_x || sr_origin[1].abs() >= max_mag_y
        || pinh.rigid[0].abs() >= max_mag_x || pinh.rigid[1].abs() >= max_mag_y
        || sr_origin[2].abs() >= max_mag_x || sr_origin[3].abs() >= max_mag_y)
    {
        return None;
    }
    Some(recompute_drawn_y)
}

#[inline(always)]
pub(super) fn visible_rigid_shift_ok(
    rt: &RuntimeCore, sr: ShiftRec, pcold: &InhCold, (old_cold, old_entering_cold): (&InhCold, &InhCold),
    px: &VisibleRigidPx, rigid_glide_changed: bool,
) -> bool {
    let is_int_shift = px.shift[0] == px.shift[0].trunc() && px.shift[1] == px.shift[1].trunc();
    let corr_on_grid = if rigid_glide_changed {
        px.new_r[0].abs() < 131_072.0 && px.new_r[1].abs() < 131_072.0
            && px.old_r[0].abs() < 131_072.0 && px.old_r[1].abs() < 131_072.0
            && ((px.old_eff[0] - px.old_eff[0].round()).abs() >= 1.0 / 256.0
                || (px.old_eff[1] - px.old_eff[1].round()).abs() >= 1.0 / 256.0)
    } else {
        rigid_corr_shift_safe(pcold, old_cold, old_entering_cold)
    };
    let no_frac_extra = (sr.extra_flags & (HAS_CLIPPED_SHADOW | HAS_SUB_HALF_PX)) != 0;
    if (rigid_glide_changed && (!corr_on_grid || (sr.flags & HAS_UNBOXED_SHAPE) != 0 || no_frac_extra))
        || (!is_int_shift && (!corr_on_grid || (sr.flags & (HAS_ATLAS_GLYPH | HAS_UNBOXED_SHAPE)) != 0 || no_frac_extra))
        || ((sr.extra_flags & HAS_SUB_HALF_PX) != 0 && (px.shift[0] != px.dpx[0] || px.shift[1] != px.dpx[1]))
    {
        return false;
    }
    let next_gliding = pcold.rigid_gliding[0] || pcold.rigid_gliding[1];
    let next_subpx = (px.new_eff[0] - px.new_eff[0].round()).abs() >= 1.0 / 256.0
        || (px.new_eff[1] - px.new_eff[1].round()).abs() >= 1.0 / 256.0;
    if (sr.flags & HAS_OUTLINE_GLYPH) != 0
        && (!rt.text.draws_outline_glides() || !next_gliding || !next_subpx || !corr_on_grid)
    {
        return false;
    }
    !((sr.flags & HAS_ATLAS_GLYPH) != 0 && next_gliding && next_subpx && rt.text.draws_outline_glides())
}

/// True when inherited `rigid_gliding` and `rigid_corr` did not change between the previous and
/// current frames and `rigid_corr` sits on the exact `1/64` px grid (including `[0.0; 2]` as well
/// as constant `hold_corr` / target-locked resting-grid corrections `round(raw) - raw`).
#[inline(always)]
#[doc(hidden)] pub fn rigid_corr_shift_safe(pcold: &InhCold, old_cold: &InhCold, old_entering_cold: &InhCold) -> bool {
    pcold.rigid_gliding == old_cold.rigid_gliding
        && pcold.rigid_gliding == old_entering_cold.rigid_gliding
        && f32_same(pcold.rigid_corr[0], old_cold.rigid_corr[0])
        && f32_same(pcold.rigid_corr[1], old_cold.rigid_corr[1])
        && f32_same(pcold.rigid_corr[0], old_entering_cold.rigid_corr[0])
        && f32_same(pcold.rigid_corr[1], old_entering_cold.rigid_corr[1])
        && pcold.rigid_corr[0].is_finite()
        && pcold.rigid_corr[1].is_finite()
        && pixel_snap::quantize_px(pcold.rigid_corr[0]) == pcold.rigid_corr[0]
        && pixel_snap::quantize_px(pcold.rigid_corr[1]) == pcold.rigid_corr[1]
}

#[inline(always)]
fn rigid_corr_quantized_pair(c: [f32; 2]) -> bool {
    c[0].is_finite() && c[1].is_finite() && c[0].abs() <= 1.0 && c[1].abs() <= 1.0
        && pixel_snap::quantize_px(c[0]) == c[0] && pixel_snap::quantize_px(c[1]) == c[1]
}

/// True when any previous-frame `DotCycle` lies inside `start..end` (linear scan preserves parity
/// under `layer_paint_order` reordering).
#[inline(always)]
pub(super) fn prev_dot_cycles_in_range(dots: &[cycle::dot_cycle::KeptDotCycle], start: usize, end: usize) -> bool {
    dots.iter().any(|kd| kd.node >= start && kd.node < end)
}

#[inline]
pub(super) fn plan_rigid_glide_changed(rt: &RuntimeCore, i: usize, plan: &ShiftPlan) -> bool {
    let xor = plan.growth_bottom_base_xor ^ plan.eff_opacity_base_xor;
    if !plan.growth_bottom_changed { return xor != 0; }
    let k = rt.paint.keep.or_init();
    let old_gb = rt.tree.node(i).parent()
        .and_then(|pr| k.old.get(pr).copied()).and_then(|po| k.inh.get(po as usize))
        .and_then(|ph| ph.cold.checked_sub(1)).and_then(|c| k.inh_cold.get(c as usize))
        .and_then(|ic| ic.growth_bottom);
    xor != (contain::mix_growth_bottom(old_gb) ^ contain::mix_growth_bottom(plan.outer_growth_bottom))
}

/// True when previous and current `rigid_corr` values are finite, bounded (`<= 1.0 px`), quantized
/// to `1/64` px, share the same `rigid_gliding` mask, and match the previous entering parent state.
#[inline(always)]
#[doc(hidden)] pub fn rigid_corr_transition_safe(pcold: &InhCold, old_cold: &InhCold, old_entering_cold: &InhCold) -> bool {
    pcold.rigid_gliding == old_cold.rigid_gliding
        && pcold.rigid_gliding == old_entering_cold.rigid_gliding
        && f32_same(old_cold.rigid_corr[0], old_entering_cold.rigid_corr[0])
        && f32_same(old_cold.rigid_corr[1], old_entering_cold.rigid_corr[1])
        && rigid_corr_quantized_pair(pcold.rigid_corr)
        && rigid_corr_quantized_pair(old_cold.rigid_corr)
}
