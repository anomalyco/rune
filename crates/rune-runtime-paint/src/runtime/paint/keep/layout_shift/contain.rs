//! Containment, exact non-power-of-two integer-pixel delta, ULP edge-invariance, and
//! non-power-of-two text-hit helpers for `PaintKeep` rigid layout-translation reuse (`PM-1`).

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use crate::runtime::motion::props::P_ICON_TURN;
use crate::runtime::paint::build::motion_cold::in_scroll_rest_fallback;

use super::*;

/// Computes one axis's `(delta_pt, delta_px)` for `plan_layout_shift`, recovering exact integer
/// device-pixel deltas whose `grid(r / s, s) * s` rounds by 1 ULP off `r` at non-power-of-two
/// scales (for example `27 px` at `1.0520834`, where `25.663366 * 1.0520834 == 27.000002`).
#[inline(always)]
pub(super) fn snap_axis_delta(
    cur: f32,
    old: f32,
    lo: f32,
    hi: f32,
    s: f32,
    pow2: bool,
    max_mag: f32,
) -> Option<(f32, f32)> {
    if cur.to_bits() == old.to_bits() {
        return cur.is_finite().then_some((0.0, 0.0));
    }
    let d = if pow2 { cur - old } else { grid(cur - old, s) };
    let raw_px = d * s;
    let d_px = if !pow2 && raw_px.is_finite() {
        let r = raw_px.round();
        if (raw_px - r).abs() <= 1.0 / 1024.0 && grid(r / s, s).to_bits() == d.to_bits() {
            r
        } else {
            raw_px
        }
    } else {
        raw_px
    };
    if !d.is_finite()
        || d == 0.0
        || grid(d, s) != d
        || !d_px.is_finite()
        || d.abs() >= max_mag
        || cur.abs() >= max_mag
        || old.abs() >= max_mag
        || !((lo > 0.0 && lo + d_px > 0.0) || (hi < 0.0 && hi + d_px < 0.0))
    {
        return None;
    }
    Some((d, d_px))
}

/// Checks that `prev_r -> cur_r` translated by exact integer `d_px` device pixels. When
/// `allow_ulp` is set (`!pow2`, integer `d_px`), tolerates `<= 1/1024 px` `grid(v, s) * s`
/// rounding wobble only when both absolute and rigid-relative 1/64-px quantized edges (matching
/// `snap_with_shift_cap` verbatim, including `-0.0` sign) shift identically.
#[inline(always)]
pub(super) fn edges_shifted_ok(
    prev_r: [f32; 2],
    cur_r: [f32; 2],
    d_px: f32,
    old_rigid_px: f32,
    cur_rigid_px: f32,
    allow_ulp: bool,
) -> bool {
    if d_px == 0.0 {
        return prev_r[0].to_bits() == cur_r[0].to_bits()
            && prev_r[1].to_bits() == cur_r[1].to_bits();
    }
    if (prev_r[0] + d_px).to_bits() == cur_r[0].to_bits()
        && (prev_r[1] + d_px).to_bits() == cur_r[1].to_bits()
    {
        return true;
    }
    if !allow_ulp || d_px != d_px.trunc() {
        return false;
    }
    let q64 = |v: f32| (v * 64.0).round() / 64.0;
    let rest_d = d_px - (cur_rigid_px - old_rigid_px);
    (prev_r[0] + d_px - cur_r[0]).abs() <= 1.0 / 1024.0
        && (prev_r[1] + d_px - cur_r[1]).abs() <= 1.0 / 1024.0
        && (pixel_snap::quantize_px(prev_r[0]) + d_px).to_bits()
            == pixel_snap::quantize_px(cur_r[0]).to_bits()
        && (pixel_snap::quantize_px(prev_r[1]) + d_px).to_bits()
            == pixel_snap::quantize_px(cur_r[1]).to_bits()
        && (q64(prev_r[0] - old_rigid_px) + rest_d).to_bits()
            == q64(cur_r[0] - cur_rigid_px).to_bits()
        && (q64(prev_r[1] - old_rigid_px) + rest_d).to_bits()
            == q64(cur_r[1] - cur_rigid_px).to_bits()
}

