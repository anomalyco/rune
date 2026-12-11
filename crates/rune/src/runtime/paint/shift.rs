//! Scroll-translated reuse for `PaintKeep`: a clean subtree whose inherited state changed
//! only by a rigid scroll offset copies its last paint (shifting its instances, hits, drawn
//! rects, inherited scratch and sticky frames) instead of walking and painting its descendants.

use std::hash::Hasher;

use crate::render::{KIND_LAYER, KIND_LAYER_END, KIND_SEGMENT, KIND_TRIANGLE};

use super::*;
use crate::runtime::rect::{inset_edge, union};

#[path = "shift/layers.rs"]
pub(super) mod layers;

#[path = "shift/replay.rs"]
mod replay;
#[cfg(debug_assertions)]
#[path = "shift/verify.rs"]
mod verify;
#[cfg(debug_assertions)]
pub(super) use verify::check_shifted;
pub(super) use replay::{copy_kept_visible, copy_shifted, remap_kept_inh_cold_one};
#[cfg(test)]
use super::reclip::near_rect;

pub(super) const ANY_SEEN: u16 = 1 << 0;
pub(super) const SHIFT_VIS: u16 = 1 << 1;
pub(super) const SHIFT_OFF: u16 = 1 << 2;
pub(super) const INNER_CLIP: u16 = 1 << 3;
pub(super) const INNER_HOVER: u16 = 1 << 4;
pub(super) const CLIP_HIT: u16 = 1 << 5;
pub(super) const HAS_HIT: u16 = 1 << 6;
pub(super) const HAS_LAYER: u16 = 1 << 7;
pub(super) const INNER_ROUND: u16 = 1 << 8;
pub(super) const HAS_TEXT_FADE: u16 = 1 << 9;
pub(super) const SELF_LAYER: u16 = 1 << 10;
pub(super) const INNER_GROUP_HIDDEN: u16 = 1 << 11;
pub(super) const HAS_UNBOXED_SHAPE: u16 = 1 << 12;
pub(super) const HAS_NON_UNIFORM_SCROLL_CHILD: u16 = 1 << 13;
pub(super) const HAS_ATLAS_GLYPH: u16 = 1 << 14;
pub(super) const HAS_OUTLINE_GLYPH: u16 = 1 << 15;

const EMPTY_BOUNDS: [f32; 4] = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];

/// Per-node metadata recorded alongside `PaintRec` to decide and execute scroll-translated reuse.
#[derive(Clone, Copy)]
pub(super) struct ShiftRec {
    /// Hash of `Inh` without `dx`, `dy`, `snap.rigid`, `group_rect`, `clip`, `paint_clip`,
    /// `fade_origin` and `paint_fade_origin`.
    pub(super) inh_base: u64,
    /// Inherited `[dx, dy, snap.rigid[0], snap.rigid[1]]` entering this node.
    pub(super) origin: [f32; 4],
    /// Conservative device-pixel bounds covering every node, shadow, outline, instance and text
    /// band in this subtree (used to keep a visible subtree strictly inside its clip/fade).
    pub(super) bounds: [f32; 4],
    /// Tighter device-pixel bounds of `screen_r ± m` across this subtree (matching `build`'s
    /// visibility and pixel-snap cull tests, used to keep an offscreen subtree wholly offscreen).
    pub(super) cull: [f32; 4],
    pub(super) flags: u16,
}

const _: () = assert!(std::mem::size_of::<ShiftRec>() == 64);

impl Default for ShiftRec {
    fn default() -> Self {
        Self {
            inh_base: 0,
            origin: [0.0; 4],
            bounds: EMPTY_BOUNDS,
            cull: EMPTY_BOUNDS,
            flags: 0,
        }
    }
}

