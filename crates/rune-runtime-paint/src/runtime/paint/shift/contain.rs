//! Paint-containment (`El::paint_contained` / `El::paint_contained_self`) and settled
//! `snap_layer` verification for `PaintKeep` horizontal integer-pixel rigid shift reuse.

use crate::el::PaintContain;
use crate::runtime::paint::PaintSlotExt;
use crate::runtime::rect::intersect;

use super::super::reclip::{inset_fade_safe, safe_with_old};
use super::{Inh, InhCold, Node, RuntimeCore, ScaleMotion, ShiftNode, ShiftRec, f32_same, f64_same, grid, is_pow2_scale, pixel_snap, shift_offset};

/// Subtree contains an `El::paint_contained(origin)` node (`PaintContain::Origin`).
#[doc(hidden)] pub const CONTAIN_ORIGIN: u8 = 1 << 0;
/// Subtree contains an `El::paint_contained_self()` node (`PaintContain::SelfOrigin`).
#[doc(hidden)] pub const CONTAIN_SELF: u8 = 1 << 1;
/// Subtree nests `PaintContain::Origin` inside `PaintContain::SelfOrigin` (shifting would
/// cancel `SelfOrigin`'s rigid delta at `contain_at`).
#[doc(hidden)] pub const CONTAIN_NESTED_MIX: u8 = 1 << 2;
/// Subtree contains a paint-containment root that cannot shift rigidly bit-for-bit.
#[doc(hidden)] pub const CONTAIN_UNSHIFTABLE: u8 = 1 << 3;

#[doc(hidden)] pub use crate::runtime::paint::inh::{mix_eff_opacity, mix_growth_bottom};

/// Minimum entering effective opacity (`> 0.001`) allowed to reuse a `PaintKeep` subtree across
/// an isolating-layer fade without crossing any `> 0.001` or `< 1/512` threshold.
#[doc(hidden)] pub const EFF_OPACITY_MIN: f32 = 1.0 / 512.0;

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
fn match_eff_opacity_shift_base(
    sr_base: u64, new_base: u64, allow_rigid: bool,
    gb: (Option<f32>, Option<f32>), rigid: (([bool; 2], [f32; 2]), ([bool; 2], [f32; 2])),
    old_parent_h: Option<Inh>, pinh: &Inh,
    mods: (&[crate::runtime::paint::inh::InhMod], &[crate::runtime::paint::inh::InhMod]),
) -> Option<(bool, bool, u64, u64)> {
    let old_ph = old_parent_h?;
    let old_ho = crate::runtime::paint::inh::resolve_inh_mod(&old_ph, mods.0).hit_opacity;
    let new_ho = crate::runtime::paint::inh::resolve_inh_mod(pinh, mods.1).hit_opacity;
    if old_ph.opacity.to_bits() == pinh.opacity.to_bits() && old_ho.to_bits() == new_ho.to_bits() { return None; }
    let eff_xor = mix_eff_opacity(old_ph.opacity, old_ho) ^ mix_eff_opacity(pinh.opacity, new_ho);
    if eff_xor == 0 { return None; }
    let adj = sr_base ^ eff_xor;
    let (gb_changed, rigid_changed, base_xor) = if allow_rigid {
        match_offscreen_shift_base(adj, new_base, gb.0, gb.1, rigid.0, rigid.1)?
    } else {
        let (gb_changed, gb_xor) = match_growth_bottom_base(adj, new_base, gb.0, gb.1)?;
        (gb_changed, false, gb_xor)
    };
    Some((gb_changed, rigid_changed, base_xor ^ eff_xor, eff_xor))
}

/// Matches `sr_base` against `new_base`, checking exact/`growth_bottom`/`rigid_glide` inline and
/// falling back to the `#[cold]` `(opacity, hit_opacity)` XOR matcher only on mismatch.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[allow(clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub fn match_shift_base(
    sr_base: u64, new_base: u64, allow_rigid: bool,
    gb: (Option<f32>, Option<f32>), rigid: (([bool; 2], [f32; 2]), ([bool; 2], [f32; 2])),
    old_parent_h: Option<Inh>, pinh: &Inh,
    mods: (&[crate::runtime::paint::inh::InhMod], &[crate::runtime::paint::inh::InhMod]),
) -> Option<(bool, bool, u64, u64)> {
    let exact = if allow_rigid {
        match_offscreen_shift_base(sr_base, new_base, gb.0, gb.1, rigid.0, rigid.1)
    } else {
        match_growth_bottom_base(sr_base, new_base, gb.0, gb.1).map(|(g, x)| (g, false, x))
    };
    if let Some((gb_changed, rigid_changed, base_xor)) = exact {
        return Some((gb_changed, rigid_changed, base_xor, 0));
    }
    match_eff_opacity_shift_base(sr_base, new_base, allow_rigid, gb, rigid, old_parent_h, pinh, mods)
}