/// True when a visible node emits byte-identical instances despite a `<= 1/1024 px` ULP wobble in
/// raw `r_exact = grid(v, s) * s` whose 1/64-px quantized edges already match.
#[inline]
pub(super) fn node_tolerates_ulp_r_exact(
    rt: &RuntimeCore,
    n: &Node,
    (prev_mask, prev_extra_flags): (u8, u8),
    prev_rx: [f32; 2],
    prev_ry: [f32; 2],
    cur_rx: [f32; 2],
    cur_ry: [f32; 2],
) -> bool {
    if (prev_extra_flags & shift::HAS_SUB_HALF_PX) != 0
        || n.elided.is_some()
        || n.text().is_some_and(|t| {
            t.truncate || t.truncate_fade || t.cold.get().is_some_and(|tc| tc.live.is_some())
        })
    {
        return false;
    }
    let Some(vc) = n.vis.cold.get() else {
        return true;
    };
    if vc.hairline || vc.pixels.is_some() || vc.shape.is_some() || vc.shape_builder.is_some() {
        return false;
    }
    if vc.icon.is_some() {
        if vc.icon_turn != 0.0
            || rt.scene.store().has(n.id, P_ICON_TURN)
            || (prev_mask & RANGE_IMAGES) != 0
        {
            return false;
        }
        let oe = (prev_rx[1] - prev_rx[0]).max(0.0).min((prev_ry[1] - prev_ry[0]).max(0.0));
        let ne = (cur_rx[1] - cur_rx[0]).max(0.0).min((cur_ry[1] - cur_ry[0]).max(0.0));
        let oq = oe - 1.0 / 64.0;
        let oc = oq.ceil().max(1.0) as u32;
        let nc = (ne - 1.0 / 64.0).ceil().max(1.0) as u32;
        return oe > 1e-4
            && ne > 1e-4
            && (oq - oq.round()).abs() > 1.0 / 1024.0
            && oc == nc
            && ((oc as f32 - oe) * 64.0).round() == ((nc as f32 - ne) * 64.0).round();
    }
    true
}

/// Verifies a `PaintContain::SelfOrigin` node's resting origin translates rigidly by `(ddx, 0)`
/// (`ddx_px` exact integer device pixels) with zero rounding-phase drift, matching
/// `build/cold.rs::apply_self_origin_contain_cold`. Returns the new `rest_o[0]` in points.
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) fn verify_self_origin_node(
    rt: &RuntimeCore,
    n: &Node,
    p: &rune_motion::Presented,
    old_h: &Inh,
    old_c: &InhCold,
    in_scroll: bool,
    steps: bool,
    (ddx, ddx_px): (f32, f32),
    s: f32,
    pow2: bool,
) -> Option<f32> {
    let anim = p.flags & (rune_motion::flags::ANIMATED | rune_motion::flags::ANCESTOR_ANIMATED) != 0;
    if anim
        && !steps
        && (rt.scene_rest(n.id).is_some()
            || (in_scroll && in_scroll_rest_fallback(rt.scene_ctx(), n.id, s).is_some()))
    {
        return None;
    }
    let (ox, oy) = (p.rect.x + old_h.dx, p.rect.y + old_h.dy);
    if !ox.is_finite() || !oy.is_finite() {
        return None;
    }
    let (new_rx, new_ry) = (grid(ox, s), grid(oy, s));
    let (old_cx, old_cy) = (old_c.snap_contain[0], old_c.snap_contain[1]);
    let exp_rx = shift::shift_offset(old_cx, ddx, s, pow2);
    if new_rx.to_bits() != exp_rx.to_bits()
        || new_ry.to_bits() != old_cy.to_bits()
        || old_c.snap_steady[0].to_bits() != old_cx.to_bits()
        || old_c.snap_steady[1].to_bits() != old_cy.to_bits()
        || old_h.rigid[0].to_bits() != old_cx.to_bits()
        || old_h.rigid[1].to_bits() != old_cy.to_bits()
        || !shift::contain::origin_x_phase_eq(old_cx, new_rx, old_cx, new_rx, ddx_px, s)
    {
        return None;
    }
    Some(new_rx)
}

