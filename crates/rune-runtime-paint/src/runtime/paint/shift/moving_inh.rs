//! Moving/resizing inherited rounded-clip mask and scrolled settled-scale-layer checks for
//! `PaintKeep`'s `shift::plan`, replay, and debug self-check.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use crate::runtime::paint::PaintSlotExt;
use crate::runtime::paint::inh::{self, Inh, InhCold, mix_round_mask, mix_scale_anchors};
use crate::runtime::paint::keep::reclip::OPEN_EDGE;

use super::{
    HAS_LAYER, HAS_NON_UNIFORM_SCROLL_CHILD, HAS_OWN_INH_HANDLE, HAS_TEXT_FADE, HAS_UNBOXED_SHAPE,
    INNER_CLIP, INNER_ROUND, RuntimeCore, ScaleMotion, ShiftRec, contain, f32_same, grid,
};

/// Verified XOR-masked transitions for window-coordinate inherited state (`InhCold::rounded`,
/// scale anchor positions, and `LayerSnap`'s vertical `[rigid[1], shift[1]]`).
#[derive(Clone, Copy, Default)]
#[doc(hidden)]
pub struct MovingInhPlan {
    /// Combined XOR delta contributed by `mix_round_mask`, `mix_scale_anchors`, and
    /// `LayerSnap::y_mix` (also folded into `ShiftPlan::growth_bottom_base_xor`).
    #[doc(hidden)] pub base_xor: u64,
    #[doc(hidden)] pub rounded_changed: bool,
    #[doc(hidden)] pub anchors_changed: bool,
    #[doc(hidden)] pub layer_y_changed: bool,
    #[doc(hidden)] pub old_rounded: Option<([f32; 4], [f32; 4])>,
    #[doc(hidden)] pub outer_rounded: Option<([f32; 4], [f32; 4])>,
}

impl MovingInhPlan {
    #[doc(hidden)] pub const NONE: Self = Self {
        base_xor: 0,
        rounded_changed: false,
        anchors_changed: false,
        layer_y_changed: false,
        old_rounded: None,
        outer_rounded: None,
    };

    #[inline(always)]
    #[doc(hidden)] pub const fn any(self) -> bool {
        self.rounded_changed || self.anchors_changed || self.layer_y_changed
    }
}

/// Window-coordinate scale anchor positions copied from the entering parent during shift replay.
#[derive(Clone, Copy)]
pub(super) struct ScaleAnchors {
    anchor: [f32; 2],
    anchor_to: [f32; 2],
    still_a: [f32; 2],
    still_to: [f32; 2],
    held_a: [f32; 2],
    held_to: [f32; 2],
    exact_anchor_y: f64,
    exact_anchor_to_y: f64,
}

impl ScaleAnchors {
    #[inline(always)]
    pub(super) fn from_cold(c: &InhCold) -> Self {
        Self {
            anchor: c.anchor,
            anchor_to: c.anchor_to,
            still_a: c.still.1,
            still_to: c.still.2,
            held_a: c.held.1,
            held_to: c.held.2,
            exact_anchor_y: c.exact_anchor_y,
            exact_anchor_to_y: c.exact_anchor_to_y,
        }
    }

    #[inline(always)]
    pub(super) fn apply_to(self, c: &mut InhCold) {
        c.anchor = self.anchor;
        c.anchor_to = self.anchor_to;
        c.still.1 = self.still_a;
        c.still.2 = self.still_to;
        c.held.1 = self.held_a;
        c.held.2 = self.held_to;
        c.exact_anchor_y = self.exact_anchor_y;
        c.exact_anchor_to_y = self.exact_anchor_to_y;
    }
}

#[inline(always)]
pub(super) fn rounded_bits_eq(
    a: Option<([f32; 4], [f32; 4])>,
    b: Option<([f32; 4], [f32; 4])>,
) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some((am, ar)), Some((bm, br))) => {
            am.map(f32::to_bits) == bm.map(f32::to_bits)
                && ar.map(f32::to_bits) == br.map(f32::to_bits)
        }
        _ => false,
    }
}