/// Verifies reusing `o..r_end` across an `(opacity, hit_opacity)` transition is bit-for-bit sound.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn eff_opacity_transition_ok(
    k: &super::super::PaintKeep, sr: ShiftRec, o: usize, r_end: usize,
    old_parent_h: Inh, old_h: Inh, cur_parent_h: Inh, pinh: &Inh,
    pmod: &crate::runtime::paint::inh::InhMod, pcold: &InhCold,
) -> bool {
    let old_mod = k.prev_inh_mod_of(&old_parent_h);
    let one = 1.0_f32.to_bits();
    let (old_a, new_a, old_ho, new_ho) = (old_parent_h.opacity, pinh.opacity, old_mod.hit_opacity, pmod.hit_opacity);
    !k.prev_inh_mods_mutated && (sr.extra_flags & super::HAS_EFF_OPACITY_SENSITIVE) == 0
        && (sr.flags & super::INNER_GROUP_HIDDEN) == 0 && !pcold.group_hidden
        && old_parent_h.opacity.to_bits() == old_h.opacity.to_bits() && old_parent_h.mod_id == old_h.mod_id
        && cur_parent_h.opacity.to_bits() == pinh.opacity.to_bits() && cur_parent_h.mod_id == pinh.mod_id
        && old_mod.paint_opacity.to_bits() == one && pmod.paint_opacity.to_bits() == one
        && old_mod.scale.to_bits() == pmod.scale.to_bits() && old_mod.group.to_bits() == pmod.group.to_bits()
        && old_mod.mark == pmod.mark && old_mod.turn == pmod.turn
        && old_a > EFF_OPACITY_MIN && old_a <= 1.0 && new_a > EFF_OPACITY_MIN && new_a <= 1.0
        && old_ho > 0.001 && old_ho <= 1.0 && new_ho > 0.001 && new_ho <= 1.0
        && !(if k.prev.is_empty() { k.has_prev_dot_cycle_in(o, r_end) } else { k.has_prev_dot_cycle_in_subtree(o) })
}

/// Chooses the replay mode for a stationary opacity fade with zero geometric or clip changes.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn stationary_fade_mode(r: super::super::PaintRec, sr: ShiftRec, is_offscreen: bool) -> super::ShiftMode {
    if is_offscreen && (sr.flags & super::SHIFT_OFF) != 0 && (sr.flags & (super::INNER_CLIP | super::HAS_LAYER)) == 0
        && r.inst_empty() && (r.range_mask & (super::super::RANGE_IMAGES | super::super::RANGE_HIT_ANY)) == 0
    { super::ShiftMode::Offscreen } else { super::ShiftMode::Visible }
}

/// True when all coordinate, scroll-residual, rigid-glide, and snap-layer inputs match verbatim
/// (0-ULP, zero delta) so a stationary isolating-layer opacity fade needs neither `grid()` checks,
/// scroll-magnitude caps, nor compensated vertical scroll-error rebasing.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn stationary_fade_coords_ok(
    pinh: &Inh,
    sr_origin: [f32; 4],
    pcold: &InhCold,
    old_cold: &InhCold,
    old_entering_cold: &InhCold,
    s: f32,
) -> bool {
    pinh.dx.is_finite()
        && pinh.dy.is_finite()
        && pinh.rigid[0].is_finite()
        && pinh.rigid[1].is_finite()
        && (pinh.dx * s).is_finite()
        && (pinh.dy * s).is_finite()
        && (pinh.rigid[0] * s).is_finite()
        && (pinh.rigid[1] * s).is_finite()
        && pinh.dx.to_bits() == sr_origin[0].to_bits()
        && pinh.dy.to_bits() == sr_origin[1].to_bits()
        && pinh.rigid[0].to_bits() == sr_origin[2].to_bits()
        && pinh.rigid[1].to_bits() == sr_origin[3].to_bits()
        && f64_same(pcold.scroll_dy_err, old_cold.scroll_dy_err)
        && f64_same(pcold.scroll_rigid_err, old_cold.scroll_rigid_err)
        && f64_same(pcold.scroll_dy_err, old_entering_cold.scroll_dy_err)
        && f64_same(pcold.scroll_rigid_err, old_entering_cold.scroll_rigid_err)
        && pcold.snap_layer == 0
        && old_cold.snap_layer == 0
        && old_entering_cold.snap_layer == 0
        && pcold.snap_steady[0].to_bits() == old_entering_cold.snap_steady[0].to_bits()
        && pcold.snap_contain[0].to_bits() == old_entering_cold.snap_contain[0].to_bits()
        && pcold.rigid_corr[0].is_finite()
        && pcold.rigid_corr[1].is_finite()
        && rigid_glide_eq(old_cold.rigid_gliding, old_cold.rigid_corr, pcold.rigid_gliding, pcold.rigid_corr)
        && rigid_glide_eq(old_entering_cold.rigid_gliding, old_entering_cold.rigid_corr, pcold.rigid_gliding, pcold.rigid_corr)
}