/// Local paint-loop facts for node `i` passed into `keep_painted`.
#[derive(Clone, Copy)]
pub(in crate::runtime) struct ShiftNode {
    pub(in crate::runtime) screen_r: [f32; 4],
    pub(in crate::runtime) r: [f32; 4],
    pub(in crate::runtime) rect_pt: [f32; 4],
    pub(in crate::runtime) m: f32,
    pub(in crate::runtime) visible: bool,
    pub(in crate::runtime) can_snap: bool,
    pub(in crate::runtime) gliding: bool,
    pub(in crate::runtime) isolate: bool,
    pub(in crate::runtime) unmasked: bool,
    pub(in crate::runtime) hover_owner: bool,
    pub(in crate::runtime) group_hidden: bool,
    pub(in crate::runtime) effective_opacity: f32,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum ShiftMode {
    Offscreen,
    Visible,
}

#[derive(Clone, Copy)]
pub(super) struct ShiftPlan {
    pub(super) mode: ShiftMode,
    pub(super) ddx: f32,
    pub(super) ddy: f32,
    pub(super) ddy64: f64,
    pub(super) ddx_px: f32,
    pub(super) ddy_px: f32,
    pub(super) shift_x: f32,
    pub(super) shift_y: f32,
    pub(super) old_dy: f32,
    pub(super) new_dy: f32,
    pub(super) old_rigid_y: f32,
    pub(super) new_rigid_y: f32,
    pub(super) old_scroll_dy_err: f64,
    pub(super) new_scroll_dy_err: f64,
    pub(super) old_scroll_rigid_err: f64,
    pub(super) new_scroll_rigid_err: f64,
    pub(super) has_scroll_err: bool,
    pub(super) recompute_drawn_y: bool,
    pub(super) old_outer_clip: [f32; 4],
    pub(super) old_outer_paint_clip: [f32; 4],
    pub(super) outer_clip: [f32; 4],
    pub(super) outer_paint_clip: [f32; 4],
    pub(super) clip_changed: bool,
    pub(super) outer_group_rect: [f32; 4],
    pub(super) group_rect_moved: bool,
    pub(super) outer_fade_origin: [f32; 4],
    pub(super) outer_paint_fade_origin: [f32; 4],
    pub(super) fade_origin_changed: bool,
    pub(super) inh_base: u64,
    pub(super) inh_full: u64,
    pub(super) flags: u16,
}

#[inline(always)]
pub(super) fn union_bounds(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    union(a, b)
}

#[inline(always)]
pub(super) fn is_pow2_scale(s: f32) -> bool {
    s == 1.0 || s == 2.0 || s == 4.0
}

#[inline(always)]
fn coord_on_grid(v: f32) -> bool {
    v.abs() < 131_072.0 && pixel_snap::quantize_px(v) == v
}

/// True when a `KIND_SEGMENT` or `KIND_TRIANGLE` instance has every vertex/rect coordinate on
/// the 1/64 px grid so translating by a 1/64-px rigid scroll shift is bit-exact across binades.
#[inline(always)]
pub(super) fn shape_inst_on_grid(q: &Instance) -> bool {
    let base = q.rect.iter().all(|&v| coord_on_grid(v)) && q.radii.iter().all(|&v| coord_on_grid(v));
    if q.params[1] == KIND_TRIANGLE { base && coord_on_grid(q.uv[0]) && coord_on_grid(q.uv[1]) } else { base }
}

#[inline(always)]
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn inh_key_from_base(
    base: u64,
    origin: [f32; 4],
    scroll_err: [f64; 2],
    group_rect: [f32; 4],
    clip: [f32; 4],
    paint_clip: [f32; 4],
    fade_origin: [f32; 4],
    paint_fade_origin: [f32; 4],
) -> u64 {
    let mut h = rune_motion::Fx::default();
    h.write_u64(base);
    bits(&mut h, &origin);
    for v in scroll_err {
        h.write_u64(if v == 0.0 { 0 } else { v.to_bits() });
    }
    bits(&mut h, &group_rect);
    bits(&mut h, &clip);
    bits(&mut h, &paint_clip);
    bits(&mut h, &fade_origin);
    bits(&mut h, &paint_fade_origin);
    h.finish()
}

/// Populates `ShiftRec` for node `i` after it painted itself.
pub(super) fn note_painted(rt: &mut RuntimeCore, i: usize, info: ShiftNode, unquantized_tri: bool, node_unboxed_rect_shape: bool) {
    let s = rt.env.scale;
    let n = &rt.tree.nodes[i];
    let cull = [
        info.screen_r[0] - info.m,
        info.screen_r[1] - info.m,
        info.screen_r[2] + info.m,
        info.screen_r[3] + info.m,
    ];
    let mut bounds = union_bounds(
        cull,
        [info.r[0].min(info.r[2]), info.r[1].min(info.r[3]), info.r[0].max(info.r[2]), info.r[1].max(info.r[3])],
    );
    bounds = union_bounds(bounds, info.rect_pt.map(|v| v * s));

    let has_round = n.vis.clip_radius.is_some() || n.vis.clip_corners.is_some();
    let c = rt.paint.inh_cold_of(&rt.paint.inh_scratch[i]);
    let common_ok = n.vis.cutouts.is_empty()
        && info.unmasked
        && !n.collapsing()
        && n.vis.clip.is_none_or(|f| f == [0.0; 4])
        && !(info.hover_owner && info.effective_opacity <= 0.001)
        && n.vis.cold.get().is_none_or(|c| c.paint_contain.is_none() && c.mask.is_none() && c.motion_blur.is_none())
        && n.growth.is_none()
        && !(n.virtual_list() && (rt.paint.row_dy_at(i) != 0.0 || rt.virtual_growth_origin(i) != 0.0))
        && c.scroll_dy_err.is_finite()
        && c.scroll_rigid_err.is_finite()
        && c.snap_phase_err.is_finite()
        && !(c.growth_bottom.is_some() && n.vis.cold.get().is_some_and(|v| v.growth_card.is_some()));

    let snapped_grid = (info.r[2] - info.r[0]).fract() == 0.0
        && (info.r[3] - info.r[1]).fract() == 0.0
        && info.r.iter().all(|&v| pixel_snap::quantize_px(v) == v);
    let mut shift_vis = common_ok
        && !unquantized_tri
        && info.can_snap
        && !info.gliding
        && (!info.isolate || info.visible)
        && (!has_round || (info.visible && snapped_grid))
        && n.vis.grid.is_none() && !(rt.paint.native_dot_cycles && n.vis.cold.get().is_some_and(|c| c.dot_cycle.is_some()))
        && !n.cold.get().is_some_and(|c| c.help_open)
        && !matches!(n.text_layout(), Some(TextLayout::Paragraphs(p)) if p.waiting());
    let shift_off = common_ok
        && !info.isolate
        && (!has_round
            || (n.text().is_none()
                && info.r == info.screen_r
                && {
                    let h = &rt.paint.inh_scratch[i];
                    let pc = rt.paint.inh_paint_clip_of(h);
                    !(pc[2] > pc[0] && pc[3] > pc[1]) && rt.paint.inh_cold_of(h).rounded.is_none()
                }));

    if info.visible
        && let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout())
    {
        let em = spec.spans.iter().filter_map(|sp| sp.size).fold(spec.style.size.max(spec.style.line_px()), f32::max);
        let pad = 2.0 * em * s + 2.0 + spec.paint_bleed_pt() * s;
        let flow = laid.view();
        let full_w = flow.full_width();
        let full_h = text_height(spec, flow, s);
        let er = crate::runtime::paint::content::clip::expand_text_line_layout_x(n, rt.tree.tables.node_inset(n), info.r, 1.0, s);
        let tb = [
            er[0].min(info.r[2] - full_w) - pad,
            info.r[1].min(info.r[3] - full_h) - pad,
            er[2].max(info.r[0] + full_w) + pad,
            info.r[3].max(info.r[1] + full_h) + pad,
        ];
        bounds = union_bounds(bounds, tb);
    }