/// True when `n` is a text node whose non-pow2 hit/help entries cannot be reconstructed solely
/// from `node_hit_xy_bounds` (per-link/help/pill sub-rects or expanding `line_layouts`).
#[inline(always)]
pub(super) fn has_unrecomputable_text_hit(rt: &RuntimeCore, n: &Node, mask: u8) -> bool {
    let Some(t) = n.text() else { return false };
    let Some(tc) = t.cold.get() else { return false };
    let has_hit = (mask & RANGE_HITS) != 0;
    let has_help = (mask & RANGE_HELP) != 0;
    (!tc.links.is_empty()
        && ((has_hit && n.input.is_none() && !t.selectable && tc.on_hover_offset.is_none() && tc.span_hovers.is_empty())
            || (has_help && rt.tree.has_link_help && tc.links.iter().any(|l| l.help.is_some()))))
        || (has_help && rt.tree.has_text_help && !tc.helps.is_empty())
        || (has_help
            && rt.tree.has_icon_help
            && tc.pills.iter().any(|p| p.bare.as_deref().is_some_and(|b| b.help.is_some())))
        || (has_hit
            && !tc.line_layouts.is_empty()
            && (tc.has_nowrap_line_layout() || tc.has_negative_line_layout()))
}

/// Recomputes `paint.drawn[idx]` directly from `Scene::presented`, matching `build.rs:625` bits.
#[inline(always)]
pub(super) fn recompute_node_drawn(rt: &RuntimeCore, idx: usize, dx: f32, dy: f32, s: f32) -> [f32; 4] {
    let n = rt.tree.node(idx);
    let p = rt.scene_presented_at(idx, n.id).unwrap();
    let (_, sr) = offscreen_node_rect_px(&p, n, rt.geom(), dx, dy, rt.paint.row_h_at(idx), s);
    [sr[0] / s, sr[1] / s, (sr[2] - sr[0]) / s, (sr[3] - sr[1]) / s]
}

/// True when `old_sp` and `cur_sp` produce the same entering-parent centering snap (shifted by
/// `rest_shift_x`) for an ungliding root node on axis `0`.
#[inline(always)]
pub(super) fn resting_parent_x_matches(
    old_sp: pixel_snap::Parent,
    cur_sp: pixel_snap::Parent,
    old_rx: [f32; 2],
    cur_rx: [f32; 2],
    ent_old_rigid_x: f32,
    rigid_x: f32,
    rest_shift_x: f32,
) -> bool {
    if old_sp.left_moving() || cur_sp.left_moving() || !old_sp.same_y_bits(&cur_sp) {
        return false;
    }
    let old_ra = pixel_snap::quantize_px(old_rx[0] - ent_old_rigid_x);
    let old_rb = pixel_snap::quantize_px(old_rx[1] - ent_old_rigid_x);
    let cur_ra = pixel_snap::quantize_px(cur_rx[0] - rigid_x);
    let cur_rb = pixel_snap::quantize_px(cur_rx[1] - rigid_x);
    match (
        pixel_snap::resting(old_sp.rest(), 0, (old_ra, old_rb)),
        pixel_snap::resting(cur_sp.rest(), 0, (cur_ra, cur_rb)),
    ) {
        (None, None) => true,
        (Some((ol, oh)), Some((cl, ch))) => {
            (ol + rest_shift_x).to_bits() == cl.to_bits()
                && (oh + rest_shift_x).to_bits() == ch.to_bits()
        }
        _ => false,
    }
}

/// Reconstructs exact `[x0, y0, x1, y1]` hit bounds matching `build.rs:368-410`,
/// `build/finish.rs:489-491` (`group_hidden` hover-group clipping), and `register_node_hits`
/// bit-for-bit at non-power-of-two DPI scales.
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn node_hit_xy_bounds(
    tree: &types::TreeState,
    geom: types::NodeGeom<'_>,
    paint: &state::PaintState,
    scene: &Scene,
    id: NodeId,
    root_i: usize,
    outer_clip: [f32; 4],
    s: f32,
    for_hit: bool,
) -> Option<[f32; 4]> {
    let idx = tree.slot_of_id(id)?;
    let (n, h, p) = (tree.node(idx), paint.inh_scratch[idx], scene_access::presented_at(scene_access::SceneReadCtx::from_geom(tree, geom, scene), idx, id)?);
    let (mut rect_pt, _) = offscreen_node_rect_px(&p, n, geom, h.dx, h.dy, paint.row_h_at(idx), s);
    if h.opacity <= 0.001 && paint.inh_cold_of(&h).group_hidden {
        let gr = n
            .parent()
            .map_or(inh::DEFAULT_GROUP_RECT, |pr| paint.inh_cold_of(&paint.inh_scratch[pr]).group_rect);
        rect_pt = intersect(rect_pt, gr);
    }
    let mut out = if for_hit {
        let r = rect_pt.map(|v| (v * s) / s);
        if let Some(slop) = n.handlers.get().and_then(|h| h.rare_get()).map(|r| r.hit_slop).filter(|&e| e != [0.0; 4]) {
            [r[0] - slop[3], r[1] - slop[0], r[2] + slop[1], r[3] + slop[2]]
        } else {
            r
        }
    } else {
        rect_pt
    };
    if let Some(pr) = n.parent() {
        let c = if idx == root_i { outer_clip } else { paint.inh_clip_of(&paint.inh_scratch[pr]) };
        out = [out[0].max(c[0] / s), out[1].max(c[1] / s), out[2].min(c[2] / s), out[3].min(c[3] / s)];
    }
    Some(out)
}