/// Bit-exact equality for `Option<f32>` (distinguishes `-0.0` / `+0.0` and `NaN` payloads).
#[inline(always)]
#[doc(hidden)] pub fn opt_f32_bits_eq(a: Option<f32>, b: Option<f32>) -> bool {
    match (a, b) {
        (Some(x), Some(y)) => x.to_bits() == y.to_bits(),
        (None, None) => true,
        _ => false,
    }
}

/// Verifies `sr_base` matches `new_base` up to an XOR transition of `growth_bottom`,
/// returning `(growth_bottom_changed, growth_bottom_base_xor)`.
#[inline(always)]
#[doc(hidden)] pub fn match_growth_bottom_base(
    sr_base: u64,
    new_base: u64,
    old_gb: Option<f32>,
    new_gb: Option<f32>,
) -> Option<(bool, u64)> {
    if opt_f32_bits_eq(old_gb, new_gb) {
        return (sr_base == new_base).then_some((false, 0));
    }
    let gb_xor = mix_growth_bottom(old_gb) ^ mix_growth_bottom(new_gb);
    ((sr_base ^ gb_xor) == new_base).then_some((true, gb_xor))
}

/// Canonical equality for inherited `(rigid_gliding, rigid_corr)` (matches `f32_same` and
/// `inh::rigid_glide_mask`, treating `-0.0` and `+0.0` as equal while preserving `NaN` bits).
#[inline(always)]
#[doc(hidden)] pub fn rigid_glide_eq(
    old_gliding: [bool; 2],
    old_corr: [f32; 2],
    new_gliding: [bool; 2],
    new_corr: [f32; 2],
) -> bool {
    old_gliding == new_gliding
        && f32_same(old_corr[0], new_corr[0])
        && f32_same(old_corr[1], new_corr[1])
}

/// Verifies `sr_base` matches `new_base` for a `ShiftMode::Offscreen` candidate, first trying the
/// exact `match_growth_bottom_base` check (so unchanged `apply_row_pose` glide overrides stay
/// matched without comparing against the parent) and otherwise accepting an XOR transition of
/// `(rigid_gliding, rigid_corr)`.
/// Returns `(growth_bottom_changed, rigid_glide_changed, combined_base_xor)`.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn match_offscreen_shift_base(
    sr_base: u64,
    new_base: u64,
    old_gb: Option<f32>,
    new_gb: Option<f32>,
    old_rigid: ([bool; 2], [f32; 2]),
    new_rigid: ([bool; 2], [f32; 2]),
) -> Option<(bool, bool, u64)> {
    if let Some((gb_changed, gb_xor)) = match_growth_bottom_base(sr_base, new_base, old_gb, new_gb) {
        return Some((gb_changed, false, gb_xor));
    }
    if rigid_glide_eq(old_rigid.0, old_rigid.1, new_rigid.0, new_rigid.1) {
        return None;
    }
    let gb_changed = !opt_f32_bits_eq(old_gb, new_gb);
    let gb_xor = if gb_changed { mix_growth_bottom(old_gb) ^ mix_growth_bottom(new_gb) } else { 0 };
    let rigid_xor = crate::runtime::paint::inh::rigid_glide_mask(old_rigid.0, old_rigid.1)
        ^ crate::runtime::paint::inh::rigid_glide_mask(new_rigid.0, new_rigid.1);
    if rigid_xor == 0 {
        return None;
    }
    let base_xor = gb_xor ^ rigid_xor;
    ((sr_base ^ base_xor) == new_base).then_some((gb_changed, true, base_xor))
}

/// True when an offscreen subtree inherits `(rigid_gliding, rigid_corr)` directly from its parent
/// on both frames without containment resets, non-uniform scroll children, or scaled snap layers.
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn offscreen_rigid_transition_ok(
    sr: ShiftRec,
    cur_parent_cold: &InhCold,
    old_entering_cold: &InhCold,
    old_cold: &InhCold,
    pcold: &InhCold,
) -> bool {
    sr.contain == 0
        && (sr.flags & super::HAS_NON_UNIFORM_SCROLL_CHILD) == 0
        && pcold.snap_layer == 0
        && old_entering_cold.snap_layer == 0
        && old_cold.snap_layer == 0
        && pcold.rigid_corr[0].is_finite()
        && pcold.rigid_corr[1].is_finite()
        && old_cold.rigid_corr[0].is_finite()
        && old_cold.rigid_corr[1].is_finite()
        && rigid_glide_eq(cur_parent_cold.rigid_gliding, cur_parent_cold.rigid_corr, pcold.rigid_gliding, pcold.rigid_corr)
        && rigid_glide_eq(old_entering_cold.rigid_gliding, old_entering_cold.rigid_corr, old_cold.rigid_gliding, old_cold.rigid_corr)
}