    let mut self_layer = false;
    let mut has_atlas_glyph = false;
    let mut has_outline_glyph = false;
    // Unboxed `Op::Rect` / `Op::RectGradient` shapes snap from `f32` `rect_pt` via `grid(v, s)`
    // rather than `r_paint_exact`, and unquantized expanded strokes / gradient meshes can differ
    // by 1 ULP across binades; grid-quantized `Segment`/`Triangle` and view-boxed shapes translate
    // rigidly by 1/64-px scroll shifts.
    let mut unboxed_shape = node_unboxed_rect_shape;
    let start = rt.paint.keep.recs[i].inst[0] as usize;
    for q in &rt.instances[start..] {
        let kind = q.params[1];
        if kind == KIND_LAYER_END { continue; }
        if kind == KIND_LAYER {
            self_layer = true;
            if !layers::shift_layer_ok(q) { shift_vis = false; }
        } else if kind == KIND_GLYPH {
            if q.radii[3] > 0.0 {
                has_outline_glyph = true;
            } else {
                has_atlas_glyph = true;
            }
        } else if (kind == KIND_SEGMENT || kind == KIND_TRIANGLE) && !shape_inst_on_grid(q) {
            unboxed_shape = true;
        }
        bounds = union_bounds(bounds, reach(q));
    }
    let has_text_fade = n.text().is_some_and(|t| t.truncate_fade || t.cold.live.is_some());
    let inner_clip = n.vis.clip.is_some() || n.scroll.is_some() || has_round || n.elided.is_some()
        || has_text_fade || n.text().is_some_and(|t| t.truncate) || n.input.as_ref().is_some_and(|i| i.single_line);
    let has_press_oy = n.handlers.get().is_some_and(|h| h.press_offset.is_some())
        && rt.scene.get(n.id, crate::runtime::motion::props::P_PRESS_OY).unwrap_or(0.0) != 0.0;
    let sub_half_px_box = info.visible
        && (info.r[3] - info.r[1]) < 0.5
        && (rt.instances.len() > start || inner_clip);
    let non_uniform_scroll = n.scroll.is_some()
        || rt.paint.row_dy_at(i) != 0.0
        || rt.virtual_child_sub_err(i) != 0.0
        || has_press_oy
        || sub_half_px_box;
    let mut flags = 0u16;
    if info.visible { flags |= ANY_SEEN; }
    if shift_vis { flags |= SHIFT_VIS; }
    if shift_off { flags |= SHIFT_OFF; }
    if inner_clip { flags |= INNER_CLIP; }
    if info.hover_owner { flags |= INNER_HOVER; }
    if info.group_hidden { flags |= INNER_GROUP_HIDDEN; }
    if self_layer { flags |= HAS_LAYER | SELF_LAYER; }
    if has_round { flags |= INNER_ROUND; }
    if has_text_fade { flags |= HAS_TEXT_FADE; }
    if unboxed_shape { flags |= HAS_UNBOXED_SHAPE; }
    if non_uniform_scroll { flags |= HAS_NON_UNIFORM_SCROLL_CHILD; }
    if has_atlas_glyph { flags |= HAS_ATLAS_GLYPH; }
    if has_outline_glyph { flags |= HAS_OUTLINE_GLYPH; }