#[inline]
pub(super) fn recompute_non_pow2_hits(
    rt: &mut RuntimeCore,
    root_i: usize,
    outer_clip: [f32; 4],
    bases: KeepBases,
    s: f32,
) {
    let (tree, geom, paint, scene) =
        (&rt.tree, rt.tree.geom(&rt.commit.layout), &rt.paint, &rt.scene);
    for (id, rect) in &mut rt.hit.hits[bases[1]..] {
        if let Some(b) = node_hit_xy_bounds(tree, geom, paint, scene, *id, root_i, outer_clip, s, true) {
            *rect = b;
        }
    }
    rt.hit.sync_recorded_packed_hit_rects_from(bases[1]);
    for (id, rect) in &mut rt.hit.wheel_hits[bases[2]..] {
        if let Some(b) = node_hit_xy_bounds(tree, geom, paint, scene, *id, root_i, outer_clip, s, false) {
            *rect = b;
        }
    }
    for (id, rect, _, _) in &mut rt.hit.help_hits[bases[4]..] {
        if let Some(b) = node_hit_xy_bounds(tree, geom, paint, scene, *id, root_i, outer_clip, s, false) {
            *rect = b;
        }
    }
    for (id, rect, _) in &mut rt.hit.drop_hits[bases[5]..] {
        if let Some(b) = node_hit_xy_bounds(tree, geom, paint, scene, *id, root_i, outer_clip, s, false) {
            *rect = b;
        }
    }
}

const MAX_OFFSCREEN_EXITING_ROOTS: usize = 64;

/// True when `v` lies in `[+0.0, 1.0]` (excluding `NaN`, infinities, and `-0.0`), so
/// `(1.0 * v).clamp(0.0, 1.0)` preserves `v`'s exact IEEE-754 bit pattern.
#[inline(always)]
fn unit_pos_f32(v: f32) -> bool {
    (0.0..=1.0).contains(&v) && !v.is_sign_negative()
}

/// True when `pinh`'s inherited opacity and optional `InhMod` pass through a plain offscreen
/// subtree unchanged, keeping `inh_scratch` and `HAS_OWN_INH_HANDLE` / `HAS_EFF_OPACITY_SENSITIVE`
/// bit-identical to full `PaintBuild::build`.
#[inline(always)]
pub(super) fn inh_allows_offscreen_opacity(
    pinh: &Inh,
    inh_mods: &[inh::InhMod],
    has_parent: bool,
) -> bool {
    if !unit_pos_f32(pinh.opacity) {
        return false;
    }
    let one = 1.0_f32.to_bits();
    let zero = 0.0_f32.to_bits();
    if (pinh.opacity.to_bits() != one || pinh.mod_id != 0) && !has_parent {
        return false;
    }
    pinh.mod_id == 0
        || inh_mods.get(pinh.mod_id as usize - 1).is_some_and(|m| {
            !m.eq_bits(&inh::InhMod::DEFAULT)
                && m.scale.to_bits() == one
                && m.group.to_bits() == zero
                && m.mark == 0
                && m.turn == 0
                && unit_pos_f32(m.paint_opacity)
                && unit_pos_f32(m.hit_opacity)
        })
}