/// True when both `old_gb` and `new_gb` sit strictly below `sr.bounds[3]` (old and shifted)
/// with a `2.0 px` safety margin, so no `growth_card` inside `sr` clamps on either frame.
#[inline(always)]
#[doc(hidden)] pub fn growth_bottom_bounds_ok(
    sr: ShiftRec,
    old_gb: Option<f32>,
    new_gb: Option<f32>,
    ddy_px: f32,
    shift_y: f32,
) -> bool {
    let new_b3 = sr.bounds[3] + ddy_px.max(shift_y);
    old_gb.is_none_or(|gb| gb.is_finite() && gb > sr.bounds[3] + 2.0)
        && new_gb.is_none_or(|gb| gb.is_finite() && gb > new_b3 + 2.0)
}

/// Full safety check for reusing a subtree across a changing inherited `growth_bottom`.
#[allow(clippy::too_many_arguments)]
#[cfg_attr(not(target_arch = "wasm32"), inline(always))]
#[doc(hidden)] pub fn growth_bottom_shift_ok(
    sr: ShiftRec,
    old_gb: Option<f32>,
    old_node_gb: Option<f32>,
    new_gb: Option<f32>,
    old_pfo_b: f32,
    new_pfo_b: f32,
    row_mask_inactive: bool,
    ddy_px: f32,
    shift_y: f32,
) -> bool {
    if !row_mask_inactive || !opt_f32_bits_eq(old_gb, old_node_gb) {
        return false;
    }
    let old_at_gb = old_gb.is_some_and(|gb| (old_pfo_b - gb).abs() < 0.5);
    let new_at_gb = new_gb.is_some_and(|gb| (new_pfo_b - gb).abs() < 0.5);
    old_at_gb == new_at_gb && growth_bottom_bounds_ok(sr, old_gb, new_gb, ddy_px, shift_y)
}

/// Verified containment and snap-layer metadata carried by `ShiftPlan`.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct ContainPlan {
    #[doc(hidden)] pub contain_x_shifted: bool,
    #[doc(hidden)] pub outer_snap_steady_x: f32,
    #[doc(hidden)] pub outer_snap_contain_x: f32,
    #[doc(hidden)] pub snap_layer: u32,
}

impl ContainPlan {
    #[inline(always)]
    #[doc(hidden)] pub const fn stationary(pcold: &InhCold) -> Self {
        Self { contain_x_shifted: false, outer_snap_steady_x: pcold.snap_steady[0], outer_snap_contain_x: pcold.snap_contain[0], snap_layer: 0 }
    }
}

/// Classifies node `i`'s own `paint_contain` configuration during `note_painted`.
#[doc(hidden)] pub fn classify_node(rt: &RuntimeCore, i: usize, info: ShiftNode, c: &InhCold) -> u8 {
    let n = rt.tree.node(i);
    let Some(pc) = n.vis.cold.get().and_then(|vc| vc.paint_contain) else {
        return 0;
    };
    let s = rt.env.scale;
    let pow2 = is_pow2_scale(s);
    let max_mag = if pow2 { 65536.0 } else { 8192.0 };
    match pc {
        PaintContain::Origin(o) => {
            let parent_contain_x = n
                .parent()
                .map_or(0.0, |p| rt.paint.inh_cold_of(&rt.paint.inh_scratch[p]).snap_contain[0]);
            let next_rigid_x = rt.paint.inh_scratch[i].rigid[0];
            let away_from_half_q = |x: f32| {
                let q = x * s * 64.0;
                grid(x, s) == x || (q - q.round()).abs() < 0.49
            };
            let quant_safe = away_from_half_q(o[0]) && away_from_half_q(next_rigid_x);
            let nested_safe = parent_contain_x == 0.0
                || (grid(o[0], s) == o[0] && grid(parent_contain_x, s) == parent_contain_x);
            if o[0].is_finite()
                && o[1].is_finite()
                && o[0].abs() < max_mag
                && quant_safe
                && nested_safe
            {
                CONTAIN_ORIGIN
            } else {
                CONTAIN_ORIGIN | CONTAIN_UNSHIFTABLE
            }
        }
        PaintContain::SelfOrigin => {
            let (rest_o, live_delta) = rt
                .paint
                .self_origin_delta
                .get(i)
                .copied()
                .unwrap_or(([0.0; 2], [0.0; 2]));
            let rest_px_ok = pow2 || (rest_o[0] * s).fract() == 0.0;
            let active_self = info.can_snap
                && !info.gliding
                && n.above.is_none()
                && (rt.paint.inh_mod_of(&rt.paint.inh_scratch[i]).scale - 1.0).abs() <= 1e-5
                && c.snap_layer == 0
                && live_delta == [0.0; 2]
                && rest_o[0].is_finite()
                && rest_o[1].is_finite()
                && rest_o[0].abs() < max_mag
                && rest_px_ok
                && f32_same(c.snap_contain[0], rest_o[0])
                && f32_same(c.snap_steady[0], rest_o[0]);
            if active_self {
                CONTAIN_SELF
            } else {
                CONTAIN_SELF | CONTAIN_UNSHIFTABLE
            }
        }
    }
}