    let sr = &mut rt.paint.keep.shift[i];
    sr.bounds = bounds;
    sr.cull = cull;
    sr.flags = flags;
}

/// Where instance `q` can draw: its rect padded 2 px (a shadow by its blur), and whatever its
/// softness, an effect's bleed or a turned glyph reach past that (`Instance::damage_quad_bounds`).
pub(super) fn reach(q: &Instance) -> [f32; 4] {
    let pad = if q.params[1] == KIND_SHADOW { q.params[2] * 3.0 + 2.0 } else { 2.0 };
    let padded = inset_edge([q.rect[0], q.rect[1], q.rect[0] + q.rect[2], q.rect[1] + q.rect[3]], [-pad; 4]);
    q.damage_quad_bounds().map_or(padded, |(x0, y0, x1, y1)| union_bounds(padded, [x0, y0, x1, y1]))
}

/// Folds closed child `r`'s shift metadata into its parent `p`.
pub(super) fn fold_into_parent(nodes: &[Node], shift: &mut [ShiftRec], rec: PaintRec, r: usize, p: usize) {
    if (rec.range_mask & super::RANGE_HIT_ANY) != 0 {
        shift[r].flags |= HAS_HIT;
    }
    let child = shift[r];
    let parent = &mut shift[p];
    parent.bounds = union_bounds(parent.bounds, child.bounds);
    parent.cull = union_bounds(parent.cull, child.cull);
    parent.flags |= child.flags & (ANY_SEEN | INNER_CLIP | INNER_HOVER | CLIP_HIT | HAS_HIT | HAS_LAYER | INNER_ROUND | HAS_TEXT_FADE | INNER_GROUP_HIDDEN | HAS_UNBOXED_SHAPE | HAS_NON_UNIFORM_SCROLL_CHILD | HAS_ATLAS_GLYPH | HAS_OUTLINE_GLYPH);
    let p_clips = nodes[p].vis.clip.is_some()
        || nodes[p].scroll.is_some()
        || nodes[p].vis.clip_radius.is_some()
        || nodes[p].vis.clip_corners.is_some();
    if p_clips && (child.flags & HAS_HIT) != 0 {
        parent.flags |= CLIP_HIT;
    }
    parent.flags &= child.flags | !(SHIFT_VIS | SHIFT_OFF);
}