#[inline(always)]
pub(super) fn scale_anchors_bits_eq(a: &InhCold, b: &InhCold) -> bool {
    let f64_canon = |v: f64| if v == 0.0 { 0 } else { v.to_bits() };
    a.has_exact_anchor == b.has_exact_anchor
        && a.anchor.map(f32::to_bits) == b.anchor.map(f32::to_bits)
        && a.anchor_to.map(f32::to_bits) == b.anchor_to.map(f32::to_bits)
        && a.still.0.to_bits() == b.still.0.to_bits()
        && a.still.1.map(f32::to_bits) == b.still.1.map(f32::to_bits)
        && a.still.2.map(f32::to_bits) == b.still.2.map(f32::to_bits)
        && a.held.0.to_bits() == b.held.0.to_bits()
        && a.held.1.map(f32::to_bits) == b.held.1.map(f32::to_bits)
        && a.held.2.map(f32::to_bits) == b.held.2.map(f32::to_bits)
        && f64_canon(a.exact_anchor_y) == f64_canon(b.exact_anchor_y)
        && f64_canon(a.exact_anchor_to_y) == f64_canon(b.exact_anchor_to_y)
}

/// Cold fallback for `shift::plan` base-key matching: unmasks `InhCold::rounded`, scale anchor
/// positions, and `LayerSnap`'s vertical `[rigid[1], shift[1]]` before delegating to
/// [`contain::match_shift_base`]. Callers MUST validate every flagged transition before accepting.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn match_shift_base_cold(
    rt: &RuntimeCore,
    sr_base: u64,
    new_base: u64,
    allow_rigid: bool,
    old_c: &InhCold,
    new_c: &InhCold,
    old_parent_h: Option<Inh>,
    pinh: &Inh,
) -> Option<(bool, bool, u64, u64, MovingInhPlan)> {
    old_parent_h?;
    let rounded_changed = !rounded_bits_eq(old_c.rounded, new_c.rounded);
    let round_xor = if rounded_changed {
        if old_c.rounded.is_none() || new_c.rounded.is_none() {
            return None;
        }
        let x = mix_round_mask(old_c.rounded) ^ mix_round_mask(new_c.rounded);
        if x == 0 {
            return None;
        }
        x
    } else {
        0
    };
    let anchors_changed = !scale_anchors_bits_eq(old_c, new_c);
    let anchor_xor = if anchors_changed {
        if old_c.has_exact_anchor != new_c.has_exact_anchor
            || old_c.still.0.to_bits() != new_c.still.0.to_bits()
            || old_c.held.0.to_bits() != new_c.held.0.to_bits()
        {
            return None;
        }
        let x = mix_scale_anchors(old_c) ^ mix_scale_anchors(new_c);
        if x == 0 {
            return None;
        }
        x
    } else {
        0
    };
    let (layer_y_changed, layer_y_xor) =
        if old_c.snap_layer != 0 && old_c.snap_layer == new_c.snap_layer {
            let ps = rt.paint.pixel_snap.or_init();
            if ps.layer_snap_y_eq(old_c.snap_layer) {
                (false, 0)
            } else {
                let x = ps.prev_layer_snap_y_mix(old_c.snap_layer)
                    ^ ps.layer_snap_y_mix(new_c.snap_layer);
                if x == 0 {
                    return None;
                }
                (true, x)
            }
        } else {
            (false, 0)
        };
    if !rounded_changed && !anchors_changed && !layer_y_changed {
        return None;
    }
    let moving_xor = round_xor ^ anchor_xor ^ layer_y_xor;
    let k = rt.paint.keep.or_init();
    let (gb_changed, rg_changed, base_xor, eff_xor) = contain::match_shift_base(
        sr_base ^ moving_xor,
        new_base,
        allow_rigid,
        (old_c.growth_bottom, new_c.growth_bottom),
        ((old_c.rigid_gliding, old_c.rigid_corr), (new_c.rigid_gliding, new_c.rigid_corr)),
        old_parent_h,
        pinh,
        (&k.inh_mods, &rt.paint.inh_mods),
    )?;
    Some((
        gb_changed,
        rg_changed,
        base_xor ^ moving_xor,
        eff_xor,
        MovingInhPlan {
            base_xor: moving_xor,
            rounded_changed,
            anchors_changed,
            layer_y_changed,
            old_rounded: if rounded_changed { old_c.rounded } else { None },
            outer_rounded: if rounded_changed { new_c.rounded } else { None },
        },
    ))
}