/// Folds child containment flags into parent `p`, marking `CONTAIN_NESTED_MIX` when a
/// `PaintContain::Origin` sits inside a `PaintContain::SelfOrigin` ancestor.
#[inline(always)]
#[doc(hidden)] pub fn fold_contain(parent_node: &Node, parent_contain: u8, child_contain: u8) -> u8 {
    let mut out = parent_contain | child_contain;
    if (child_contain & CONTAIN_ORIGIN) != 0
        && parent_node.vis.cold.get().and_then(|vc| vc.paint_contain)
            == Some(PaintContain::SelfOrigin)
    {
        out |= CONTAIN_NESTED_MIX;
    }
    out
}

/// Verifies `old_x -> new_x` (points) quantizes on the 1/64 px grid with an exact `ddx_px`
/// delta and preserves fractional rounding phase (`floor(q + 0.5) - q`), rejecting half-quantum
/// tie-break flips across zero under `f32::round()` (e.g. `0.4921875 -> -0.5078125` at 1x).
#[inline(always)]
fn rigid_quant_x_shift_ok(old_x: f32, new_x: f32, ddx_px: f32, s: f32) -> bool {
    let old_q = pixel_snap::quantize_px(old_x * s);
    let new_q = pixel_snap::quantize_px(new_x * s);
    if new_q - old_q != ddx_px {
        return false;
    }
    let old_eff = (old_q + 0.5).floor();
    let new_eff = (new_q + 0.5).floor();
    new_eff - old_eff == ddx_px && (old_eff - old_q).to_bits() == (new_eff - new_q).to_bits()
}

/// Verifies `primitives.rs`'s horizontal `contain_shift[0]` and `steady[0]` rounding phases stay
/// bit-identical across an integer-pixel `ddx_px` containment-origin shift.
#[inline]
#[doc(hidden)] pub fn origin_x_phase_eq(
    old_steady_x: f32,
    new_steady_x: f32,
    old_contain_x: f32,
    new_contain_x: f32,
    ddx_px: f32,
    s: f32,
) -> bool {
    let old_cpx = old_contain_x * s;
    let new_cpx = new_contain_x * s;
    let old_cshift = (old_cpx + 0.5).floor() - old_cpx;
    let new_cshift = (new_cpx + 0.5).floor() - new_cpx;
    if old_cshift.to_bits() != new_cshift.to_bits() {
        return false;
    }
    let old_st = pixel_snap::quantize_px(old_steady_x * s);
    let new_st = pixel_snap::quantize_px(new_steady_x * s);
    if new_st != old_st + ddx_px {
        return false;
    }
    let old_sshift = (old_st + 0.5).floor() - old_st;
    let new_sshift = (new_st + 0.5).floor() - new_st;
    old_sshift.to_bits() == new_sshift.to_bits()
}

/// Verifies paint-containment invariants for `keep::layout_shift::plan_layout_shift`, where node
/// presented rects translate by `(ddx, ddy)` while `pinh.dx`/`pinh.dy` stay fixed and
/// `pinh.rigid[0]` shifts by `ddx` only when an enclosing containment origin shifted rigidly.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn verify_layout_shift(
    rt: &RuntimeCore,
    sr: ShiftRec,
    sr_origin: [f32; 4],
    pinh: &Inh,
    pcold: &InhCold,
    old_entering_cold: &InhCold,
    old_parent_rigid_x: f32,
    old_out_rigid_x: f32,
    (ddx, ddy, ddx_px, ddy_px): (f32, f32, f32, f32),
    s: f32,
    pow2: bool,
) -> Option<ContainPlan> {
    if !pcold.snap_contain[0].is_finite()
        || !pcold.snap_contain[1].is_finite()
        || !pcold.snap_steady[0].is_finite()
        || !pcold.snap_steady[1].is_finite()
        || !old_entering_cold.snap_contain[0].is_finite()
        || !old_entering_cold.snap_steady[0].is_finite()
    {
        return None;
    }
    let steady_moved =
        pcold.snap_steady[0].to_bits() != old_entering_cold.snap_steady[0].to_bits();
    let contain_moved =
        pcold.snap_contain[0].to_bits() != old_entering_cold.snap_contain[0].to_bits();
    if steady_moved || contain_moved {
        if ddy != 0.0
            || ddx == 0.0
            || !pinh.rigid[0].is_finite()
            || !old_parent_rigid_x.is_finite()
            || !f32_same(old_parent_rigid_x, sr_origin[2])
            || !f32_same(pinh.rigid[0], shift_offset(sr_origin[2], ddx, s, pow2))
        {
            return None;
        }
        return verify_shift(
            rt,
            sr,
            sr_origin,
            pinh,
            pcold,
            old_entering_cold,
            old_out_rigid_x,
            (ddx, 0.0, ddx_px, 0.0, ddx_px, 0.0),
            false,
            s,
            pow2,
        );
    }
    if !pinh.rigid[0].is_finite()
        || !f32_same(pinh.rigid[0], sr_origin[2])
        || pinh.rigid[0].to_bits() != old_parent_rigid_x.to_bits()
    {
        return None;
    }
    let in_contained = sr.contain != 0
        || pcold.snap_contain != [0.0; 2]
        || pcold.snap_steady != [0.0; 2]
        || old_entering_cold.snap_contain != [0.0; 2]
        || old_entering_cold.snap_steady != [0.0; 2];
    if in_contained
        && (!ddx_px.is_finite()
            || !ddy_px.is_finite()
            || ddx_px != ddx_px.trunc()
            || ddy_px != ddy_px.trunc())
    {
        return None;
    }
    if sr.contain != 0
        && ((sr.contain & (CONTAIN_NESTED_MIX | CONTAIN_UNSHIFTABLE)) != 0
            || ((sr.contain & CONTAIN_SELF) != 0 && (ddy != 0.0 || ddx == 0.0)))
    {
        return None;
    }
    Some(ContainPlan {
        contain_x_shifted: false,
        outer_snap_steady_x: pcold.snap_steady[0],
        outer_snap_contain_x: pcold.snap_contain[0],
        snap_layer: 0,
    })
}