/// Decides whether clean subtree `i` (previously at `o`) can be reused by shifting its last
/// paint by the rigid scroll delta in `pinh`.
#[allow(clippy::too_many_arguments)]
pub(super) fn plan(
    rt: &RuntimeCore,
    i: usize,
    o: usize,
    pinh: &Inh,
    pinh_clips: ([f32; 4], [f32; 4]),
    pcold: &InhCold,
    inh_full: u64,
    inh_base: u64,
) -> Option<ShiftPlan> {
    let k = &rt.paint.keep;
    let r = k.prev[o];
    let sr = k.prev_shift[o];
    if sr.inh_base != inh_base {
        return None;
    }
    if pinh.scale != 1.0
        || pcold.anchor != pcold.anchor_to
        || pinh.turn != 0
        || pinh.in_cache()
        || pinh.skip_paint()
        || pinh.anchor_hidden()
        || pcold.snap_layer != 0
        || pcold.cover != [0.0; 2]
        || pcold.press_off_by != [0.0; 2]
        || !pcold.scroll_dy_err.is_finite()
        || !pcold.scroll_rigid_err.is_finite()
        || !pcold.snap_phase_err.is_finite()
        || pcold.snap_parent.is_some_and(|p| p.left_moving())
    {
        return None;
    }
    if rt.tree.has_sticky && rt.scroll.holding() {
        return None;
    }
    let old_h = k.inh[o];
    let old_cold = old_h.cold.checked_sub(1).map_or(&InhCold::DEFAULT, |c| &k.inh_cold[c as usize]);
    if !old_cold.scroll_dy_err.is_finite()
        || !old_cold.scroll_rigid_err.is_finite()
        || !f32_same(old_cold.snap_phase, pcold.snap_phase)
        || !f64_same(old_cold.snap_phase_err, pcold.snap_phase_err)
    {
        return None;
    }
    let has_scroll_err = pcold.scroll_dy_err != 0.0
        || pcold.scroll_rigid_err != 0.0
        || pcold.snap_phase_err != 0.0
        || old_cold.scroll_dy_err != 0.0
        || old_cold.scroll_rigid_err != 0.0;
    if has_scroll_err
        && (!pcold.in_scroll
            || rt.tree.nodes[i].scroll.is_some()
            || !f32_same(old_h.dy, sr.origin[1])
            || !f32_same(old_h.rigid[1], sr.origin[3])
            || (sr.flags & HAS_NON_UNIFORM_SCROLL_CHILD) != 0)
    {
        return None;
    }
    let old_parent = rt.tree.nodes[i].parent().map(|p| k.old[p] as usize);
    let (pinh_clip, pinh_paint_clip) = pinh_clips;
    let (old_outer_clip, old_outer_paint_clip, old_group_rect, old_fade_origin, old_paint_fade_origin) = match old_parent {
        Some(po) => {
            let ph = k.inh[po];
            let (pc_c, pc_pc) = k.prev_inh_clips_of(&ph);
            let oc = ph.cold.checked_sub(1).map_or(&InhCold::DEFAULT, |c| &k.inh_cold[c as usize]);
            (pc_c, pc_pc, oc.group_rect, oc.fade_origin, oc.paint_fade_origin)
        }
        None => (pinh_clip, pinh_paint_clip, inh::DEFAULT_GROUP_RECT, crate::render::NO_CLIP, crate::render::NO_CLIP),
    };
    let clip_axes = super::reclip::changed_axes(old_outer_clip, pinh_clip, old_outer_paint_clip, pinh_paint_clip);
    let clip_changed = clip_axes != 0;
    let fade_axes = super::reclip::fade_origin_changed_axes(old_fade_origin, pcold.fade_origin, old_paint_fade_origin, pcold.paint_fade_origin);
    let fade_origin_changed = fade_axes != 0;
    if (clip_changed || fade_origin_changed) && super::reclip::blocked_by_sticky(rt, i) { return None; }
    let ddx = pinh.dx - sr.origin[0];
    let ddy = pinh.dy - sr.origin[1];
    if !ddx.is_finite() || !ddy.is_finite() || (pinh.rigid[0] - sr.origin[2]) != ddx {
        return None;
    }
    let ddy64 = if has_scroll_err {
        let dy64_new = f64::from(pinh.dy) + pcold.scroll_dy_err;
        let dy64_old = f64::from(sr.origin[1]) + old_cold.scroll_dy_err;
        let r64_new = f64::from(pinh.rigid[1]) + pcold.scroll_rigid_err;
        let r64_old = f64::from(sr.origin[3]) + old_cold.scroll_rigid_err;
        let ddy64 = dy64_new - dy64_old;
        let dr64 = r64_new - r64_old;
        if !ddy64.is_finite() || !dr64.is_finite() || (ddy64 - dr64).abs() > 1e-11 {
            return None;
        }
        if (ddy64 != 0.0) != (ddy != 0.0) {
            return None;
        }
        ddy64
    } else {
        if (pinh.rigid[1] - sr.origin[3]) != ddy {
            return None;
        }
        f64::from(ddy)
    };
    let group_rect_moved = pcold.group_rect.map(f32::to_bits) != old_group_rect.map(f32::to_bits);
    let group_rect_rigid = pcold.group_rect == [old_group_rect[0] + ddx, old_group_rect[1] + ddy, old_group_rect[2] + ddx, old_group_rect[3] + ddy];
    if !group_rect_rigid && (pcold.group_hidden || (sr.flags & INNER_GROUP_HIDDEN) != 0) {
        return None;
    }
    if ddx == 0.0 && ddy == 0.0 && !clip_changed && !group_rect_moved && !fade_origin_changed {
        return None;
    }
    let s = rt.env.scale;
    // Scroll offsets (`st.drawn`, `st.drawn_x`) sit on the 1/64 px grid; outside compensated
    // scroll pose (`!has_scroll_err`), continuous spring `row_dy` shifts do not and must paint
    // fresh so `grid(p.rect + dy)` stays bit-exact. Inside `in_scroll` with compensated residuals
    // (`has_scroll_err`), `scroll_pose::paint_exact_rect` separates `u0` from `rigid_px_y` so
    // integer pixel shifts stay bit-exact via `quantize_rigid_y`, and `recompute_drawn_y`
    // recomputes `drawn` and hit-rect vertical bounds directly from `scene.presented`.
    if grid(pinh.dx, s) != pinh.dx || grid(sr.origin[0], s) != sr.origin[0] {
        return None;
    }
    let recompute_drawn_y = if has_scroll_err {
        ddy != 0.0
    } else {
        if grid(pinh.dy, s) != pinh.dy || grid(sr.origin[1], s) != sr.origin[1] {
            return None;
        }
        false
    };
    let max_mag = if is_pow2_scale(s) { 65536.0 } else { 8192.0 };
    if pinh.dx.abs() >= max_mag || pinh.dy.abs() >= max_mag
        || sr.origin[0].abs() >= max_mag || sr.origin[1].abs() >= max_mag
        || pinh.rigid[0].abs() >= max_mag || pinh.rigid[1].abs() >= max_mag
        || sr.origin[2].abs() >= max_mag || sr.origin[3].abs() >= max_mag
    {
        return None;
    }
    let ddx_px = ddx * s;
    let ddy_px = if has_scroll_err { (ddy64 * f64::from(s)) as f32 } else { ddy * s };
    let new_rx = pixel_snap::quantize_px(pinh.rigid[0] * s);
    let old_rx = pixel_snap::quantize_px(sr.origin[2] * s);
    let new_ry = inh::quantize_rigid_y(pinh.rigid[1], pcold.scroll_rigid_err, pcold.snap_phase, pcold.snap_phase_err, s);
    let old_ry = inh::quantize_rigid_y(sr.origin[3], old_cold.scroll_rigid_err, pcold.snap_phase, pcold.snap_phase_err, s);
    let new_eff_x = if pcold.rigid_gliding[0] { new_rx + pcold.rigid_corr[0] } else { (new_rx + 0.5).floor() };
    let old_eff_x = if old_cold.rigid_gliding[0] { old_rx + old_cold.rigid_corr[0] } else { (old_rx + 0.5).floor() };
    let new_eff_y = if pcold.rigid_gliding[1] { new_ry + pcold.rigid_corr[1] } else { (new_ry + 0.5).floor() };
    let old_eff_y = if old_cold.rigid_gliding[1] { old_ry + old_cold.rigid_corr[1] } else { (old_ry + 0.5).floor() };
    let shift_x = new_eff_x - old_eff_x;
    let shift_y = new_eff_y - old_eff_y;
    if !shift_x.is_finite() || !shift_y.is_finite() {
        return None;
    }
    let is_int_shift = shift_x == shift_x.trunc() && shift_y == shift_y.trunc();
    if !is_int_shift
        && (pcold.rigid_corr != [0.0; 2]
            || (sr.flags & (HAS_ATLAS_GLYPH | HAS_UNBOXED_SHAPE)) != 0)
    {
        return None;
    }
    let next_gliding = pcold.rigid_gliding[0] || pcold.rigid_gliding[1];
    let next_subpx = (new_eff_x - new_eff_x.round()).abs() >= 1.0 / 256.0
        || (new_eff_y - new_eff_y.round()).abs() >= 1.0 / 256.0;
    if (sr.flags & HAS_OUTLINE_GLYPH) != 0
        && (!rt.text.draws_outline_glides() || !next_gliding || !next_subpx || pcold.rigid_corr != [0.0; 2])
    {
        return None;
    }
    if (sr.flags & HAS_ATLAS_GLYPH) != 0 && next_gliding && next_subpx && rt.text.draws_outline_glides() {
        return None;
    }

    // Avoid crossing 0 on a moving axis so `f32::round` half-quantum sign flips cannot occur.
    for (axis, d, dpx) in [(1usize, ddy, ddy_px), (0, ddx, ddx_px)] {
        if d != 0.0 && !((sr.cull[axis] > 0.0 && sr.cull[axis] + dpx > 0.0) || (sr.cull[axis + 2] < 0.0 && sr.cull[axis + 2] + dpx < 0.0)) {
            return None;
        }
    }

    let vp = rt.paint.retained_capture_cull_px().unwrap_or(k.vp);
    let vis_clip = pinh_paint_clip;
    let mode = if (sr.flags & ANY_SEEN) == 0 {
        if (sr.flags & SHIFT_OFF) == 0
            || (fade_origin_changed && (sr.flags & INNER_CLIP) != 0)
            || r.inst[0] != r.inst[1]
            || (r.range_mask & (super::RANGE_IMAGES | super::RANGE_HIT_ANY)) != 0
        {
            return None;
        }
        let clip_has_area = vis_clip[2] > vis_clip[0] && vis_clip[3] > vis_clip[1];
        if clip_has_area {
            let has_round = (sr.flags & INNER_ROUND) != 0;
            let v = if has_round { vis_clip } else { [vis_clip[0].max(vp[0]), vis_clip[1].max(vp[1]), vis_clip[2].min(vp[2]), vis_clip[3].min(vp[3])] };
            let box_r = if has_round { sr.bounds } else { sr.cull };
            let pad = 3.0;
            let nx0 = box_r[0] + ddx_px;
            let ny0 = box_r[1] + ddy_px;
            let nx1 = box_r[2] + ddx_px;
            let ny1 = box_r[3] + ddy_px;
            let still_off = nx1 < v[0] - pad || nx0 > v[2] + pad || ny1 < v[1] - pad || ny0 > v[3] + pad;
            if !still_off {
                return None;
            }
        }
        ShiftMode::Offscreen
    } else {
        let no_inner_clip_or_layer = (sr.flags & (INNER_CLIP | HAS_LAYER)) == 0;
        if (sr.flags & SHIFT_VIS) == 0
            || (has_scroll_err && (sr.flags & HAS_UNBOXED_SHAPE) != 0)
            || ((sr.flags & INNER_ROUND) != 0 && (sr.flags & HAS_TEXT_FADE) != 0)
            || ((clip_changed || fade_origin_changed)
                && (super::reclip::blocked_by_mask_or_fade(pcold, (old_outer_clip, pinh_clip), (old_outer_paint_clip, vis_clip), (old_fade_origin, old_paint_fade_origin), no_inner_clip_or_layer)
                    || (clip_changed && (sr.flags & (HAS_LAYER | INNER_ROUND)) != 0 && layers::has_open_edge(old_outer_paint_clip))))
        {
            return None;
        }
        if (sr.flags & INNER_CLIP) != 0 {
            // `safe` below keeps the entire shifted subtree clear of inherited soft-edge fades
            // (where `pack_fade` clamps offset to 1.0 identically before and after the shift);
            // only inherited rounded clip masks couple radii to the inner clip rect.
            if pcold.rounded.is_some() {
                return None;
            }
            if (sr.flags & CLIP_HIT) != 0 && (shift_x != ddx_px || shift_y != ddy_px) {
                return None;
            }
        }
        let mut safe = intersect(intersect(pinh_clip, vis_clip), vp);
        if clip_changed {
            safe = super::reclip::safe_with_old(safe, old_outer_clip, old_outer_paint_clip);
        }
        // Keep clear of inherited soft-edge fades on both paint and hit channels (old and new).
        safe = super::reclip::inset_fade_safe(safe, pcold.paint_fade, pcold.paint_fade_origin);
        safe = super::reclip::inset_fade_safe(safe, pcold.fade, pcold.fade_origin);
        if fade_origin_changed {
            safe = super::reclip::inset_fade_safe(safe, pcold.paint_fade, old_paint_fade_origin);
            safe = super::reclip::inset_fade_safe(safe, pcold.fade, old_fade_origin);
        }
        if let Some((mask, radii)) = pcold.rounded {
            let e = radii.map(crate::render::corner_extent);
            if ddx != 0.0 {
                safe[0] = safe[0].max(mask[0] + e[0].max(e[3]));
                safe[2] = safe[2].min(mask[2] - e[1].max(e[2]));
            }
            if ddy != 0.0 {
                safe[1] = safe[1].max(mask[1] + e[0].max(e[1]));
                safe[3] = safe[3].min(mask[3] - e[2].max(e[3]));
            }
        }
        let pad = 3.0;
        let check_axes = clip_axes | fade_axes;
        for (axis, moved, dpx, sh) in [(1usize, ddy != 0.0 || (check_axes & 2) != 0, ddy_px, shift_y), (0, ddx != 0.0 || (check_axes & 1) != 0, ddx_px, shift_x)] {
            if moved {
                let (lo, hi) = (safe[axis] + pad, safe[axis + 2] - pad);
                if sr.bounds[axis] < lo || sr.bounds[axis + 2] > hi
                    || sr.bounds[axis] + dpx.min(sh) < lo || sr.bounds[axis + 2] + dpx.max(sh) > hi
                {
                    return None;
                }
            }
        }
        ShiftMode::Visible
    };

    Some(ShiftPlan {
        mode,
        ddx,
        ddy,
        ddy64,
        ddx_px,
        ddy_px,
        shift_x,
        shift_y,
        old_dy: sr.origin[1],
        new_dy: pinh.dy,
        old_rigid_y: sr.origin[3],
        new_rigid_y: pinh.rigid[1],
        old_scroll_dy_err: old_cold.scroll_dy_err,
        new_scroll_dy_err: pcold.scroll_dy_err,
        old_scroll_rigid_err: old_cold.scroll_rigid_err,
        new_scroll_rigid_err: pcold.scroll_rigid_err,
        has_scroll_err,
        recompute_drawn_y,
        old_outer_clip,
        old_outer_paint_clip,
        outer_clip: pinh_clip,
        outer_paint_clip: vis_clip,
        clip_changed,
        outer_group_rect: pcold.group_rect,
        group_rect_moved,
        outer_fade_origin: pcold.fade_origin,
        outer_paint_fade_origin: pcold.paint_fade_origin,
        fade_origin_changed,
        inh_base,
        inh_full,
        flags: sr.flags,
    })
}

