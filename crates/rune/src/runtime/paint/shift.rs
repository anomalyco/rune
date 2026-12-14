//! Scroll-translated reuse for `PaintKeep`: a clean subtree whose inherited state changed
//! only by a rigid scroll offset copies its last paint (shifting its instances, hits, drawn
//! rects, inherited scratch and sticky frames) instead of walking and painting its descendants.

use std::hash::Hasher;

use crate::render::{KIND_LAYER, KIND_LAYER_END};

use super::*;
use crate::runtime::rect::{inset_edge, union};

#[path = "shift/contain.rs"]
pub(super) mod contain;
#[path = "shift/layers.rs"]
pub(super) mod layers;

#[path = "shift/replay.rs"]
mod replay;
#[cfg(debug_assertions)]
#[path = "shift/verify.rs"]
mod verify;
#[cfg(debug_assertions)]
pub(super) use verify::check_shifted;
pub(in crate::runtime::paint) use replay::{intern_shift_origin, resolve_shift_origin};
pub(super) use replay::{copy_kept_visible, copy_shifted, remap_kept_inh_cold_one, shift_drawn, shift_hit, shift_scroll_y};
#[cfg(test)]
use super::reclip::{near_coord, near_rect};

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
    /// 1-based index into `PaintKeep::shift_origins` / `prev_shift_origins` (`0` = `[0.0; 4]`).
    pub(super) origin_id: u32,
    /// Conservative device-pixel bounds covering every node, shadow, outline, instance and text
    /// band in this subtree (used to keep a visible subtree strictly inside its clip/fade).
    pub(super) bounds: [f32; 4],
    /// Tighter device-pixel bounds of `screen_r ± m` across this subtree (matching `build`'s
    /// visibility and pixel-snap cull tests, used to keep an offscreen subtree wholly offscreen).
    pub(super) cull: [f32; 4],
    pub(super) flags: u16,
    /// Paint-containment classification bits (`contain::CONTAIN_*`) for strict horizontal shift reuse.
    pub(super) contain: u8,
}

const _: () = assert!(std::mem::size_of::<ShiftRec>() == 48);