/// Verifies strict pixel-equivalence invariants for shifting a subtree that either contains
/// `paint_contain` roots, inherits a shifted horizontal containment origin, or sits inside a
/// settled `snap_layer != 0`.
///
/// Outside those three cases (`sr.contain == 0`, unchanged entering containment X, and
/// `snap_layer == 0`), returns immediately without constraining ordinary scroll shifts
/// (except guarding horizontal shifts inside a `paint_contained` ancestor against half-quantum
/// zero-crossing phase divergence).
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn verify_shift(
    rt: &RuntimeCore,
    sr: ShiftRec,
    sr_origin: [f32; 4],
    pinh: &Inh,
    pcold: &InhCold,
    old_entering_cold: &InhCold,
    old_out_rigid_x: f32,
    (ddx, ddy, ddx_px, ddy_px, shift_x, shift_y): (f32, f32, f32, f32, f32, f32),
    has_scroll_err: bool,
    s: f32,
    pow2: bool,
) -> Option<ContainPlan> {
    let steady_moved =
        pcold.snap_steady[0].to_bits() != old_entering_cold.snap_steady[0].to_bits();
    let contain_moved =
        pcold.snap_contain[0].to_bits() != old_entering_cold.snap_contain[0].to_bits();
    let contain_x_shifted = steady_moved || contain_moved;
    let has_layer = pcold.snap_layer != 0 || old_entering_cold.snap_layer != 0;
    let in_contained_x = pcold.snap_contain[0] != 0.0
        || pcold.snap_steady[0] != 0.0
        || old_entering_cold.snap_contain[0] != 0.0
        || old_entering_cold.snap_steady[0] != 0.0;
    if sr.contain == 0 && !contain_x_shifted && !has_layer {
        if ddx != 0.0
            && in_contained_x
            && (!ddx_px.is_finite()
                || ddx_px != ddx_px.trunc()
                || shift_x != ddx_px
                || !rigid_quant_x_shift_ok(sr_origin[2], pinh.rigid[0], ddx_px, s))
        {
            return None;
        }
        return Some(ContainPlan {
            contain_x_shifted: false,
            outer_snap_steady_x: pcold.snap_steady[0],
            outer_snap_contain_x: pcold.snap_contain[0],
            snap_layer: 0,
        });
    }

    // Strict horizontal integer physical-pixel rigid shift only: no vertical motion, no
    // fractional pixel phase shift, no rigid glide, and no compensated vertical scroll error.
    if ddy != 0.0
        || ddy_px != 0.0
        || shift_y != 0.0
        || has_scroll_err
        || !ddx_px.is_finite()
        || ddx_px != ddx_px.trunc()
        || shift_x != ddx_px
        || pcold.rigid_gliding[0]
        || old_entering_cold.rigid_gliding[0]
        || pcold.rigid_corr[0] != 0.0
        || old_entering_cold.rigid_corr[0] != 0.0
        || !rigid_quant_x_shift_ok(sr_origin[2], pinh.rigid[0], ddx_px, s)
        || !rigid_quant_x_shift_ok(old_out_rigid_x, shift_offset(old_out_rigid_x, ddx, s, pow2), ddx_px, s)
    {
        return None;
    }

    if (sr.contain & (CONTAIN_NESTED_MIX | CONTAIN_UNSHIFTABLE)) != 0 {
        return None;
    }

    if contain_x_shifted {
        // A nested `PaintContain::Origin` cancels a shifting ancestor's `snap_contain[0]` delta.
        if !steady_moved || !contain_moved || (sr.contain & CONTAIN_ORIGIN) != 0 {
            return None;
        }
        let exp_steady = shift_offset(old_entering_cold.snap_steady[0], ddx, s, pow2);
        let exp_contain = shift_offset(old_entering_cold.snap_contain[0], ddx, s, pow2);
        if pcold.snap_steady[0].to_bits() != exp_steady.to_bits()
            || pcold.snap_contain[0].to_bits() != exp_contain.to_bits()
        {
            return None;
        }
        if !origin_x_phase_eq(
            old_entering_cold.snap_steady[0],
            pcold.snap_steady[0],
            old_entering_cold.snap_contain[0],
            pcold.snap_contain[0],
            ddx_px,
            s,
        ) {
            return None;
        }
    }

    if has_layer
        && (pcold.snap_layer != old_entering_cold.snap_layer
            || pinh.scale_motion != ScaleMotion::Still
            || (sr.contain & CONTAIN_SELF) != 0
            || !rt.paint.pixel_snap.or_init().layer_horizontal_shift_ok(pcold.snap_layer, ddx_px))
    {
        return None;
    }

    Some(ContainPlan {
        contain_x_shifted,
        outer_snap_steady_x: pcold.snap_steady[0],
        outer_snap_contain_x: pcold.snap_contain[0],
        snap_layer: pcold.snap_layer,
    })
}