#[inline(always)]
pub(super) fn shift_offset(old: f32, delta: f32, s: f32, pow2: bool) -> f32 {
    if delta == 0.0 {
        old
    } else if !pow2 && grid(old, s) == old {
        grid(old + delta, s)
    } else {
        old + delta
    }
}

#[inline(always)]
pub(super) fn f32_same(a: f32, b: f32) -> bool {
    a.to_bits() == b.to_bits() || (a == 0.0 && b == 0.0)
}

#[inline(always)]
fn f64_same(a: f64, b: f64) -> bool {
    a.to_bits() == b.to_bits() || (a == 0.0 && b == 0.0)
}

/// Advances a descendant's inherited vertical `(dy, scroll_dy_err)` and
/// `(rigid[1], scroll_rigid_err)` across a scroll shift, matching `build()` bit-for-bit.
#[inline(always)]
pub(super) fn shift_scroll_y(
    h: &mut Inh,
    scroll_dy_err: &mut f64,
    scroll_rigid_err: &mut f64,
    plan: &ShiftPlan,
    s: f32,
    pow2: bool,
) {
    if plan.has_scroll_err {
        if f32_same(h.dy, plan.old_dy) && f64_same(*scroll_dy_err, plan.old_scroll_dy_err) {
            h.dy = plan.new_dy;
            *scroll_dy_err = plan.new_scroll_dy_err;
        } else if plan.ddy64 != 0.0 {
            inh::add_f64_err(&mut h.dy, scroll_dy_err, plan.ddy64);
        }
        if f32_same(h.rigid[1], plan.old_rigid_y)
            && f64_same(*scroll_rigid_err, plan.old_scroll_rigid_err)
        {
            h.rigid[1] = plan.new_rigid_y;
            *scroll_rigid_err = plan.new_scroll_rigid_err;
        } else if plan.ddy64 != 0.0 {
            inh::add_f64_err(&mut h.rigid[1], scroll_rigid_err, plan.ddy64);
        }
    } else {
        h.dy = shift_offset(h.dy, plan.ddy, s, pow2);
        h.rigid[1] = shift_offset(h.rigid[1], plan.ddy, s, pow2);
    }
}