/// True when an inherited rounded mask tracks `paint_clip` identically on both frames with
/// unchanged, unclamped signed corner radii and identical `pack_clip_radii` words, so neither
/// `trim_round_mask`, `open_rounded_clip_layers_cold`, nor `residual_clip_radii` changes `fade[3]`
/// for subtrees kept clear of moving edges by `visible_safe_bounds`.
#[inline]
pub(super) fn rounded_reclip_ok(
    old_rounded: Option<([f32; 4], [f32; 4])>,
    new_rounded: Option<([f32; 4], [f32; 4])>,
    old_pc: [f32; 4],
    new_pc: [f32; 4],
) -> bool {
    let (Some((om, orad)), Some((nm, nrad))) = (old_rounded, new_rounded) else {
        return false;
    };
    if orad.map(f32::to_bits) != nrad.map(f32::to_bits)
        || om.map(f32::to_bits) != old_pc.map(f32::to_bits)
        || nm.map(f32::to_bits) != new_pc.map(f32::to_bits)
        || !om.iter().chain(&nm).chain(&orad).all(|v| v.is_finite())
        || om.iter().chain(&nm).any(|v| v.abs() >= OPEN_EDGE)
        || !(om[2] > om[0] && om[3] > om[1] && nm[2] > nm[0] && nm[3] > nm[1])
    {
        return false;
    }
    let old_half = (om[2] - om[0]).min(om[3] - om[1]) * 0.5;
    let new_half = (nm[2] - nm[0]).min(nm[3] - nm[1]) * 0.5;
    let max_ext = orad
        .iter()
        .fold(0.0f32, |m, &r| m.max(r.abs()).max(crate::render::corner_extent(r)));
    max_ext <= old_half
        && max_ext <= new_half
        && crate::render::pack_clip_radii(om, orad) == crate::render::pack_clip_radii(nm, nrad)
}

/// Visible-subtree check for reusing under an inherited rounded mask when outer clip/fade edges
/// or the rounded mask itself changed.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn visible_rounded_reclip_ok(
    sr: ShiftRec,
    old_entering_cold: &InhCold,
    old_cold: &InhCold,
    pcold: &InhCold,
    (old_c, new_c): ([f32; 4], [f32; 4]),
    (old_pc, new_pc): ([f32; 4], [f32; 4]),
    (old_fo, old_pfo): ([f32; 4], [f32; 4]),
    (shift_x, shift_y): (f32, f32),
    rounded_changed: bool,
) -> bool {
    if (sr.flags & (HAS_LAYER | INNER_ROUND | HAS_TEXT_FADE)) != 0 {
        return false;
    }
    let has_inner_clip = (sr.flags & INNER_CLIP) != 0;
    if has_inner_clip && (shift_x != shift_x.trunc() || shift_y != shift_y.trunc()) {
        return false;
    }
    if rounded_changed && !has_inner_clip && !rounded_bits_eq(old_cold.rounded, old_entering_cold.rounded) {
        return false;
    }
    rounded_reclip_ok(old_entering_cold.rounded, pcold.rounded, old_pc, new_pc)
        && !super::super::reclip::blocked_by_fade(
            pcold,
            (old_c, new_c),
            (old_pc, new_pc),
            (old_fo, old_pfo),
            !has_inner_clip,
        )
}