/// Verifies a visible shifted subtree stays strictly inside its pre-shift safe region on the old
/// frame and strictly inside its post-shift safe region on the new frame, so no clipped-out child
/// becomes newly visible, no visible child gets newly clipped, and inner clips never collide with
/// outer clip edges.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn visible_safe_bounds(
    sr: ShiftRec,
    pcold: &InhCold,
    old_rounded: Option<([f32; 4], [f32; 4])>,
    (prev_vp, cur_vp): ([f32; 4], [f32; 4]),
    (old_outer_clip, old_outer_paint_clip): ([f32; 4], [f32; 4]),
    (pinh_clip, vis_clip): ([f32; 4], [f32; 4]),
    (old_fade_origin, old_paint_fade_origin): ([f32; 4], [f32; 4]),
    (clip_changed, fade_origin_changed, check_edges): (bool, bool, u8),
    (ddx, ddy, ddx_px, ddy_px, shift_x, shift_y): (f32, f32, f32, f32, f32, f32),
) -> bool {
    let vp_changed = prev_vp.map(f32::to_bits) != cur_vp.map(f32::to_bits);
    if vp_changed
        && (!(prev_vp[2] > prev_vp[0] && prev_vp[3] > prev_vp[1])
            || !(cur_vp[2] > cur_vp[0] && cur_vp[3] > cur_vp[1]))
    {
        return false;
    }
    let mut new_safe = intersect(intersect(pinh_clip, vis_clip), cur_vp);
    let mut old_safe = if clip_changed {
        safe_with_old(prev_vp, old_outer_clip, old_outer_paint_clip)
    } else if vp_changed {
        intersect(intersect(pinh_clip, vis_clip), prev_vp)
    } else {
        new_safe
    };
    // Keep clear of inherited soft-edge fades on both paint and hit channels (old and new).
    new_safe = inset_fade_safe(new_safe, pcold.paint_fade, pcold.paint_fade_origin);
    new_safe = inset_fade_safe(new_safe, pcold.fade, pcold.fade_origin);
    let (old_fo, old_pfo) = if fade_origin_changed {
        (old_fade_origin, old_paint_fade_origin)
    } else {
        (pcold.fade_origin, pcold.paint_fade_origin)
    };
    old_safe = inset_fade_safe(old_safe, pcold.paint_fade, old_pfo);
    old_safe = inset_fade_safe(old_safe, pcold.fade, old_fo);
    for (safe, rd) in [(&mut old_safe, old_rounded), (&mut new_safe, pcold.rounded)] {
        if let Some((mask, radii)) = rd {
            let e = radii.map(crate::render::corner_extent);
            if ddx != 0.0 || (check_edges & 0b0101) != 0 {
                safe[0] = safe[0].max(mask[0] + e[0].max(e[3]));
                safe[2] = safe[2].min(mask[2] - e[1].max(e[2]));
            }
            if ddy != 0.0 || (check_edges & 0b1010) != 0 {
                safe[1] = safe[1].max(mask[1] + e[0].max(e[1]));
                safe[3] = safe[3].min(mask[3] - e[2].max(e[3]));
            }
        }
    }
    let pad = 3.0;
    for (axis, axis_moved, dpx, sh) in [
        (1usize, ddy != 0.0, ddy_px, shift_y),
        (0, ddx != 0.0, ddx_px, shift_x),
    ] {
        let lo_moved = axis_moved || (check_edges & (1 << axis)) != 0;
        let hi_moved = axis_moved || (check_edges & (1 << (axis + 2))) != 0;
        if lo_moved
            && (sr.bounds[axis] < old_safe[axis] + pad
                || sr.bounds[axis] + dpx.min(sh) < new_safe[axis] + pad)
        {
            return false;
        }
        if hi_moved
            && (sr.bounds[axis + 2] > old_safe[axis + 2] - pad
                || sr.bounds[axis + 2] + dpx.max(sh) > new_safe[axis + 2] - pad)
        {
            return false;
        }
    }
    true
}