/// Computes a node's vertical edges `[y0, y1]` in points from `scene.presented` (or
/// `scene.exact_rect` when `snap_off`), matching `build.rs` for `drawn` and hit-rect Y updates.
#[inline(always)]
pub(super) fn presented_y_edges(
    scene: &rune_motion::Scene,
    n: &Node,
    dy: f32,
    row_h: f32,
    snap_off: bool,
    s: f32,
) -> Option<[f32; 2]> {
    let rect = if snap_off {
        scene.exact_rect(n.id).or_else(|| scene.presented(n.id).map(|p| p.rect))?
    } else {
        scene.presented(n.id)?.rect
    };
    let mut raw_edges = rect.edges();
    raw_edges[1] += dy;
    raw_edges[3] += dy;
    if row_h >= 0.0 {
        raw_edges[3] = raw_edges[1] + row_h;
    }
    let size_frac = crate::runtime::paint::build::pose::size_frac(scene, n);
    if size_frac[1].is_some() {
        raw_edges = crate::runtime::paint::build::pose::apply_size_frac(raw_edges, n.vis.origin, size_frac);
    }
    if !snap_off {
        let target = grid(n.local.h * size_frac[1].unwrap_or(1.0), s);
        if ((raw_edges[3] - raw_edges[1]) - target).abs() * s < 1.0 / 32.0 {
            raw_edges[3] = raw_edges[1] + target;
        }
    }
    Some([raw_edges[1], raw_edges[3]])
}