/// Offscreen-subtree check when an inherited rounded mask changed.
#[inline]
pub(super) fn offscreen_rounded_ok(
    rt: &RuntimeCore,
    sr: ShiftRec,
    old_entering_cold: &InhCold,
    old_cold: &InhCold,
    pcold: &InhCold,
    old_pc: [f32; 4],
    new_pc: [f32; 4],
) -> bool {
    (sr.flags & (INNER_CLIP | INNER_ROUND | HAS_LAYER)) == 0
        && !rt.paint.spatial.has_open()
        && rounded_bits_eq(old_cold.rounded, old_entering_cold.rounded)
        && rounded_reclip_ok(old_entering_cold.rounded, pcold.rounded, old_pc, new_pc)
}

/// Moves a descendant's stored `InhCold::rounded` when the outer inherited rounded mask moved or
/// resized: edges matching `old_outer` ride onto `new_outer`, while inner-trimmed edges shift by
/// `(shift_x, shift_y)`.
#[inline(always)]
pub(super) fn move_rounded_mask(
    rounded: &mut Option<([f32; 4], [f32; 4])>,
    old_outer: Option<([f32; 4], [f32; 4])>,
    new_outer: Option<([f32; 4], [f32; 4])>,
    shift_x: f32,
    shift_y: f32,
) {
    let Some((mask, radii)) = rounded.as_mut() else { return };
    let (Some((om, orad)), Some((nm, nrad))) = (old_outer, new_outer) else { return };
    if mask.map(f32::to_bits) == om.map(f32::to_bits)
        && radii.map(f32::to_bits) == orad.map(f32::to_bits)
    {
        *mask = nm;
        *radii = nrad;
        return;
    }
    for e in 0..4 {
        if mask[e].to_bits() == om[e].to_bits() {
            mask[e] = nm[e];
        } else {
            mask[e] += if e % 2 == 0 { shift_x } else { shift_y };
        }
    }
}

#[inline(always)]
fn anchor_y_moved(old: [f32; 2], new: [f32; 2], ddy: f32, ref_y: f32, s: f32, pow2: bool) -> bool {
    if !old[0].is_finite()
        || !old[1].is_finite()
        || !new[0].is_finite()
        || !new[1].is_finite()
        || !f32_same(old[0], new[0])
    {
        return false;
    }
    let exp = old[1] + ddy;
    if ddy == 0.0 || pow2 {
        return f32_same(new[1], exp);
    }
    let mag = old[1].abs().max(new[1].abs()).max(ref_y);
    let ulp = if mag < f32::MAX { mag.next_up() - mag } else { mag - mag.next_down() };
    let tol = (4.0 * ulp).min(1.0 / (256.0 * s));
    (new[1] - exp).abs() <= tol
}

#[inline(always)]
fn anchor_tuple_moved(
    old: (f32, [f32; 2], [f32; 2]),
    new: (f32, [f32; 2], [f32; 2]),
    ddy: f32,
    ref_y: f32,
    s: f32,
    pow2: bool,
) -> bool {
    if old.0.to_bits() != new.0.to_bits() {
        return false;
    }
    if old.0 == 1.0
        && old.1 == [0.0; 2]
        && old.2 == [0.0; 2]
        && new.1 == [0.0; 2]
        && new.2 == [0.0; 2]
    {
        return true;
    }
    anchor_y_moved(old.1, new.1, ddy, ref_y, s, pow2)
        && anchor_y_moved(old.2, new.2, ddy, ref_y, s, pow2)
}