/// True when every exiting root and tracked exiting slot (capped at 64) is marked exiting,
/// sits outside `i..end`, and has no parent inside `i`'s subtree, proving skipping `i..end`
/// cannot overlap or drop an exiting subtree. Fails closed when `tree.exiting_count() > 0`
/// with an empty `scene.exiting` slice (or vice versa).
#[inline]
pub(super) fn exiting_disjoint_from_subtree(
    tree: &types::TreeState,
    exiting: &[NodeId],
    n_nodes: usize,
    i: usize,
    end: usize,
) -> bool {
    let exiting_count = tree.exiting_count();
    if !tree.is_present(i)
        || end <= i
        || end > tree.slot_cap()
        || exiting.is_empty()
        || exiting_count == 0
        || exiting.len() > MAX_OFFSCREEN_EXITING_ROOTS
        || exiting_count > MAX_OFFSCREEN_EXITING_ROOTS
        || !tree.topo_is_synced()
        || !tree.node_index.is_synced_len(n_nodes)
        || tree.present_count().saturating_add(exiting_count) != n_nodes
    {
        return false;
    }
    for &eid in exiting {
        let Some(ei) = tree.slot_of_id(eid) else {
            return false;
        };
        if !tree.is_exiting(ei)
            || (ei >= i && ei < end)
            || tree.node(ei).id != eid
            || tree.parent_of(ei).is_some_and(|p| tree.contains_descendant(i, p))
        {
            return false;
        }
    }
    for es in tree.exiting_slots() {
        if !tree.is_exiting(es)
            || (es >= i && es < end)
            || tree.parent_of(es).is_some_and(|p| tree.contains_descendant(i, p))
        {
            return false;
        }
    }
    true
}

/// True when an ancestor `in_scroll` scope has zero offset and zero vertical snap phase.
#[inline(always)]
pub(super) fn is_zero_phase_scroll(pinh: &Inh, pcold: &InhCold) -> bool {
    pinh.dx == 0.0
        && pinh.dy == 0.0
        && pinh.rigid == [0.0; 2]
        && pcold.scroll_dy_err == 0.0
        && pcold.scroll_rigid_err == 0.0
        && pcold.snap_phase == 0.0
        && pcold.snap_phase_err == 0.0
        && pcold.snap_phase_exact == 0.0
        && pcold.snap_shift_int == 0
}

/// Confirms `resolve_scroll_pose_y` matches `sr` bit-for-bit for an offscreen `is_clip_only` node
/// inside a zero-phase `in_scroll` scope, preserving `intersect(parent_clip, sr)` and
/// `ShiftNode::r == ShiftNode::screen_r`.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn scroll_clip_only_exact(
    sctx: scene_access::SceneReadCtx<'_>,
    id: NodeId,
    sr: [f32; 4],
    pinh: &Inh,
    pcold: &InhCold,
    row_h: f32,
    size: (f32, f32),
    s: f32,
) -> bool {
    let rigid_y = crate::runtime::paint::build::scroll_pose::quantize_rigid_y(
        pinh.rigid[1],
        pcold.scroll_rigid_err,
        pcold.snap_phase,
        pcold.snap_phase_err,
        s,
    );
    let sp = crate::runtime::paint::build::scroll_pose::resolve_scroll_pose_y(
        sctx,
        id,
        None,
        sr,
        sr,
        [pinh.dx, pinh.dy],
        row_h,
        None,
        [None, None],
        [size.0, size.1],
        [0.0; 2],
        pinh,
        1.0,
        pcold,
        rigid_y,
        None,
        1.0,
        1.0,
        true,
        false,
        false,
        s,
    );
    sp.r_paint_exact.map(f32::to_bits) == sr.map(f32::to_bits)
}

/// Writes `opacity = 0.0` and the interned zero-`(paint_opacity, hit_opacity)` `InhMod` for a
/// skipped offscreen plain-icon leaf, returning matching `HAS_OWN_INH_HANDLE` /
/// `HAS_EFF_OPACITY_SENSITIVE` bits identical to `build/finish` + `shift/note`.
#[inline(never)]
pub(super) fn apply_offscreen_zero_opacity(
    inh_scratch: &mut [Inh],
    inh_mods: &mut Vec<inh::InhMod>,
    j: usize,
    parent: Option<usize>,
    parent_mod_hint: u32,
) -> u8 {
    const ZERO_MOD: inh::InhMod =
        inh::InhMod { paint_opacity: 0.0, hit_opacity: 0.0, ..inh::InhMod::DEFAULT };
    let mod_id = inh::store_inh_mod_in(inh_mods, parent_mod_hint, ZERO_MOD);
    let (ph_op, ph_mod) =
        parent.map_or((1.0_f32, 0u32), |p| (inh_scratch[p].opacity, inh_scratch[p].mod_id));
    inh_scratch[j].opacity = 0.0;
    inh_scratch[j].mod_id = mod_id;
    if mod_id != ph_mod {
        shift::HAS_OWN_INH_HANDLE | shift::HAS_EFF_OPACITY_SENSITIVE
    } else if ph_op.to_bits() != 0.0_f32.to_bits() {
        shift::HAS_EFF_OPACITY_SENSITIVE
    } else {
        0
    }
}
