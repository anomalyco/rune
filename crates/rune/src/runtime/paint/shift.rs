//! Scroll-translated reuse for `PaintKeep`: a clean subtree whose inherited state changed
//! only by a rigid scroll offset copies its last paint (shifting its instances, hits, drawn
//! rects, inherited scratch and sticky frames) instead of walking and painting its descendants.

use std::hash::Hasher;

use crate::render::{KIND_LAYER, KIND_LAYER_END};

use super::*;
use crate::runtime::rect::{inset_edge, union};

#[path = "shift/layers.rs"]
pub(super) mod layers;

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

const EMPTY_BOUNDS: [f32; 4] = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];

/// Per-node metadata recorded alongside `PaintRec` to decide and execute scroll-translated reuse.
#[derive(Clone, Copy)]
pub(super) struct ShiftRec {
    /// Hash of `Inh` without `dx`, `dy` and `snap.rigid`.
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
    pub(super) ddx_px: f32,
    pub(super) ddy_px: f32,
    pub(super) shift_x: f32,
    pub(super) shift_y: f32,
    pub(super) old_outer_clip: [f32; 4],
    pub(super) old_outer_paint_clip: [f32; 4],
    pub(super) outer_clip: [f32; 4],
    pub(super) outer_paint_clip: [f32; 4],
    pub(super) clip_changed: bool,
    pub(super) outer_group_rect: [f32; 4],
    pub(super) group_rect_moved: bool,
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
pub(in crate::runtime) fn inh_key_from_base(base: u64, origin: [f32; 4], group_rect: [f32; 4], clip: [f32; 4], paint_clip: [f32; 4]) -> u64 {
    let mut h = rune_motion::Fx::default();
    h.write_u64(base);
    bits(&mut h, &origin);
    bits(&mut h, &group_rect);
    bits(&mut h, &clip);
    bits(&mut h, &paint_clip);
    h.finish()
}

/// Populates `ShiftRec` for node `i` after it painted itself.
pub(super) fn note_painted(rt: &mut RuntimeCore, i: usize, info: ShiftNode) {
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
    let common_ok = n.vis.cutouts.is_empty()
        && info.unmasked
        && !n.collapsing()
        && n.vis.clip.is_none_or(|f| f == [0.0; 4])
        && !(info.hover_owner && info.effective_opacity <= 0.001)
        && n.vis.cold.get().is_none_or(|c| c.paint_contain.is_none() && c.mask.is_none() && c.motion_blur.is_none())
        && !(n.virtual_list() && (rt.paint.row_dy[i] != 0.0 || rt.virtual_growth_origin(i) != 0.0))
        && {
            let c = rt.paint.inh_cold_of(&rt.paint.inh_scratch[i]);
            c.scroll_dy_err == 0.0
                && c.scroll_rigid_err == 0.0
                && c.snap_phase_err == 0.0
                && !(c.growth_bottom.is_some() && n.vis.cold.get().is_some_and(|v| v.growth_card.is_some()))
        };

    let snapped_whole = info.r.iter().all(|v| v.fract() == 0.0);
    let mut shift_vis = common_ok
        && info.can_snap
        && !info.gliding
        && (!info.isolate || info.visible)
        && (!has_round || (info.visible && snapped_whole))
        && n.vis.grid.is_none() && !(rt.paint.native_dot_cycles && n.vis.cold.get().is_some_and(|c| c.dot_cycle.is_some()))
        && !n.cold.get().is_some_and(|c| c.help_open)
        && !matches!(n.text_layout(), Some(TextLayout::Paragraphs(p)) if p.waiting());
    let shift_off = common_ok && !info.isolate && !has_round;

    if info.visible
        && let (Some(spec), Some(laid)) = (&n.text(), &n.text_layout())
    {
        let em = spec.spans.iter().filter_map(|sp| sp.size).fold(spec.style.size.max(spec.style.line_px()), f32::max);
        let pad = 2.0 * em * s + 2.0 + spec.paint_bleed_pt() * s;
        let flow = laid.view();
        let full_w = flow.full_width();
        let full_h = text_height(spec, flow, s);
        let er = crate::runtime::paint::content::clip::expand_text_line_layout_x(n, info.r, 1.0, s);
        let tb = [
            er[0].min(info.r[2] - full_w) - pad,
            info.r[1].min(info.r[3] - full_h) - pad,
            er[2].max(info.r[0] + full_w) + pad,
            info.r[3].max(info.r[1] + full_h) + pad,
        ];
        bounds = union_bounds(bounds, tb);
    }

    let mut self_layer = false;
    let start = rt.paint.keep.recs[i].inst[0] as usize;
    for q in &rt.instances[start..] {
        let kind = q.params[1];
        if kind == KIND_LAYER_END { continue; }
        if kind == KIND_LAYER {
            self_layer = true;
            if !layers::shift_layer_ok(q) { shift_vis = false; }
        }
        bounds = union_bounds(bounds, reach(q));
    }
    let has_text_fade = n.text().is_some_and(|t| t.truncate_fade || t.cold.live.is_some());
    let inner_clip = n.vis.clip.is_some() || n.scroll.is_some() || has_round || n.elided.is_some()
        || has_text_fade || n.text().is_some_and(|t| t.truncate) || n.input.as_ref().is_some_and(|i| i.single_line);
    let mut flags = 0u16;
    if info.visible { flags |= ANY_SEEN; }
    if shift_vis { flags |= SHIFT_VIS; }
    if shift_off { flags |= SHIFT_OFF; }
    if inner_clip { flags |= INNER_CLIP; }
    if info.hover_owner { flags |= INNER_HOVER; }
    if self_layer { flags |= HAS_LAYER | SELF_LAYER; }
    if has_round { flags |= INNER_ROUND; }
    if has_text_fade { flags |= HAS_TEXT_FADE; }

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
    let own_hit = rec.hits[1] > rec.hits[0]
        || rec.wheel[1] > rec.wheel[0]
        || rec.overlay[1] > rec.overlay[0]
        || rec.help[1] > rec.help[0]
        || rec.drop[1] > rec.drop[0];
    if own_hit {
        shift[r].flags |= HAS_HIT;
    }
    let child = shift[r];
    let parent = &mut shift[p];
    parent.bounds = union_bounds(parent.bounds, child.bounds);
    parent.cull = union_bounds(parent.cull, child.cull);
    parent.flags |= child.flags & (ANY_SEEN | INNER_CLIP | INNER_HOVER | CLIP_HIT | HAS_HIT | HAS_LAYER | INNER_ROUND | HAS_TEXT_FADE);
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
pub(super) fn plan(
    rt: &RuntimeCore,
    i: usize,
    o: usize,
    pinh: &Inh,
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
        || pcold.scroll_dy_err != 0.0
        || pcold.scroll_rigid_err != 0.0
        || pcold.snap_phase_err != 0.0
        || pcold.snap_parent.is_some_and(|p| p.left_moving())
    {
        return None;
    }
    if rt.tree.has_sticky && rt.scroll.holding() {
        return None;
    }
    let old_parent = rt.tree.nodes[i].parent().map(|p| k.old[p] as usize);
    let (old_outer_clip, old_outer_paint_clip) = match old_parent {
        Some(po) => { let ph = k.inh[po]; (ph.clip, ph.paint_clip) }
        None => (pinh.clip, pinh.paint_clip),
    };
    let clip_axes = super::reclip::changed_axes(old_outer_clip, pinh.clip, old_outer_paint_clip, pinh.paint_clip);
    let clip_changed = clip_axes != 0;
    if clip_changed && super::reclip::blocked_by_sticky(rt, i) { return None; }
    let ddx = pinh.dx - sr.origin[0];
    let ddy = pinh.dy - sr.origin[1];
    if (ddx == 0.0 && ddy == 0.0 && !clip_changed) || !ddx.is_finite() || !ddy.is_finite() {
        return None;
    }
    if (pinh.rigid[0] - sr.origin[2]) != ddx || (pinh.rigid[1] - sr.origin[3]) != ddy {
        return None;
    }
    let old_group_rect = old_parent.map_or(inh::DEFAULT_GROUP_RECT, |po| {
        k.inh[po].cold.checked_sub(1).map_or(inh::DEFAULT_GROUP_RECT, |c| k.inh_cold[c as usize].group_rect)
    });
    let group_rect_moved = if pcold.group_rect == old_group_rect {
        false
    } else if pcold.group_rect == [old_group_rect[0] + ddx, old_group_rect[1] + ddy, old_group_rect[2] + ddx, old_group_rect[3] + ddy] {
        true
    } else {
        return None;
    };
    let s = rt.env.scale;
    // Scroll offsets (`st.drawn`, `st.drawn_x`) and virtual-window origins (`row_dy[ci]`) sit on
    // the 1/64 px grid; continuous spring `row_dy` shifts do not and must paint fresh so
    // `grid(p.rect + dy)` stays bit-exact.
    if grid(pinh.dx, s) != pinh.dx
        || grid(pinh.dy, s) != pinh.dy
        || grid(sr.origin[0], s) != sr.origin[0]
        || grid(sr.origin[1], s) != sr.origin[1]
    {
        return None;
    }
    let max_mag = if is_pow2_scale(s) { 65536.0 } else { 8192.0 };
    if pinh.dx.abs() >= max_mag || pinh.dy.abs() >= max_mag
        || sr.origin[0].abs() >= max_mag || sr.origin[1].abs() >= max_mag
        || pinh.rigid[0].abs() >= max_mag || pinh.rigid[1].abs() >= max_mag
        || sr.origin[2].abs() >= max_mag || sr.origin[3].abs() >= max_mag
    {
        return None;
    }
    let (ddx_px, ddy_px) = (ddx * s, ddy * s);
    let shift_x = (pixel_snap::quantize_px(pinh.rigid[0] * s) + 0.5).floor() - (pixel_snap::quantize_px(sr.origin[2] * s) + 0.5).floor();
    let shift_y = (pixel_snap::quantize_px(pinh.rigid[1] * s + pcold.snap_phase) + 0.5).floor()
        - (pixel_snap::quantize_px(sr.origin[3] * s + pcold.snap_phase) + 0.5).floor();

    // Avoid crossing 0 on a moving axis so `f32::round` half-quantum sign flips cannot occur.
    if ddy != 0.0 && !((sr.cull[1] > 0.0 && sr.cull[1] + ddy_px > 0.0) || (sr.cull[3] < 0.0 && sr.cull[3] + ddy_px < 0.0)) {
        return None;
    }
    if ddx != 0.0 && !((sr.cull[0] > 0.0 && sr.cull[0] + ddx_px > 0.0) || (sr.cull[2] < 0.0 && sr.cull[2] + ddx_px < 0.0)) {
        return None;
    }

    let vp = k.vp;
    let vis_clip = pinh.paint_clip;
    let mode = if (sr.flags & ANY_SEEN) == 0 {
        if (sr.flags & SHIFT_OFF) == 0
            || r.inst[0] != r.inst[1]
            || r.images[0] != r.images[1]
            || r.hits[0] != r.hits[1]
            || r.wheel[0] != r.wheel[1]
            || r.overlay[0] != r.overlay[1]
            || r.help[0] != r.help[1]
            || r.drop[0] != r.drop[1]
        {
            return None;
        }
        let clip_has_area = vis_clip[2] > vis_clip[0] && vis_clip[3] > vis_clip[1];
        if clip_has_area {
            let v = [vis_clip[0].max(vp[0]), vis_clip[1].max(vp[1]), vis_clip[2].min(vp[2]), vis_clip[3].min(vp[3])];
            let pad = 3.0;
            let nx0 = sr.cull[0] + ddx_px;
            let ny0 = sr.cull[1] + ddy_px;
            let nx1 = sr.cull[2] + ddx_px;
            let ny1 = sr.cull[3] + ddy_px;
            let still_off = nx1 < v[0] - pad || nx0 > v[2] + pad || ny1 < v[1] - pad || ny0 > v[3] + pad;
            if !still_off {
                return None;
            }
        }
        ShiftMode::Offscreen
    } else {
        if (sr.flags & SHIFT_VIS) == 0
            || ((sr.flags & INNER_ROUND) != 0 && (sr.flags & HAS_TEXT_FADE) != 0)
            || (clip_changed && (super::reclip::blocked_by_mask_or_fade(pcold, old_outer_clip, pinh.clip, old_outer_paint_clip, vis_clip)
                || ((sr.flags & (HAS_LAYER | INNER_ROUND)) != 0 && layers::has_open_edge(old_outer_paint_clip))))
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
        let mut safe = intersect(intersect(pinh.clip, vis_clip), vp);
        if clip_changed {
            safe = super::reclip::safe_with_old(safe, old_outer_clip, old_outer_paint_clip);
        }
        // Keep clear of inherited soft-edge fades on both paint and hit channels.
        for (fade, origin) in [(pcold.paint_fade, pcold.paint_fade_origin), (pcold.fade, pcold.fade_origin)] {
            let w = fade.map(soft_edges::fade_extent);
            if w[0] > 0.0 { safe[0] = safe[0].max(origin[0] + w[0]); }
            if w[1] > 0.0 { safe[1] = safe[1].max(origin[1] + w[1]); }
            if w[2] > 0.0 { safe[2] = safe[2].min(origin[2] - w[2]); }
            if w[3] > 0.0 { safe[3] = safe[3].min(origin[3] - w[3]); }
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
        if ddy != 0.0 || (clip_axes & 2) != 0 {
            let lo = safe[1] + pad;
            let hi = safe[3] - pad;
            if sr.bounds[1] < lo || sr.bounds[3] > hi
                || sr.bounds[1] + ddy_px.min(shift_y) < lo
                || sr.bounds[3] + ddy_px.max(shift_y) > hi
            {
                return None;
            }
        }
        if ddx != 0.0 || (clip_axes & 1) != 0 {
            let lo = safe[0] + pad;
            let hi = safe[2] - pad;
            if sr.bounds[0] < lo || sr.bounds[2] > hi
                || sr.bounds[0] + ddx_px.min(shift_x) < lo
                || sr.bounds[2] + ddx_px.max(shift_x) > hi
            {
                return None;
            }
        }
        ShiftMode::Visible
    };

    Some(ShiftPlan {
        mode,
        ddx,
        ddy,
        ddx_px,
        ddy_px,
        shift_x,
        shift_y,
        old_outer_clip,
        old_outer_paint_clip,
        outer_clip: pinh.clip,
        outer_paint_clip: vis_clip,
        clip_changed,
        outer_group_rect: pcold.group_rect,
        group_rect_moved,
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
pub(super) fn shift_drawn(
    old: [f32; 4],
    h: &Inh,
    plan: &ShiftPlan,
    s: f32,
    pow2: bool,
    unsnapped: Option<(rune_motion::Rect, f32)>,
) -> [f32; 4] {
    if h.snap_off() {
        if let Some((exact, row_h)) = unsnapped {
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
    let ny = if plan.ddy == 0.0 { old[1] } else if pow2 { old[1] + plan.ddy } else { grid(old[1] + plan.ddy, s) };
    [nx, ny, old[2], old[3]]
}

#[inline(always)]
pub(super) fn shift_hit(rect: [f32; 4], plan: &ShiftPlan) -> [f32; 4] {
    [rect[0] + plan.ddx, rect[1] + plan.ddy, rect[2] + plan.ddx, rect[3] + plan.ddy]
}

/// Executes a scroll-translated subtree copy from `o..o+len` into `i..end`.
pub(super) fn copy_shifted(rt: &mut RuntimeCore, i: usize, o: usize, end: usize, plan: ShiftPlan, glyph_count: &mut usize) {
    let s = rt.env.scale;
    let pow2 = is_pow2_scale(s);
    let len = end - i;
    let k = &mut rt.paint.keep;
    k.open.pop();
    let r = k.prev[o];
    let range = |a: [u32; 2]| a[0] as usize..a[1] as usize;
    let at = [rt.instances.len(), rt.hit.hits.len(), rt.hit.overlay_hits.len(), k.pages.len(), k.images.len()];
    let at_wheel = rt.hit.wheel_hits.len();
    let (at_help, at_drop) = (rt.hit.help_hits.len(), rt.hit.drop_hits.len());

    if plan.mode == ShiftMode::Visible {
        rt.instances.extend_from_slice(&k.instances[range(r.inst)]);
        layers::shift_instances(&mut rt.instances[at[0]..], &plan);
        let mut copied_mark = false;
        if rt.track_marks {
            rt.marks.resize(at[0], 0);
            let copied = &k.marks[range(r.inst)];
            if k.has_marks && !rt.paint.has_compositor_markers && copied.iter().any(|&m| m != 0) {
                copied_mark = true;
            }
            rt.marks.extend_from_slice(copied);
        }
        if copied_mark {
            rt.paint.has_compositor_markers = true;
        }
        rt.hit.hits.extend(k.hits[range(r.hits)].iter().map(|&(id, rect)| (id, shift_hit(rect, &plan))));
        rt.hit.wheel_hits.extend(k.wheel[range(r.wheel)].iter().map(|&(id, rect)| (id, shift_hit(rect, &plan))));
        rt.hit.overlay_hits.extend(k.overlay[range(r.overlay)].iter().map(|&rect| shift_hit(rect, &plan)));
        let seq = |sq: usize| sq + at[1] - r.hits[0] as usize;
        rt.hit.help_hits.extend(k.help[range(r.help)].iter().map(|&(id, rect, sq, l)| (id, shift_hit(rect, &plan), seq(sq), l)));
        rt.hit.drop_hits.extend(k.drop[range(r.drop)].iter().map(|&(id, rect, sq)| (id, shift_hit(rect, &plan), seq(sq))));
        let pages = range(r.pages);
        k.pages.extend_from_slice(&k.prev_pages[pages.clone()]);
        for &(page, texels) in &k.prev_pages[pages] {
            rt.text.touch_quad(page, texels);
        }
        k.images.extend_from_slice(&k.prev_images[range(r.images)]);
        *glyph_count += (r.glyphs[1] - r.glyphs[0]) as usize;
    }

    rt.paint.drawn_scale[i..end].copy_from_slice(&k.drawn_scale[o..o + len]);
    rt.paint.seen[i..end].copy_from_slice(&k.seen[o..o + len]);

    let has_clip = (plan.flags & INNER_CLIP) != 0;
    let has_layer = (plan.flags & HAS_LAYER) != 0;
    let has_round = (plan.flags & INNER_ROUND) != 0;
    let has_hover = (plan.flags & INNER_HOVER) != 0;
    let has_sticky = rt.tree.has_sticky;
    let (mut last_old_cold, mut last_new_cold, mut layer_end) = (0u32, 0u32, 0usize);
    for d in 0..len {
        if has_layer && (k.prev_shift[o + d].flags & SELF_LAYER) != 0 {
            layer_end = layer_end.max((k.prev[o + d].end as usize).saturating_sub(o));
        }
        let idx = i + d;
        let old_idx = o + d;
        let mut h = k.inh[old_idx];
        h.dx = shift_offset(h.dx, plan.ddx, s, pow2);
        h.dy = shift_offset(h.dy, plan.ddy, s, pow2);
        h.rigid[0] = shift_offset(h.rigid[0], plan.ddx, s, pow2);
        h.rigid[1] = shift_offset(h.rigid[1], plan.ddy, s, pow2);
        let unsnapped = if h.snap_off() {
            rt.scene.exact_rect(rt.tree.nodes[idx].id).map(|rect| (rect, rt.paint.row_h[idx]))
        } else {
            None
        };
        let new_drawn = shift_drawn(k.drawn[old_idx], &h, &plan, s, pow2, unsnapped);
        rt.paint.drawn[idx] = new_drawn;
        let old_cold = h.cold;
        if has_hover || has_round || plan.group_rect_moved {
            let mut cold = if old_cold == 0 { InhCold::DEFAULT } else { k.inh_cold[old_cold as usize - 1] };
            let n = &rt.tree.nodes[idx];
            if has_hover || plan.group_rect_moved {
                if n.vis.tracks_hover_paint() || n.vis_flags.hover_group() {
                    cold.group_rect = shift_hit(cold.group_rect, &plan);
                } else if d == 0 {
                    cold.group_rect = plan.outer_group_rect;
                } else {
                    let p_cold = rt.paint.inh_scratch[n.parent().unwrap()].cold;
                    cold.group_rect = if p_cold == 0 { inh::DEFAULT_GROUP_RECT } else { rt.paint.inh_cold[p_cold as usize - 1].group_rect };
                }
            }
            if has_round {
                layers::shift_rounded_mask(&mut cold.rounded, plan.shift_x, plan.shift_y);
            }
            let parent_cold = n.parent().map_or(0, |p| rt.paint.inh_scratch[p].cold);
            h.cold = if cold == InhCold::DEFAULT {
                0
            } else if parent_cold != 0 && rt.paint.inh_cold.get(parent_cold as usize - 1) == Some(&cold) {
                parent_cold
            } else {
                let next_idx = rt.paint.inh_cold.len() as u32 + 1;
                rt.paint.inh_cold.push(cold);
                next_idx
            };
        } else if old_cold != 0 {
            h.cold = if old_cold == last_old_cold {
                last_new_cold
            } else if let Some(p) = rt.tree.nodes[idx].parent()
                && p >= i
                && k.inh[o + (p - i)].cold == old_cold
            {
                rt.paint.inh_scratch[p].cold
            } else {
                let val = k.inh_cold[old_cold as usize - 1];
                let parent_cold = rt.tree.nodes[idx].parent().map_or(0, |p| rt.paint.inh_scratch[p].cold);
                let mapped = if parent_cold != 0 && rt.paint.inh_cold.get(parent_cold as usize - 1) == Some(&val) {
                    parent_cold
                } else {
                    let next_idx = rt.paint.inh_cold.len() as u32 + 1;
                    rt.paint.inh_cold.push(val);
                    next_idx
                };
                last_old_cold = old_cold;
                last_new_cold = mapped;
                mapped
            };
        }
        if has_clip || has_layer || plan.clip_changed {
            if plan.mode == ShiftMode::Visible {
                layers::patch_visible_inh_clips(&mut h, &plan, has_clip, d < layer_end);
            } else {
                let n = &rt.tree.nodes[idx];
                let mut pc = if d == 0 { plan.outer_paint_clip } else { rt.paint.inh_scratch[n.parent().unwrap()].paint_clip };
                let lc = if d == 0 { plan.outer_clip } else { rt.paint.inh_scratch[n.parent().unwrap()].clip };
                if let Some(axes) = n.clip_axes() {
                    let nr = [new_drawn[0] * s, new_drawn[1] * s, (new_drawn[0] + new_drawn[2]) * s, (new_drawn[1] + new_drawn[3]) * s];
                    pc = axes.intersect(pc, nr);
                }
                h.paint_clip = pc;
                h.clip = intersect(lc, pc);
            }
        }
        rt.paint.inh_scratch[idx] = h;

        if has_sticky {
            let sf = k.sticky_frame[old_idx];
            rt.scroll.sticky_frame[idx] = [sf[0], sf[1], sf[2] + plan.ddy, sf[3] + plan.ddy, sf[4], sf[5], sf[6] + plan.ddx, sf[7] + plan.ddx];
        }
    }

    let shift_range = |a: [u32; 2], from: u32, to: usize| a.map(|v| v - from + to as u32);
    let glyphs = *glyph_count as u32 - (r.glyphs[1] - r.glyphs[0]);
    let root_up = rt.tree.nodes[i].parent().map_or(0, |pr| (i - pr) as u32);
    for d in 0..len {
        let idx = i + d;
        let p = k.prev[o + d];
        let mut ps = k.prev_shift[o + d];
        ps.origin = [
            shift_offset(ps.origin[0], plan.ddx, s, pow2),
            shift_offset(ps.origin[1], plan.ddy, s, pow2),
            shift_offset(ps.origin[2], plan.ddx, s, pow2),
            shift_offset(ps.origin[3], plan.ddy, s, pow2),
        ];
        ps.bounds = [ps.bounds[0] + plan.ddx_px, ps.bounds[1] + plan.ddy_px, ps.bounds[2] + plan.ddx_px, ps.bounds[3] + plan.ddy_px];
        ps.cull = [ps.cull[0] + plan.ddx_px, ps.cull[1] + plan.ddy_px, ps.cull[2] + plan.ddx_px, ps.cull[3] + plan.ddy_px];
        let new_inh = if d == 0 {
            ps.inh_base = plan.inh_base;
            plan.inh_full
        } else if !has_clip && !has_layer && !has_hover && !has_round && !plan.group_rect_moved {
            inh_key_from_base(ps.inh_base, ps.origin, plan.outer_group_rect, plan.outer_clip, plan.outer_paint_clip)
        } else {
            let parent_idx = rt.tree.nodes[idx].parent().unwrap();
            let mut cpinh = rt.paint.inh_scratch[parent_idx];
            let mut cp_cold = if cpinh.cold == 0 { InhCold::DEFAULT } else { rt.paint.inh_cold[cpinh.cold as usize - 1] };
            cp_cold.first_fade = 1.0;
            let is_default_cold = cp_cold == InhCold::DEFAULT;
            let origin = crate::runtime::motion::growth_rows::virtual_growth_origin_in(&rt.tree.nodes, &rt.motion, &rt.commit.virtuals, idx);
            let row_dy = (f64::from(rt.paint.row_dy[idx]) + origin) as f32;
            cpinh.dy += row_dy;
            cpinh.grow_rigid(row_dy);
            let (full, base) = inh_keys_for(&rt.tree.nodes, has_sticky, &rt.scroll.sticky_frame, idx, &cpinh, &cp_cold, is_default_cold);
            ps.inh_base = base;
            full
        };
        k.shift[idx] = ps;
        k.recs[idx] = PaintRec {
            up: if d == 0 { root_up } else { p.up },
            inh: new_inh,
            end: p.end - o as u32 + i as u32,
            inst: shift_range(p.inst, r.inst[0], at[0]),
            hits: shift_range(p.hits, r.hits[0], at[1]),
            wheel: shift_range(p.wheel, r.wheel[0], at_wheel),
            overlay: shift_range(p.overlay, r.overlay[0], at[2]),
            help: shift_range(p.help, r.help[0], at_help),
            drop: shift_range(p.drop, r.drop[0], at_drop),
            pages: shift_range(p.pages, r.pages[0], at[3]),
            images: shift_range(p.images, r.images[0], at[4]),
            glyphs: shift_range(p.glyphs, r.glyphs[0], glyphs as usize),
            ..p
        };
    }
    // `copy_shifted` popped `i` from `k.open` and skipped `keep_close`, so fold its shifted
    // metadata into its freshly painted parent.
    if let Some(p) = rt.tree.nodes[i].parent() {
        let closed = k.recs[i];
        k.recs[p].keep &= closed.keep;
        fold_into_parent(&rt.tree.nodes, &mut k.shift, closed, i, p);
    }
    k.kept += len;
    if plan.mode == ShiftMode::Visible { rt.keep_copy_dot_cycles(i, o, len, r.inst[0], at[0], [plan.ddx_px, plan.ddy_px]); }
}

#[cfg(debug_assertions)] use super::reclip::near_coord;
#[cfg(any(debug_assertions, test))] use super::reclip::near_rect;

/// Debug builds: verifies that freshly painting subtree `r` matched what `copy_shifted` would
/// have produced from `o`.
#[cfg(debug_assertions)]
pub(super) fn check_shifted(rt: &mut RuntimeCore, r: usize, o: usize, plan: ShiftPlan) {
    let s = rt.env.scale;
    let pow2 = is_pow2_scale(s);
    let k = &rt.paint.keep;
    let (now, was) = (k.recs[r], k.prev[o]);
    let range = |a: [u32; 2]| a[0] as usize..a[1] as usize;
    let mut differ = Vec::new();

    if plan.mode == ShiftMode::Offscreen {
        if now.inst[0] != now.inst[1] { differ.push("instances"); }
        if now.hits[0] != now.hits[1] { differ.push("hits"); }
        if now.wheel[0] != now.wheel[1] { differ.push("wheel hits"); }
        if now.overlay[0] != now.overlay[1] { differ.push("overlay hits"); }
        if now.help[0] != now.help[1] { differ.push("help hits"); }
        if now.drop[0] != now.drop[1] { differ.push("drop hits"); }
    } else {
        // Each instance against its shifted twin, one at a time: a list of them would be a heap
        // allocation in every scroll frame of a debug build (`tests/alloc.rs`).
        let was_slice = rt.resampled_was_instances_for_shift(o, k.end[r] as usize - r, was.inst[0], &k.instances[range(was.inst)]);
        if !layers::instances_match_shifted(&rt.instances[range(now.inst)], was_slice.as_deref().unwrap_or(&k.instances[range(was.inst)]), &plan) { differ.push("instances"); }
        let (ah, bh) = (&rt.hit.hits[range(now.hits)], &k.hits[range(was.hits)]);
        if ah.len() != bh.len() || ah.iter().zip(bh).any(|(&(id1, r1), &(id2, r2))| id1 != id2 || !near_rect(r1, shift_hit(r2, &plan), r2, pow2)) { differ.push("hits"); }
        let (aw, bw) = (&rt.hit.wheel_hits[range(now.wheel)], &k.wheel[range(was.wheel)]);
        if aw.len() != bw.len() || aw.iter().zip(bw).any(|(&(id1, r1), &(id2, r2))| id1 != id2 || !near_rect(r1, shift_hit(r2, &plan), r2, pow2)) { differ.push("wheel hits"); }
        let (ahe, bhe) = (&rt.hit.help_hits[range(now.help)], &k.help[range(was.help)]);
        if ahe.len() != bhe.len() || ahe.iter().zip(bhe).any(|(&(id1, r1, s1, l1), &(id2, r2, s2, l2))| {
            id1 != id2 || !near_rect(r1, shift_hit(r2, &plan), r2, pow2) || s1 - now.hits[0] as usize != s2 - was.hits[0] as usize || l1 != l2
        }) {
            differ.push("help hits");
        }
        let (ad, bd) = (&rt.hit.drop_hits[range(now.drop)], &k.drop[range(was.drop)]);
        if ad.len() != bd.len() || ad.iter().zip(bd).any(|(&(id1, r1, s1), &(id2, r2, s2))| {
            id1 != id2 || !near_rect(r1, shift_hit(r2, &plan), r2, pow2) || s1 - now.hits[0] as usize != s2 - was.hits[0] as usize
        }) {
            differ.push("drop hits");
        }
    }
    if rt.track_marks && rt.marks.get(range(now.inst)) != k.marks.get(range(was.inst)) { differ.push("marks"); }
    let len = k.end[r] as usize - r;
    let drawn_differ = (0..len).any(|d| {
        let idx = r + d;
        let old_idx = o + d;
        let a = rt.paint.drawn[idx];
        let mut h = k.inh[old_idx];
        let snap_off = h.snap_off();
        let on_grid = pow2 || (grid(h.dx, s) == h.dx && grid(h.dy, s) == h.dy);
        let unsnapped = if snap_off {
            h.dx = shift_offset(h.dx, plan.ddx, s, pow2);
            h.dy = shift_offset(h.dy, plan.ddy, s, pow2);
            rt.scene.exact_rect(rt.tree.nodes[idx].id).map(|rect| (rect, rt.paint.row_h[idx]))
        } else {
            None
        };
        let old = k.drawn[old_idx];
        let b = shift_drawn(old, &h, &plan, s, pow2, unsnapped);
        let rx = (a[0] + a[2]).abs().max((b[0] + b[2]).abs()).max(old[0].abs() + old[2].abs());
        let ry = (a[1] + a[3]).abs().max((b[1] + b[3]).abs()).max(old[1].abs() + old[3].abs());
        if snap_off {
            if on_grid { a != b } else { !near_rect(a, b, [old[0], old[1], rx, ry], false) }
        } else if pow2 {
            a != b
        } else {
            a[0] != b[0] || a[1] != b[1] || !near_coord(a[2], b[2], rx) || !near_coord(a[3], b[3], ry)
        }
    });
    if drawn_differ || rt.paint.drawn_scale[r..r + len] != k.drawn_scale[o..o + len] || rt.paint.seen[r..r + len] != k.seen[o..o + len] {
        differ.push("drawn rects");
    }
    if rt.tree.has_sticky {
        let sticky_differ = (0..len).any(|d| {
            let a = rt.scroll.sticky_frame[r + d];
            let sf = k.sticky_frame[o + d];
            let b = [sf[0], sf[1], sf[2] + plan.ddy, sf[3] + plan.ddy, sf[4], sf[5], sf[6] + plan.ddx, sf[7] + plan.ddx];
            if pow2 { a != b } else { (0..8).any(|e| a[e] != b[e] && !near_coord(a[e], b[e], sf[e])) }
        });
        if sticky_differ { differ.push("sticky frames"); }
    }
    if plan.mode == ShiftMode::Visible && (plan.clip_changed || (plan.flags & (INNER_CLIP | HAS_LAYER)) != 0) && layers::visible_inh_clips_differ(&rt.paint.inh_scratch[r..r + len], &k.inh[o..o + len], &k.prev[o..o + len], &k.prev_shift[o..o + len], o, &plan) { differ.push("inh clips"); }
    if plan.mode == ShiftMode::Visible && (plan.flags & INNER_ROUND) != 0 && layers::visible_rounded_differ(&rt.paint.inh_scratch[r..r + len], &rt.paint.inh_cold, &k.inh[o..o + len], &k.inh_cold, plan.shift_x, plan.shift_y) { differ.push("rounded clips"); }
    if plan.mode == ShiftMode::Visible && layers::overlay_hits_differ(&rt.hit.overlay_hits[range(now.overlay)], &k.overlay[range(was.overlay)], &plan, pow2) { differ.push("overlay hits"); }
    if now.glyphs[1] - now.glyphs[0] != was.glyphs[1] - was.glyphs[0] { differ.push("glyph count"); }
    if k.pages[range(now.pages)] != k.prev_pages[range(was.pages)] { differ.push("atlas pages"); }
    if k.images[range(now.images)] != k.prev_images[range(was.images)] { differ.push("held images"); }
    if !differ.is_empty() && !(plan.mode == ShiftMode::Visible && rt.held_images_raced(was.images, &differ)) {
        let path = rt.tree.nodes[r].path.as_str();
        rt.paint.keep.record_mismatch(true, path, &differ);
    }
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