impl Default for ShiftRec {
    fn default() -> Self {
        Self { inh_base: 0, origin_id: 0, bounds: EMPTY_BOUNDS, cull: EMPTY_BOUNDS, flags: 0, contain: 0 }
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
    pub(super) contain: u8,
    pub(super) contain_x_shifted: bool,
    pub(super) outer_snap_steady_x: f32,
    pub(super) outer_snap_contain_x: f32,
    pub(super) snap_layer: u32,
    pub(super) edge_clipped: bool,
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
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn inh_key_from_base(
    base: u64,
    origin: [f32; 4],
    scroll_err: [f64; 2],
    contain_x: [f32; 4],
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
    bits(&mut h, &contain_x);
    bits(&mut h, &group_rect);
    bits(&mut h, &clip);
    bits(&mut h, &paint_clip);
    bits(&mut h, &fade_origin);
    bits(&mut h, &paint_fade_origin);
    h.finish()
}

/// Populates `ShiftRec` for node `i` after it painted itself.
pub(super) fn note_painted(rt: &mut RuntimeCore, i: usize, info: ShiftNode, shape_flags: crate::runtime::paint::shape::ShapeEmitFlags) {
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
        && n.vis.cold.get().is_none_or(|c| c.mask.is_none() && c.motion_blur.is_none())
        && n.growth.is_none() && !(rt.paint.row_phase_pt_at(i) != 0.0 && n.parent().is_none_or(|p| rt.tree.nodes[p].growth.is_none()))
        && !(n.virtual_list() && (rt.paint.row_dy_at(i) != 0.0 || rt.virtual_growth_origin(i) != 0.0))
        && c.scroll_dy_err.is_finite()
        && c.scroll_rigid_err.is_finite()
        && c.snap_phase_err.is_finite()
        && !(c.growth_bottom.is_some() && n.vis.cold.get().is_some_and(|v| v.growth_card.is_some()));

    let snapped_grid = (info.r[2] - info.r[0]).fract() == 0.0
        && (info.r[3] - info.r[1]).fract() == 0.0
        && info.r.iter().all(|&v| pixel_snap::quantize_px(v) == v);
    let mut shift_vis = common_ok
        && !shape_flags.unquantized_tri
        && info.can_snap
        && !info.gliding
        && (!info.isolate || info.visible)
        && (!has_round || (info.visible && snapped_grid))
        && n.vis.grid.is_none() && !(rt.paint.native_dot_cycles && n.vis.cold.get().is_some_and(|c| c.dot_cycle.is_some()))
        && !n.cold.get().is_some_and(|c| c.help_open)
        && !n.deferred_offscreen()
        && !matches!(n.text_layout(), Some(TextLayout::Paragraphs(p)) if p.waiting());
    let shift_off = common_ok
        && !info.isolate
        && (!has_round
            || (n.text().is_none()
                && info.r == info.screen_r
                && rt.paint.inh_cold_of(&rt.paint.inh_scratch[i]).rounded.is_none()));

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
    // Unboxed `Op::Rect` / `Op::RectGradient` shapes, expanded strokes, gradient meshes, and
    // off-grid local shape coordinates are classified in `push_shape` before adding world origin;
    // clean grid-quantized `Segment`/`Triangle` and grid-aligned view-boxed shapes shift rigidly.
    let start = rt.paint.keep.recs[i].inst_start as usize;
    let unboxed_shape = shape_flags.unshiftable && rt.instances.len() > start;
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

    let contain = contain::classify_node(rt, i, info, c);
    let sr = &mut rt.paint.keep.shift[i];
    sr.bounds = bounds;
    sr.cull = cull;
    sr.flags = flags;
    sr.contain = contain;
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
    parent.contain = contain::fold_contain(&nodes[p], parent.contain, child.contain);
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
    let sr_origin = k.prev_origin_of(sr);
    if sr.inh_base != inh_base {
        return None;
    }
    let pmod = rt.paint.inh_mod_of(pinh);
    if pmod.scale != 1.0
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
        || pcold.snap_parent.is_some_and(|p| p.left_moving())
    {
        return None;
    }
    if rt.tree.has_sticky && rt.scroll.holding() {
        let i_end = k.end[i] as usize;
        let touches_hold = rt.scroll.requests.keeps().any(|keep| {
            let Some(hold) = &keep.hold else {
                return false;
            };
            let Some(h_idx) = rt.tree.index_of_path(&hold.path) else {
                return true;
            };
            let h_end = k.end.get(h_idx).copied().unwrap_or(h_idx as u32 + 1) as usize;
            (i <= h_idx && h_idx < i_end) || (h_idx <= i && i < h_end)
        });
        if touches_hold {
            return None;
        }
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
    let raw_scroll_err = pcold.scroll_dy_err != 0.0
        || pcold.scroll_rigid_err != 0.0
        || pcold.snap_phase_err != 0.0
        || old_cold.scroll_dy_err != 0.0
        || old_cold.scroll_rigid_err != 0.0;
    // Above 8,192 pt at non-pow2 DPI (1.25x, 1.5x, 1.75x), engage the f64-compensated scroll-shift
    // path even when the instantaneous f64 residual happens to be 0.0 so deep scroll reuse matches
    // pow2's 65,536 pt reach without f32 drawn/origin drift.
    let deep_scroll_y = pcold.in_scroll
        && !is_pow2_scale(rt.env.scale)
        && (pinh.dy.abs() >= 8192.0
            || sr_origin[1].abs() >= 8192.0
            || pinh.rigid[1].abs() >= 8192.0
            || sr_origin[3].abs() >= 8192.0);
    let has_scroll_err = raw_scroll_err || deep_scroll_y;
    if has_scroll_err
        && (!pcold.in_scroll
            || rt.tree.nodes[i].scroll.is_some()
            || !f32_same(old_h.dy, sr_origin[1])
            || !f32_same(old_h.rigid[1], sr_origin[3])
            || (sr.flags & HAS_NON_UNIFORM_SCROLL_CHILD) != 0)
    {
        return None;
    }
    let old_parent = rt.tree.nodes[i].parent().map(|p| k.old[p] as usize);
    let (pinh_clip, pinh_paint_clip) = pinh_clips;
    let (old_outer_clip, old_outer_paint_clip, old_entering_cold) = match old_parent {
        Some(po) => {
            let ph = k.inh[po];
            let (pc_c, pc_pc) = k.prev_inh_clips_of(&ph);
            let oc = ph.cold.checked_sub(1).map_or(&InhCold::DEFAULT, |c| &k.inh_cold[c as usize]);
            (pc_c, pc_pc, oc)
        }
        None => (pinh_clip, pinh_paint_clip, &InhCold::DEFAULT),
    };
    let (old_group_rect, old_fade_origin, old_paint_fade_origin) = (
        old_entering_cold.group_rect,
        old_entering_cold.fade_origin,
        old_entering_cold.paint_fade_origin,
    );
    let clip_edges = super::reclip::changed_edges(old_outer_clip, pinh_clip, old_outer_paint_clip, pinh_paint_clip);
    let clip_changed = clip_edges != 0;
    let fade_edges = super::reclip::fade_origin_changed_edges(old_fade_origin, pcold.fade_origin, old_paint_fade_origin, pcold.paint_fade_origin);
    let fade_origin_changed = fade_edges != 0;
    if (clip_changed || fade_origin_changed) && super::reclip::blocked_by_sticky(rt, i) { return None; }
    let ddx = pinh.dx - sr_origin[0];
    let ddy = pinh.dy - sr_origin[1];
    if !ddx.is_finite() || !ddy.is_finite() || (pinh.rigid[0] - sr_origin[2]) != ddx {
        return None;
    }
    let ddy64 = if has_scroll_err {
        let dy64_new = f64::from(pinh.dy) + pcold.scroll_dy_err;
        let dy64_old = f64::from(sr_origin[1]) + old_cold.scroll_dy_err;
        let r64_new = f64::from(pinh.rigid[1]) + pcold.scroll_rigid_err;
        let r64_old = f64::from(sr_origin[3]) + old_cold.scroll_rigid_err;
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
        if (pinh.rigid[1] - sr_origin[3]) != ddy {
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
    if grid(pinh.dx, s) != pinh.dx || grid(sr_origin[0], s) != sr_origin[0] {
        return None;
    }
    let recompute_drawn_y = if has_scroll_err {
        ddy != 0.0
    } else {
        if grid(pinh.dy, s) != pinh.dy || grid(sr_origin[1], s) != sr_origin[1] {
            return None;
        }
        false
    };
    let max_mag_x = if is_pow2_scale(s) { 65536.0 } else { 8192.0 };
    let max_mag_y = if is_pow2_scale(s) || (has_scroll_err && pcold.in_scroll) {
        65536.0
    } else {
        8192.0
    };
    if pinh.dx.abs() >= max_mag_x || pinh.dy.abs() >= max_mag_y
        || sr_origin[0].abs() >= max_mag_x || sr_origin[1].abs() >= max_mag_y
        || pinh.rigid[0].abs() >= max_mag_x || pinh.rigid[1].abs() >= max_mag_y
        || sr_origin[2].abs() >= max_mag_x || sr_origin[3].abs() >= max_mag_y
    {
        return None;
    }
    let ddx_px = ddx * s;
    let ddy_px = if has_scroll_err { (ddy64 * f64::from(s)) as f32 } else { ddy * s };
    let new_rx = pixel_snap::quantize_px(pinh.rigid[0] * s);
    let old_rx = pixel_snap::quantize_px(sr_origin[2] * s);
    let new_ry = inh::quantize_rigid_y(pinh.rigid[1], pcold.scroll_rigid_err, pcold.snap_phase, pcold.snap_phase_err, s);
    let old_ry = inh::quantize_rigid_y(sr_origin[3], old_cold.scroll_rigid_err, pcold.snap_phase, pcold.snap_phase_err, s);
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
    let corr_on_grid = rigid_corr_shift_safe(pcold, old_cold, old_entering_cold);
    if !is_int_shift
        && (!corr_on_grid || (sr.flags & (HAS_ATLAS_GLYPH | HAS_UNBOXED_SHAPE)) != 0)
    {
        return None;
    }
    let next_gliding = pcold.rigid_gliding[0] || pcold.rigid_gliding[1];
    let next_subpx = (new_eff_x - new_eff_x.round()).abs() >= 1.0 / 256.0
        || (new_eff_y - new_eff_y.round()).abs() >= 1.0 / 256.0;
    if (sr.flags & HAS_OUTLINE_GLYPH) != 0
        && (!rt.text.draws_outline_glides() || !next_gliding || !next_subpx || !corr_on_grid)
    {
        return None;
    }
    if (sr.flags & HAS_ATLAS_GLYPH) != 0 && next_gliding && next_subpx && rt.text.draws_outline_glides() {
        return None;
    }

    let contain_plan = contain::verify_shift(
        rt, sr, sr_origin, pinh, pcold, old_entering_cold, old_h.rigid[0],
        (ddx, ddy, ddx_px, ddy_px, shift_x, shift_y),
        has_scroll_err, s, is_pow2_scale(s),
    )?;

    // Avoid crossing 0 on a moving axis so `f32::round` half-quantum sign flips cannot occur.
    for (axis, d, dpx) in [(1usize, ddy, ddy_px), (0, ddx, ddx_px)] {
        if d != 0.0 && !((sr.cull[axis] > 0.0 && sr.cull[axis] + dpx > 0.0) || (sr.cull[axis + 2] < 0.0 && sr.cull[axis + 2] + dpx < 0.0)) {
            return None;
        }
    }

    let (prev_vp, vp) = match rt.paint.retained_capture_cull_px() {
        Some(cull) => (cull, cull),
        None => (k.prev_vp, k.vp),
    };
    let vp_edges = super::reclip::changed_edges(prev_vp, vp, prev_vp, vp);
    // At non-pow2 scales (e.g. 1.8x), `grid(x + w, s) * s - grid(x, s) * s` can differ by 1 ULP
    // after a translation, so fail closed on shifted copies when viewport edges change.
    if vp_edges != 0 && (ddx != 0.0 || ddy != 0.0) && !is_pow2_scale(s) {
        return None;
    }
    let vis_clip = pinh_paint_clip;
    let (mode, edge_clipped) = if (sr.flags & ANY_SEEN) == 0 {
        if !offscreen_still_hidden(rt, i, r, sr, vis_clip, vp, vp_edges, fade_origin_changed, ddx_px, ddy_px) {
            return None;
        }
        (ShiftMode::Offscreen, false)
    } else {
        let no_inner_clip_or_layer = (sr.flags & (INNER_CLIP | HAS_LAYER)) == 0;
        if (sr.flags & SHIFT_VIS) == 0
            || (recompute_drawn_y && (sr.flags & HAS_UNBOXED_SHAPE) != 0)
            || ((sr.flags & INNER_ROUND) != 0 && (sr.flags & HAS_TEXT_FADE) != 0)
            || ((clip_changed || fade_origin_changed)
                && (super::reclip::blocked_by_mask_or_fade(pcold, (old_outer_clip, pinh_clip), (old_outer_paint_clip, vis_clip), (old_fade_origin, old_paint_fade_origin), no_inner_clip_or_layer)
                    || (clip_changed && (sr.flags & (HAS_LAYER | INNER_ROUND)) != 0 && layers::has_open_edge(old_outer_paint_clip))))
        {
            return None;
        }
        if (sr.flags & INNER_CLIP) != 0 {
            // `visible_safe_bounds` keeps the entire shifted subtree clear of inherited soft-edge
            // fades (where `pack_fade` clamps offset to 1.0 identically before and after the shift)
            // and of inherited rounded-clip corner arcs; only nested layers or a moving outer clip
            // still block `INNER_CLIP` under an inherited rounded mask.
            if pcold.rounded.is_some() && ((sr.flags & HAS_LAYER) != 0 || clip_changed) {
                return None;
            }
            if (sr.flags & CLIP_HIT) != 0 && (shift_x != ddx_px || shift_y != ddy_px) {
                return None;
            }
        }
        let edge_clipped = if contain::visible_safe_bounds(
            sr, pcold, (prev_vp, vp),
            (old_outer_clip, old_outer_paint_clip),
            (pinh_clip, vis_clip),
            (old_fade_origin, old_paint_fade_origin),
            (clip_changed, fade_origin_changed, clip_edges | fade_edges | vp_edges),
            (ddx, ddy, ddx_px, ddy_px, shift_x, shift_y),
        ) {
            false
        } else if vp_edges == 0 && contain::edge_clip_flat_rect_ok(
            rt, i, o, sr, pcold, (prev_vp, vp),
            (old_outer_clip, old_outer_paint_clip),
            (pinh_clip, vis_clip),
            (clip_changed, fade_origin_changed),
            (ddx_px, ddy_px, shift_x, shift_y),
        ) {
            true
        } else {
            return None;
        };
        (ShiftMode::Visible, edge_clipped)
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
        old_dy: sr_origin[1],
        new_dy: pinh.dy,
        old_rigid_y: sr_origin[3],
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
        contain: sr.contain,
        contain_x_shifted: contain_plan.contain_x_shifted,
        outer_snap_steady_x: contain_plan.outer_snap_steady_x,
        outer_snap_contain_x: contain_plan.outer_snap_contain_x,
        snap_layer: contain_plan.snap_layer,
        edge_clipped,
    })
}

#[inline]
fn has_x_expanding_text(nodes: &[Node]) -> bool {
    nodes.iter().any(|n| {
        n.text_spec().is_some_and(|sp| {
            !sp.cold.line_layouts.is_empty()
                && (sp.cold.has_nowrap_line_layout() || sp.cold.has_negative_line_layout())
        })
    })
}

/// Validates that a previously offscreen subtree remains strictly outside `intersect(vis_clip, cur_vp)`
/// by `3.0 px` (including guarding horizontal `line_layouts` expansion when viewport edges move).
#[allow(clippy::too_many_arguments)]
fn offscreen_still_hidden(
    rt: &RuntimeCore,
    i: usize,
    r: PaintRec,
    sr: ShiftRec,
    vis_clip: [f32; 4],
    cur_vp: [f32; 4],
    vp_edges: u8,
    fade_origin_changed: bool,
    ddx_px: f32,
    ddy_px: f32,
) -> bool {
    if (sr.flags & SHIFT_OFF) == 0
        || (fade_origin_changed && (sr.flags & INNER_CLIP) != 0)
        || !r.inst_empty()
        || (r.range_mask & (super::RANGE_IMAGES | super::RANGE_HIT_ANY)) != 0
    {
        return false;
    }
    if !(vis_clip[2] > vis_clip[0] && vis_clip[3] > vis_clip[1]) {
        return vp_edges == 0;
    }
    let has_round = (sr.flags & INNER_ROUND) != 0;
    let v = if has_round {
        vis_clip
    } else {
        [vis_clip[0].max(cur_vp[0]), vis_clip[1].max(cur_vp[1]), vis_clip[2].min(cur_vp[2]), vis_clip[3].min(cur_vp[3])]
    };
    let box_r = if has_round { sr.bounds } else { sr.cull };
    let pad = 3.0;
    let (nx0, ny0, nx1, ny1) = (box_r[0] + ddx_px, box_r[1] + ddy_px, box_r[2] + ddx_px, box_r[3] + ddy_px);
    let y_outside = ny1 < v[1] - pad || ny0 > v[3] + pad;
    if !(y_outside || nx1 < v[0] - pad || nx0 > v[2] + pad) {
        return false;
    }
    if !y_outside && has_x_expanding_text(&rt.tree.nodes[i..rt.paint.keep.end[i] as usize]) {
        return false;
    }
    true
}

/// Validates unshifted (`r.inh == inh`) base-stream subtree reuse across a viewport size change.
pub(super) fn vp_change_unshifted_ok(
    rt: &RuntimeCore,
    i: usize,
    o: usize,
    (pinh_clip, vis_clip): ([f32; 4], [f32; 4]),
    pcold: &InhCold,
) -> bool {
    let k = &rt.paint.keep;
    let (r, sr) = (k.prev[o], k.prev_shift[o]);
    let (prev_vp, cur_vp) = (k.prev_vp, k.vp);
    let prev_h = k.inh[o];
    let vp_edges = if pcold.snap_layer == 0
        && k.prev_inh_mod_of(&prev_h).turn == 0
        && !prev_h.in_cache()
        && (sr.flags & HAS_LAYER) == 0
    {
        k.effective_vp_changed_edges(pinh_clip, vis_clip)
    } else {
        super::reclip::changed_edges(prev_vp, cur_vp, prev_vp, cur_vp)
    };
    if vp_edges == 0 {
        return true;
    }
    if (sr.flags & ANY_SEEN) == 0 {
        return offscreen_still_hidden(rt, i, r, sr, vis_clip, cur_vp, vp_edges, false, 0.0, 0.0);
    }
    if (sr.flags & SHIFT_VIS) == 0 {
        return false;
    }
    contain::visible_safe_bounds(
        sr, pcold, (prev_vp, cur_vp),
        (pinh_clip, vis_clip), (pinh_clip, vis_clip),
        (pcold.fade_origin, pcold.paint_fade_origin),
        (false, false, vp_edges),
        (0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
    )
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
pub(super) fn f64_same(a: f64, b: f64) -> bool {
    a.to_bits() == b.to_bits() || (a == 0.0 && b == 0.0)
}


/// True when inherited `rigid_gliding` and `rigid_corr` did not change between the previous and
/// current frames and `rigid_corr` sits on the exact `1/64` px grid (including `[0.0; 2]` as well
/// as constant `hold_corr` / target-locked resting-grid corrections `round(raw) - raw`).
///
/// Constant `1/64`-grid corrections keep `eff_shift = rigid + rigid_corr` and `shift = new_eff -
/// old_eff` exact in `f32` across all shift-eligible magnitudes, preserving bit-for-bit instance
/// parity during fractional shifts without rejecting `PaintKeep` whenever `rigid_corr != [0.0; 2]`.
#[inline(always)]
pub(super) fn rigid_corr_shift_safe(
    pcold: &InhCold,
    old_cold: &InhCold,
    old_entering_cold: &InhCold,
) -> bool {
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
#[cfg(test)]
#[path = "shift/contain_tests.rs"]
mod contain_tests;
#[cfg(test)]
#[path = "shift_snap_tests.rs"]
mod snap_tests;
#[cfg(test)]
#[path = "shift/replay_tests.rs"]
mod replay_tests;
#[cfg(test)]
#[path = "shift/rounded_tests.rs"]
mod rounded_tests;
#[cfg(test)]
#[path = "shift/rigid_tests.rs"]
mod rigid_tests;