#[inline(always)]
pub(super) fn shift_drawn(
    old: [f32; 4],
    h: &Inh,
    plan: &ShiftPlan,
    s: f32,
    pow2: bool,
    (scene, n, row_h): (&rune_motion::Scene, &Node, f32),
) -> [f32; 4] {
    if h.snap_off() {
        if let Some(exact) = scene.exact_rect(n.id) {
            let mut raw = exact.edges();
            raw[0] += h.dx;
            raw[2] += h.dx;
            raw[1] += h.dy;
            raw[3] += h.dy;
            if row_h >= 0.0 {
                raw[3] = raw[1] + row_h;
            }
            let r_exact = raw.map(|v| v * s);
            let screen_r = [r_exact[0], r_exact[1], r_exact[2].max(r_exact[0]), r_exact[3].max(r_exact[1])];
            return [
                screen_r[0] / s,
                screen_r[1] / s,
                (screen_r[2] - screen_r[0]) / s,
                (screen_r[3] - screen_r[1]) / s,
            ];
        }
        let nx = if plan.ddx == 0.0 { old[0] } else { old[0] + plan.ddx };
        let ny = if plan.ddy == 0.0 { old[1] } else { old[1] + plan.ddy };
        return [nx, ny, old[2], old[3]];
    }
    let nx = if plan.ddx == 0.0 { old[0] } else if pow2 { old[0] + plan.ddx } else { grid(old[0] + plan.ddx, s) };
    if plan.recompute_drawn_y
        && let Some([e1, e3]) = presented_y_edges(scene, n, h.dy, row_h, false, s)
    {
        let y0 = grid(e1, s) * s;
        let y1 = (grid(e3, s) * s).max(y0);
        return [nx, y0 / s, old[2], (y1 - y0) / s];
    }
    let ny = if plan.ddy == 0.0 { old[1] } else if pow2 { old[1] + plan.ddy } else { grid(old[1] + plan.ddy, s) };
    [nx, ny, old[2], old[3]]
}

#[inline(always)]
pub(super) fn shift_hit(rect: [f32; 4], plan: &ShiftPlan) -> [f32; 4] {
    [rect[0] + plan.ddx, rect[1] + plan.ddy, rect[2] + plan.ddx, rect[3] + plan.ddy]
}

#[cfg(test)]
#[path = "shift_tests.rs"]
mod tests;
#[cfg(test)]
#[path = "shift_reach_tests.rs"]
mod reach_tests;
#[cfg(test)]
#[path = "shift_shadow_tests.rs"]
mod shadow_tests;
#[cfg(test)]
#[path = "shift_unsnapped_tests.rs"]
mod unsnapped_tests;
#[cfg(test)]
#[path = "shift_relax_tests.rs"]
mod relax_tests;
#[cfg(test)]
#[path = "shift_virtual_tests.rs"]
mod virtual_tests;
#[cfg(test)]
#[path = "shift/shape_tests.rs"]
mod shape_tests;