/// Validates reusing a visible subtree under a settled ancestor `.scale(..)` (or moving scale
/// anchors / `LayerSnap` vertical translation) across a vertical scroll or stationary reclip.
/// Fails closed offscreen, under `has_scroll_err`, during rigid glides or horizontal motion,
/// on `screen_box`/`screen_units`, or when any descendant's `drawn` rect or `f64` quantized
/// scaled edge could flip a rounding boundary.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn scaled_shift_ok(
    rt: &RuntimeCore,
    (i, o, len): (usize, usize, usize),
    sr: ShiftRec,
    sr_origin: [f32; 4],
    cur_parent: Option<usize>,
    (pinh, pmod, pcold): (&Inh, &inh::InhMod, &InhCold),
    (old_entering_cold, old_cold): (&InhCold, &InhCold),
    (ddx, ddy, shift_x, shift_y): (f32, f32, f32, f32),
    (old_ry, new_ry): (f32, f32),
    (is_offscreen, has_scroll_err, rigid_glide_changed, origin_rebase_y): (bool, bool, bool, f32),
    (s, pow2): (f32, bool),
    moving: &MovingInhPlan,
) -> bool {
    let is_scaled = pmod.scale != 1.0 || pcold.anchor != pcold.anchor_to;
    if is_offscreen
        || has_scroll_err
        || origin_rebase_y != 0.0
        || rigid_glide_changed
        || ddx != 0.0
        || shift_x != 0.0
        || !shift_y.is_finite()
        || shift_y != shift_y.trunc()
        || pinh.scale_motion != ScaleMotion::Still
        || pinh.held_moving()
        || pinh.snap_off()
        || pcold.screen_units.any()
        || !pcold.in_scroll
        || sr.contain != 0
        || (sr.flags & (HAS_NON_UNIFORM_SCROLL_CHILD | HAS_UNBOXED_SHAPE)) != 0
        || pcold.rigid_gliding != [false; 2]
        || old_entering_cold.rigid_gliding != [false; 2]
        || pcold.rigid_corr != [0.0; 2]
        || old_entering_cold.rigid_corr != [0.0; 2]
        || pcold.snap_contain != [0.0; 2]
        || pcold.snap_steady != [0.0; 2]
        || old_entering_cold.snap_contain != [0.0; 2]
        || old_entering_cold.snap_steady != [0.0; 2]
    {
        return false;
    }
    if pcold.snap_layer != old_entering_cold.snap_layer || pcold.snap_layer != old_cold.snap_layer {
        return false;
    }
    if (is_scaled || moving.layer_y_changed) && pcold.snap_layer == 0 {
        return false;
    }
    if pcold.snap_layer != 0
        && !rt
            .paint
            .pixel_snap
            .or_init()
            .layer_vertical_shift_ok(pcold.snap_layer, old_ry, new_ry, shift_y)
    {
        return false;
    }
    let Some(cp) = cur_parent else { return false };
    let cur_pc = rt.paint.inh_cold_of(&rt.paint.inh_scratch[cp]);
    if !scale_anchors_bits_eq(cur_pc, pcold) || !scale_anchors_bits_eq(old_cold, old_entering_cold) {
        return false;
    }
    let ref_y = pinh.dy.abs().max(sr_origin[1].abs());
    if !anchor_y_moved(old_entering_cold.anchor, pcold.anchor, ddy, ref_y, s, pow2)
        || !anchor_y_moved(old_entering_cold.anchor_to, pcold.anchor_to, ddy, ref_y, s, pow2)
        || !anchor_tuple_moved(old_entering_cold.still, pcold.still, ddy, ref_y, s, pow2)
        || !anchor_tuple_moved(old_entering_cold.held, pcold.held, ddy, ref_y, s, pow2)
        || old_entering_cold.has_exact_anchor != pcold.has_exact_anchor
    {
        return false;
    }
    if pcold.has_exact_anchor {
        let dry = f64::from(new_ry) - f64::from(old_ry);
        let ea_ok = |a: f64, b: f64| a.is_finite() && b.is_finite() && ((b - a) - dry).abs() <= 1e-6;
        if !ea_ok(old_entering_cold.exact_anchor_y, pcold.exact_anchor_y)
            || !ea_ok(old_entering_cold.exact_anchor_to_y, pcold.exact_anchor_to_y)
        {
            return false;
        }
    } else if is_scaled && ddy != 0.0 {
        return false;
    }

    let k = rt.paint.keep.or_init();
    if len == 0 || !k.subtrees_dense_preorder(i, o, len) {
        return false;
    }
    let check_own_inh = (sr.extra_flags & HAS_OWN_INH_HANDLE) != 0;
    let sc = pmod.scale;
    let s64 = f64::from(s);
    let sc64 = f64::from(sc);
    let rq64 = f64::from(new_ry);
    let non_scroll_dy = f64::from(pinh.dy) - f64::from(pinh.rigid[1]);
    let off_y = f64::from(pcold.snap_offset[1]);
    let geom = rt.tree.geom(&rt.commit.layout);
    for d in 0..len {
        let idx = i + d;
        let old_idx = o + d;
        let n = rt.tree.node(idx);
        if n.vis.screen_box()
            || n.vis.resolve_screen_units(pcold.screen_units).any()
            || n.vis_flags.no_pixel_snap()
            || rt.paint.row_h_at(idx) >= 0.0
            || !f32_same(k.inh[old_idx].dy, sr_origin[1])
            || !f32_same(k.inh[old_idx].rigid[1], sr_origin[3])
        {
            return false;
        }
        if check_own_inh {
            let oh = k.inh[old_idx];
            let oc = oh.cold.checked_sub(1).map_or(&InhCold::DEFAULT, |c| &k.inh_cold[c as usize]);
            if oc.snap_layer != old_entering_cold.snap_layer
                || !scale_anchors_bits_eq(oc, old_entering_cold)
                || k.prev_inh_mod_of(&oh).scale.to_bits() != sc.to_bits()
            {
                return false;
            }
        }
        if is_scaled && ddy != 0.0 {
            if crate::runtime::paint::build::pose::size_frac(&rt.scene, n) != [None, None] {
                return false;
            }
            let Some(p) = rt.scene_presented_at(idx, n.id) else { return false };
            let raw_y0 = p.rect.y + pinh.dy;
            let raw_y1 = (p.rect.y + p.rect.h) + pinh.dy;
            let ry0 = pcold.anchor_to[1] + (raw_y0 - pcold.anchor[1]) * sc;
            let mut ry1 = pcold.anchor_to[1] + (raw_y1 - pcold.anchor[1]) * sc;
            let target = grid(geom.h(n), s);
            if ((ry1 - ry0) - target).abs() * s < 1.0 / 32.0 {
                ry1 = ry0 + target;
            }
            let sy0 = grid(ry0, s) * s;
            let sy1 = (grid(ry1, s) * s).max(sy0);
            let new_y = sy0 / s;
            let new_h = (sy1 - sy0) / s;
            let old_d = k.drawn[old_idx];
            let exp_y = if pow2 { old_d[1] + ddy } else { grid(old_d[1] + ddy, s) };
            if new_y != exp_y {
                return false;
            }
            if pow2 {
                if new_h != old_d[3] {
                    return false;
                }
            } else if (new_h - old_d[3]).abs() > 1e-4 {
                return false;
            }
            // Guard `scroll_pose`'s `quantize_px_f64(sy - rq64)` against half-quantum f64 flips.
            if let Some(exact) = crate::runtime::motion::scene_access::exact_rect(rt.scene_ctx(), n.id) {
                for y_raw in [f64::from(exact.y), f64::from(exact.y) + f64::from(exact.h)] {
                    let raw_px = (y_raw + non_scroll_dy) * s64 - pcold.snap_phase_exact + rq64;
                    let sy = pcold.exact_anchor_to_y + (raw_px - pcold.exact_anchor_y) * sc64 + off_y;
                    let q64 = (sy - rq64) * 64.0;
                    if !q64.is_finite() || (q64.fract().abs() - 0.5).abs() < 1e-4 {
                        return false;
                    }
                }
            }
        }
    }
    true
}