/// Allows flat, non-layered, non-rounded, non-faded, non-hit, non-text subtrees without inner
/// clips to scroll-shift while straddling a rectangular outer clip edge, provided every node in
/// the subtree was visible on the previous frame and remains strictly visible (with a `3.0 px`
/// safety margin inside both `snaps` and `visible` cull bounds) on both the old and new frames.
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn edge_clip_flat_rect_ok(
    rt: &RuntimeCore,
    i: usize,
    o: usize,
    sr: ShiftRec,
    pcold: &InhCold,
    (prev_vp, cur_vp): ([f32; 4], [f32; 4]),
    (old_outer_clip, old_outer_paint_clip): ([f32; 4], [f32; 4]),
    (pinh_clip, vis_clip): ([f32; 4], [f32; 4]),
    (clip_changed, fade_origin_changed): (bool, bool),
    (ddx_px, ddy_px, shift_x, shift_y): (f32, f32, f32, f32),
) -> bool {
    const DISALLOWED_FLAGS: u16 = super::HAS_LAYER
        | super::INNER_ROUND
        | super::INNER_CLIP
        | super::HAS_TEXT_FADE
        | super::HAS_HIT
        | super::HAS_ATLAS_GLYPH
        | super::HAS_OUTLINE_GLYPH;
    if (sr.flags & DISALLOWED_FLAGS) != 0
        || sr.contain != 0
        || pcold.snap_layer != 0
        || pcold.rounded.is_some()
        || pcold.fade != [0.0; 4]
        || pcold.paint_fade != [0.0; 4]
        || fade_origin_changed
    {
        return false;
    }
    if clip_changed
        && (old_outer_clip.map(f32::to_bits) != old_outer_paint_clip.map(f32::to_bits)
            || pinh_clip.map(f32::to_bits) != vis_clip.map(f32::to_bits))
    {
        return false;
    }
    let old_clip = if clip_changed {
        old_outer_paint_clip
    } else {
        vis_clip
    };
    if !(old_clip[2] > old_clip[0] && old_clip[3] > old_clip[1])
        || !(vis_clip[2] > vis_clip[0] && vis_clip[3] > vis_clip[1])
    {
        return false;
    }
    let old_vis = intersect(old_clip, prev_vp);
    let new_vis = intersect(vis_clip, cur_vp);
    if !(old_vis[2] > old_vis[0] && old_vis[3] > old_vis[1])
        || !(new_vis[2] > new_vis[0] && new_vis[3] > new_vis[1])
    {
        return false;
    }
    let k = rt.paint.keep.or_init();
    let len = k.subtree_len[i] as usize;
    if len == 0 || !k.subtrees_dense_preorder(i, o, len) || o + len > k.drawn.len() || o + len > k.seen.len() {
        return false;
    }
    let s = rt.env.scale;
    let pad = 3.0;
    let dx_lo = ddx_px.min(shift_x);
    let dx_hi = ddx_px.max(shift_x);
    let dy_lo = ddy_px.min(shift_y);
    let dy_hi = ddy_px.max(shift_y);
    for d in 0..len {
        let idx = i + d;
        let old_idx = o + d;
        if !k.seen.get(old_idx).copied().unwrap_or(false) {
            return false;
        }
        let n = rt.tree.node(idx);
        // Outer shadow bands (`bands::push_shadow_rel`) clamp their skipped hole against
        // `inst.clip`, so shadow-bearing subtrees must repaint when straddling a clip edge.
        if n.text().is_some()
            || !n.vis.shadows.is_empty()
            || rt.motion.has_retreating_shadows(n.id)
            || n.vis.cold.get().is_some_and(|c| c.dot_cycle.is_some())
        {
            return false;
        }
        let dr = k.drawn[old_idx];
        let rx0 = dr[0] * s;
        let ry0 = dr[1] * s;
        let rx1 = (dr[0] + dr[2]) * s;
        let ry1 = (dr[1] + dr[3]) * s;
        if !rx0.is_finite() || !ry0.is_finite() || !rx1.is_finite() || !ry1.is_finite() {
            return false;
        }
        if rx1 <= old_vis[0] + pad
            || rx0 >= old_vis[2] - pad
            || ry1 <= old_vis[1] + pad
            || ry0 >= old_vis[3] - pad
            || rx1 + dx_lo <= new_vis[0] + pad
            || rx0 + dx_hi >= new_vis[2] - pad
            || ry1 + dy_lo <= new_vis[1] + pad
            || ry0 + dy_hi >= new_vis[3] - pad
        {
            return false;
        }
    }
    true
}
