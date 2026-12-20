//! Rigid in-place `loop_step` scroll-translation slots (`AnimSource::SCROLL`): shifts recorded
//! instances, hits, drawn rects, and inherited scratch without walking the full tree while visible
//! descendants stay inside `safe` and offscreen ones stay clear. Non-pow2 scales retain painted
//! baselines so multi-tick shifts compute from `painted + total_delta` without rounding drift.

#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use std::ops::Range;

use crate::render::Kind;
use crate::runtime::paint::inh::{self, InhCold};
use crate::runtime::rect::intersect;

use super::fast::invalidate_keep_chain;
use super::super::shift::{
    self, CLIP_HIT, HAS_ATLAS_GLYPH, HAS_LAYER, HAS_OUTLINE_GLYPH, HAS_TEXT_FADE,
    HAS_UNBOXED_SHAPE, INNER_CLIP, INNER_HOVER, INNER_ROUND, SELF_LAYER, SHIFT_OFF, SHIFT_VIS,
    is_pow2_scale, shift_offset,
};
use super::*;

const SAFE_PAD: f32 = 3.0;

/// Unshifted painted baselines retained on non-pow2 scales to prevent rounding drift.
#[derive(Default)]
struct PaintedScrollBase {
    v_inh: [f32; 4],
    drawn: Vec<[f32; 2]>,
    inh: Vec<[f32; 4]>,
    sticky_frame: inh::StickyFrameTable,
    hits: Vec<[f32; 4]>,
    wheel: Vec<[f32; 4]>,
    overlay: Vec<[f32; 4]>,
    help: Vec<[f32; 4]>,
    drop: Vec<[f32; 4]>,
    group_rects: Vec<(usize, [f32; 4])>,
}

#[doc(hidden)] pub struct ScrollSlot {
    node: usize,
    node_id: NodeId,
    end: usize,
    #[doc(hidden)] pub inst: Range<usize>,
    hits: Range<usize>,
    wheel: Range<usize>,
    overlay: Range<usize>,
    help: Range<usize>,
    drop: Range<usize>,
    viewport_clip: [f32; 4],
    viewport_paint_clip: [f32; 4],
    safe: [f32; 4],
    vis_vp: [f32; 4],
    vis_bounds: [f32; 4],
    has_vis_bounds: bool,
    span_min_hi: [f32; 2],
    span_max_lo: [f32; 2],
    has_span: bool,
    off_max_lo: [f32; 2],
    off_min_hi: [f32; 2],
    flags: u16,
    has_pointer_interactive: bool,
    s: f32,
    parent_phase: f32,
    snap_phase: f32,
    painted_drawn: [f32; 2],
    applied_drawn: [f32; 2],
    painted_rigid: [f32; 2],
    applied_snap: [f32; 2],
    rigid_gliding: [bool; 2],
    check_inst: Option<(usize, f32, [f32; 4])>,
    painted_base: Option<PaintedScrollBase>,
    base_clip_ids: Vec<u16>,
    base_cold_ids: Vec<u32>,
    #[doc(hidden)] pub has_rewind_target: bool,
    rewind_exact: bool,
    invalidated_keep: bool,
}

impl ScrollSlot {
    #[doc(hidden)] pub fn retained_bytes(&self) -> usize {
        #[inline(always)] fn vb<T>(v: &Vec<T>) -> usize { v.capacity().saturating_mul(std::mem::size_of::<T>()) }
        self.painted_base.as_ref().map_or(0, |b| {
            vb(&b.drawn) + vb(&b.inh) + b.sticky_frame.retained_bytes()
                + vb(&b.hits) + vb(&b.wheel) + vb(&b.overlay) + vb(&b.help) + vb(&b.drop) + vb(&b.group_rects)
        }) + vb(&self.base_clip_ids) + vb(&self.base_cold_ids)
    }

    #[doc(hidden)] pub fn clear_for_reuse(&mut self) {
        if let Some(b) = self.painted_base.as_mut() {
            b.drawn.clear(); b.inh.clear(); b.sticky_frame.clear(); b.hits.clear(); b.wheel.clear();
            b.overlay.clear(); b.help.clear(); b.drop.clear(); b.group_rects.clear();
        }
        self.base_clip_ids.clear(); self.base_cold_ids.clear();
    }

    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn push_rewind_nodes(&self, nodes: &[Node], out: &mut Vec<usize>) {
        if !self.has_rewind_target {
            return;
        }
        for (j, n) in nodes.iter().enumerate().take(self.end).skip(self.node + 1) {
            if n.key.is_some() || n.trace_name.is_some() {
                out.push(j);
            }
        }
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub fn pool_caps(&self) -> (usize, usize, usize, usize, usize, usize, usize) {
        let (dc, ic, hc, gc, dp) = self.painted_base.as_ref().map_or((0, 0, 0, 0, 0), |b| {
            (b.drawn.capacity(), b.inh.capacity(), b.hits.capacity(), b.group_rects.capacity(), b.drawn.as_ptr().addr())
        });
        (dc, ic, hc, gc, self.base_clip_ids.capacity(), self.base_cold_ids.capacity(), dp)
    }
}

#[doc(hidden)] pub struct ScrollStep {
    pub(super) slot_idx: usize,
    next_offset: f64,
    next_mode: scroll_mode::ScrollMode,
    next_x: AxisScroll,
    next_drawn_y: f32,
    next_hold: PixelHold,
    next_drawn_x: f32,
    next_held: bool,
    moved_hand: bool,
    source_y: Option<crate::ScrollSource>,
    source_x: Option<crate::ScrollSource>,
    ddx: f32,
    ddy: f32,
    total_ddx: f32,
    total_ddy: f32,
    step_x: f32,
    step_y: f32,
    total_step_x: f32,
    total_step_y: f32,
    target_snap: [f32; 2],
    next_raw: [f32; 2],
}

impl ScrollStep {
    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline] pub(super) fn slot_idx(&self) -> usize { self.slot_idx }

    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[inline] pub(super) fn moved_drawn(&self) -> bool { self.ddx != 0.0 || self.ddy != 0.0 }
}

#[inline]
fn is_scroll_moving(st: &ScrollState, axes_x: bool, axes_y: bool) -> bool {
    (axes_y && (matches!(
        st.mode,
        scroll_mode::ScrollMode::Wheel { .. } | scroll_mode::ScrollMode::Glide { .. } | scroll_mode::ScrollMode::Momentum { .. }
    ) || st.coast_elastic[1]))
        || (axes_x && (!matches!(st.x.motion, XMotion::Rest) || st.coast_elastic[0]))
}

#[inline]
fn shift_rect(r: [f32; 4], ddx: f32, ddy: f32) -> [f32; 4] {
    [r[0] + ddx, r[1] + ddy, r[2] + ddx, r[3] + ddy]
}

#[inline]
fn effective_coord(rigid_pt: f32, phase_px: f32, s: f32, gliding: bool) -> f32 {
    let q = pixel_snap::quantize_px(rigid_pt * s + phase_px);
    if gliding { q } else { (q + 0.5).floor() }
}

#[inline]
fn sign_safe(lo: f32, hi: f32, delta_px: f32) -> bool {
    (lo > 0.0 && lo + delta_px > 0.0) || (hi < 0.0 && hi + delta_px < 0.0)
}

#[inline]
fn bounds_outside_safe(b: [f32; 4], safe: [f32; 4], axes_x: bool, axes_y: bool) -> bool {
    (axes_y && (b[1] < safe[1] + SAFE_PAD || b[3] > safe[3] - SAFE_PAD))
        || (axes_x && (b[0] < safe[0] + SAFE_PAD || b[2] > safe[2] - SAFE_PAD))
}

#[inline]
fn node_pointer_interactive(m: &Node) -> bool {
    m.vis.tracks_hover_paint()
        || m.vis.tracks_hover_scale()
        || m.vis.tracks_press()
        || m.vis_flags.hit()
        || m.vis_flags.hover_group()
        || m.window_drag() != crate::el::WindowDrag::None
        || m.focus.get().is_some_and(|f| f.enabled)
        || m.help.is_some()
        || m.vis.cold.get().is_some_and(|c| c.image_menu.is_some())
        || m.handlers.get().is_some_and(|h| h.cursor.is_some() || h.takes_hit())
        || m.text_spec().is_some_and(|t| t.selectable || !t.cold.links.is_empty() || !t.cold.helps.is_empty() || t.cold.on_hover_offset.is_some())
}

impl ScrollSlot {
    #[inline]
    #[doc(hidden)] pub fn holds(&self, instances: &[Instance]) -> bool {
        self.inst.end <= instances.len()
            && self.check_inst.is_none_or(|(at, kind, rect)| {
                instances.get(at).is_some_and(|q| q.params[1] == kind && q.rect == rect)
            })
    }
}

impl PaintCycleScrollCoreExt for RuntimeCore {
    /// Exact horizontal overflow matching `scroll/x.rs::scroll_overflow_x`.
    fn plain_scroll_overflow_x(&self, v: usize) -> f64 {
        let (view, flow, end_pad) = (self.node_target(v), self.tree.node(v).flow(), f64::from(self.scroll_end_inset_x(v)));
        let content_w = self.scroll_children(v)
            .map(|c| {
                let r = self.node_target(c);
                f64::from(match flow {
                    crate::el::Flow::Ltr => r[2] - view[0],
                    crate::el::Flow::Rtl => view[2] - r[0],
                }) + end_pad
            })
            .reduce(f64::max)
            .unwrap_or(0.0);
        content_w - f64::from(view[2] - view[0])
    }

    /// Node indices whose drawn geometry an external `El::above` / `El::anchored` overlay depends on.
    fn collect_above_dep_targets(&self) -> Vec<usize> {
        let (nodes, key_index) = (&self.tree.nodes, self.tree.key_index_for(&self.tree.nodes, self.commit.commit_gen()));
        let exiting = |idx: usize| self.subtree_exiting(idx);
        let mut deps = Vec::new();
        let mut push_overlay = |ov: usize| {
            let Some(a) = nodes[ov].above.as_ref() else { return };
            if !a.backdrop && let Some(j) = crate::runtime::anchor::anchor_index_live_in(nodes, key_index, ov, a, &exiting) {
                deps.push(j);
            }
            if nodes[ov].above_boundary.is_some() && let Some(b) = crate::runtime::anchor::boundary_index_live(nodes, key_index, ov, &exiting) {
                deps.push(b);
            }
        };
        if let Some(indices) = self.tree.fresh_input_indices() {
            for &ov in &indices.above_overlays { push_overlay(ov); }
            for id in self.paint.last_anchor_targets.keys() {
                if let Some(&ov) = self.tree.node_index.get(id) && nodes[ov].above.as_ref().is_some_and(|a| a.backdrop) && nodes[ov].above_boundary.is_some() {
                    push_overlay(ov);
                }
            }
        } else {
            for (ov, m) in nodes.iter().enumerate() { if m.above.is_some() { push_overlay(ov); } }
        }
        deps
    }

    /// Records rigid-scroll slots for active scroll viewports right after `keep_end`.
    fn record_scroll_slots(&mut self, vp: [f32; 4]) {
        if !self.paint.keep.or_init().recording || self.reduced_motion
            || !self.motion.flying.is_empty() || !self.scene.exiting().is_empty()
            || self.scroll.scrolls.is_empty() || !self.scroll.requests.is_empty()
        {
            return;
        }
        let lists = self.node_lists();
        if lists.scrolls.is_empty() { return; }
        let s = self.env.scale;
        let pow2 = is_pow2_scale(s);
        let (mut recorded, mut pool) = {
            let cycles = &mut self.paint.keep.or_insert().cycles;
            (std::mem::take(&mut cycles.scrolls), std::mem::take(&mut cycles.scroll_pool))
        };
        recorded.clear();
        let k = self.paint.keep.or_init();
        let store = self.scene.store();
        let has_active_tracks = store.active_len() > 0;
        let mut above_deps: Option<Vec<usize>> = None;
        for &v in &lists.scrolls {
            let vn = self.tree.node(v);
            let Some(sp) = vn.scroll else { continue };
            if sp.stick_bottom || vn.virtual_list() || vn.scroll_edges.fade != 0.0
                || vn.sticky.is_some() || vn.above.is_some() || self.paint.is_lifted_anchor(v)
                || vn.vis.clip.is_some_and(|f| f != [0.0; 4])
                || !vn.vis.cutouts.is_empty() || vn.vis.effect.is_some()
                || vn.vis.backdrop_blur > 0.0 || vn.vis_flags.cache()
                || vn.vis.cold.get().is_some_and(|c| c.shader.is_some() || c.mask.is_some() || c.motion_blur.is_some())
            {
                continue;
            }
            let (axes_x, axes_y) = (vn.scroll_axes.x(), vn.scroll_axes.y());
            let Some(st) = self.scroll.scrolls.get(&vn.id) else { continue };
            if !is_scroll_moving(st, axes_x, axes_y) || st.slack.height() != 0.0 || st.nudge.due().is_some()
                || st.coast_elastic != [false, false]
                || !self.paint.seen.get(v).copied().unwrap_or(false)
            {
                continue;
            }
            let end = k.recs[v].end as usize;
            if end <= v + 1 || end > self.tree.nodes.len() { continue; }
            if self.tree.has_above {
                let deps = above_deps.get_or_insert_with(|| { let mut d = self.collect_above_dep_targets(); rune_core::sort::sort_usize(&mut d); d });
                if sorted_has_in_range(deps, v, end) { continue; }
            }
            if k.cycles.track_slots.iter().any(|ts| ts.node >= v && ts.node < end) { continue; }
            if lists.on_scroll_offset.binary_search(&v).is_ok() || lists.on_scroll_offset_tx.binary_search(&v).is_ok() || lists.at_bottom.binary_search(&v).is_ok()
                || sorted_has_in_range(&lists.on_visible, v, end) || sorted_has_in_range(&lists.on_drawn_layout, v, end) || sorted_has_in_range(&lists.on_visible_rows, v, end)
            {
                continue;
            }
            let vinh = self.paint.inh_scratch[v];
            let (vinh_clip, vinh_paint_clip) = self.paint.inh_clips_of(&vinh);
            let vcold = self.paint.inh_cold_of(&vinh);
            let vmod = self.paint.inh_mod_of(&vinh);
            if vmod.scale != 1.0 || vmod.turn != 0 || vinh.in_cache() || vinh.skip_paint() || vinh.anchor_hidden()
                || vcold.anchor != vcold.anchor_to || vcold.rounded.is_some() || vcold.blur != 0.0
                || vcold.snap_layer != 0 || vcold.cover != [0.0; 2] || vcold.press_off_by != [0.0; 2]
                || vcold.scroll_dy_err != 0.0 || vcold.scroll_rigid_err != 0.0 || vcold.snap_phase_err != 0.0
                || vcold.rigid_corr != [0.0; 2]
                || vcold.snap_parent.is_some_and(|p| p.left_moving())
                || vinh_paint_clip.iter().any(|e| e.abs() >= 1e6)
            {
                continue;
            }
            let (drawn_x, drawn_y) = (st.drawn_x, st.drawn.y() as f32);
            if grid(drawn_y, s) != drawn_y || grid(drawn_x, s) != drawn_x { continue; }
            let max_mag = if pow2 { 65536.0 } else { 8192.0 };
            if vinh.dx.abs() >= max_mag || vinh.dy.abs() >= max_mag
                || vinh.rigid[0].abs() >= max_mag || vinh.rigid[1].abs() >= max_mag
                || st.offset.abs() >= f64::from(max_mag) || st.x.offset.abs() >= f64::from(max_mag)
            {
                continue;
            }
            let extend_span = |span: &mut Option<(u32, u32)>, r: [u32; 2]| -> bool {
                if r[0] == r[1] { return true; }
                match span {
                    None => { *span = Some((r[0], r[1])); true }
                    Some((_, e)) if r[0] == *e => { *e = r[1]; true }
                    Some(_) => false,
                }
            };
            let first = k.recs[v + 1];
            let mut ie = first.inst_start;
            let (mut hs, mut ws, mut os, mut hls, mut ds) = (None, None, None, None, None);
            let (mut c, mut contiguous) = (v + 1, true);
            while c < end {
                let cr = k.recs[c];
                let cr_inst = cr.inst(&k.rec_extras);
                if !cr.keep() || cr.capture_slot() != 0 || cr_inst[0] != ie || cr.end as usize <= c
                    || !extend_span(&mut hs, cr.hits(&k.rec_extras))
                    || !extend_span(&mut ws, cr.wheel(&k.rec_extras))
                    || !extend_span(&mut os, cr.overlay(&k.rec_extras))
                    || !extend_span(&mut hls, cr.help(&k.rec_extras))
                    || !extend_span(&mut ds, cr.drop_hits(&k.rec_extras))
                {
                    contiguous = false;
                    break;
                }
                ie = cr_inst[1];
                c = cr.end as usize;
            }
            if !contiguous || c != end { continue; }
            let vis_clip = vinh_paint_clip;
            let vis_vp = intersect(vis_clip, vp);
            if vis_vp[2] <= vis_vp[0] || vis_vp[3] <= vis_vp[1] { continue; }
            let mut safe = intersect(intersect(vinh_clip, vis_clip), vp);
            for (fade, origin) in [(vcold.paint_fade, vcold.paint_fade_origin), (vcold.fade, vcold.fade_origin)] {
                let w = fade.map(soft_edges::fade_extent);
                if w[0] > 0.0 { safe[0] = safe[0].max(origin[0] + w[0]); }
                if w[1] > 0.0 { safe[1] = safe[1].max(origin[1] + w[1]); }
                if w[2] > 0.0 { safe[2] = safe[2].min(origin[2] - w[2]); }
                if w[3] > 0.0 { safe[3] = safe[3].min(origin[3] - w[3]); }
            }
            let mut ok = true;
            let mut vis_bounds = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
            let (mut has_vis_bounds, mut has_span, mut has_pointer_interactive) = (false, false, false);
            let (mut has_rewind_target, mut rewind_exact) = (false, pow2 && s <= 2.0);
            let (mut span_min_hi, mut span_max_lo) = ([f32::INFINITY; 2], [f32::NEG_INFINITY; 2]);
            let (mut off_max_lo, mut off_min_hi) = ([f32::NEG_INFINITY; 2], [f32::INFINITY; 2]);
            let mut agg_flags = 0u16;
            for j in v + 1..end {
                let (m, rec, sr) = (self.tree.node(j), k.recs[j], k.shift[j]);
                if m.scroll.is_some() || m.virtual_list() || m.looping.is_some()
                    || m.vis.cold.get().is_some_and(|c| c.dot_cycle.is_some())
                    || m.sticky.is_some()
                    || m.above.is_some() || m.vis_flags.raise() || self.paint.is_lifted_anchor(j) || m.input.is_some()
                    || !m.live.is_empty() || m.handlers.get().is_some_and(|h| h.drawn_rect.is_some() || h.reveal_caret.is_some())
                    || (axes_x && m.text_spec().is_some_and(|t| t.cold.has_nowrap_line_layout()))
                    || (has_active_tracks && store.is_animating(m.id, rune_motion::prop::OPACITY))
                    || self.paint.inh_scratch[j].snap_off() || !rec.keep() || sr.contain != 0 || (sr.extra_flags & (shift::HAS_CLIPPED_SHADOW | shift::HAS_SUB_HALF_PX)) != 0
                {
                    ok = false; break;
                }
                if node_pointer_interactive(m) { has_pointer_interactive = true; }
                agg_flags |= sr.flags & (INNER_CLIP | INNER_HOVER | CLIP_HIT | HAS_LAYER | INNER_ROUND | HAS_TEXT_FADE | HAS_UNBOXED_SHAPE | HAS_ATLAS_GLYPH | HAS_OUTLINE_GLYPH);
                if !self.paint.seen[j] {
                    if (sr.flags & SHIFT_OFF) == 0 || (sr.flags & INNER_ROUND) != 0 { ok = false; break; }
                    let cb = sr.cull;
                    let (ol, or_, oa, ob) = (cb[2] < vis_vp[0] - SAFE_PAD, cb[0] > vis_vp[2] + SAFE_PAD, cb[3] < vis_vp[1] - SAFE_PAD, cb[1] > vis_vp[3] + SAFE_PAD);
                    if (axes_y && !axes_x && (ol || or_)) || (axes_x && !axes_y && (oa || ob)) { continue; }
                    if axes_y && oa { off_max_lo[1] = off_max_lo[1].max(cb[3]); }
                    else if axes_y && ob { off_min_hi[1] = off_min_hi[1].min(cb[1]); }
                    else if axes_x && ol { off_max_lo[0] = off_max_lo[0].max(cb[2]); }
                    else if axes_x && or_ { off_min_hi[0] = off_min_hi[0].min(cb[0]); }
                    else { ok = false; break; }
                } else {
                    if (sr.flags & SHIFT_VIS) == 0 { ok = false; break; }
                    let has_kids = j + 1 < rec.end as usize;
                    let own_inst = if has_kids { rec.inst_start != k.recs[j + 1].inst_start } else { rec.inst_end(&k.rec_extras) > rec.inst_start };
                    let own_hit = rec.own_hit();
                    let transparent = !own_inst && !own_hit && m.text().is_none()
                        && m.vis.clip.is_none() && m.vis.clip_radius.is_none() && m.vis.clip_corners.is_none()
                        && m.vis.opacity >= 1.0 && m.vis.layer_opacity >= 1.0
                        && !m.vis.tracks_hover_paint() && !m.vis_flags.hover_group()
                        && self.paint.inh_paint_clip_of(&self.paint.inh_scratch[j]).iter().all(|e| e.abs() < 1e6);
                    let d = self.paint.drawn[j];
                    if m.key.is_some() || m.trace_name.is_some() {
                        has_rewind_target = true;
                        if rewind_exact {
                            let h = self.paint.inh_scratch[j];
                            rewind_exact = self.scene.presented(m.id).is_some_and(|p| {
                                let [rx0, ry0, rx1, ry1] = p.rect.edges();
                                let (x, y, w, hp) = (rx0 + h.dx, ry0 + h.dy, rx1 - rx0, ry1 - ry0);
                                x.to_bits() == d[0].to_bits()
                                    && y.to_bits() == d[1].to_bits()
                                    && w.to_bits() == d[2].to_bits()
                                    && hp.to_bits() == d[3].to_bits()
                                    && grid(x, s) == x
                                    && grid(y, s) == y
                                    && grid(w, s) == w
                                    && grid(hp, s) == hp
                                    && x.abs() < 32768.0
                                    && y.abs() < 32768.0
                                    && w < 32768.0
                                    && hp < 32768.0
                            });
                        }
                    }
                    if transparent {
                        span_min_hi = [span_min_hi[0].min((d[0] + d[2]) * s), span_min_hi[1].min((d[1] + d[3]) * s)];
                        span_max_lo = [span_max_lo[0].max(d[0] * s), span_max_lo[1].max(d[1] * s)];
                        has_span = true;
                    } else {
                        let b = if has_kids && m.text().is_none() { [d[0] * s - 2.0, d[1] * s - 2.0, (d[0] + d[2]) * s + 2.0, (d[1] + d[3]) * s + 2.0] } else { sr.bounds };
                        vis_bounds = shift::union_bounds(vis_bounds, b);
                        has_vis_bounds = true;
                        if bounds_outside_safe(vis_bounds, safe, axes_x, axes_y) { ok = false; break; }
                    }
                }
            }
            if !ok || ((agg_flags & INNER_ROUND) != 0 && (agg_flags & HAS_TEXT_FADE) != 0) { continue; }
            let inst_range = first.inst_start as usize..ie as usize;
            for q in &self.instances[inst_range.clone()] {
                if q.kind() != Some(Kind::LayerEnd) {
                    vis_bounds = shift::union_bounds(vis_bounds, shift::reach(q));
                    has_vis_bounds = true;
                    if bounds_outside_safe(vis_bounds, safe, axes_x, axes_y) { ok = false; break; }
                }
            }
            if !ok { continue; }
            let to_range = |sp: Option<(u32, u32)>| sp.map_or(0..0, |(a, b)| a as usize..b as usize);
            let (hits_r, wheel_r, overlay_r, help_r, drop_r) = (to_range(hs), to_range(ws), to_range(os), to_range(hls), to_range(ds));
            let has_inner_or_layer = (agg_flags & (INNER_CLIP | HAS_LAYER)) != 0;
            if (has_inner_or_layer
                && (self.paint.inh_clips.len().saturating_add(end - v) >= inh::CLIP_OVERFLOW as usize
                    || self.paint.inh_scratch[v + 1..end].iter().any(|h| h.clip_id == inh::CLIP_OVERFLOW)))
                || (self.tree.has_sticky
                    && (self.scroll.sticky_frame.has_overflow()
                        || self.scroll.sticky_frame.frames_len().saturating_add(end - v) >= u16::MAX as usize))
            {
                continue;
            }
            let (mut painted_base, mut base_clip_ids, mut base_cold_ids) = pool.pop().map_or_else(
                || (None, Vec::new(), Vec::new()),
                |sl| (sl.painted_base, sl.base_clip_ids, sl.base_cold_ids),
            );
            if !pow2 {
                let mut b = painted_base.unwrap_or_default();
                b.v_inh = [vinh.dx, vinh.dy, vinh.rigid[0], vinh.rigid[1]];
                b.drawn.clear(); b.drawn.extend(self.paint.drawn[v + 1..end].iter().map(|d| [d[0], d[1]]));
                b.inh.clear(); b.inh.extend(self.paint.inh_scratch[v + 1..end].iter().map(|h| [h.dx, h.dy, h.rigid[0], h.rigid[1]]));
                if self.tree.has_sticky && self.scroll.sticky_frame.len() == self.tree.nodes.len() {
                    if b.sticky_frame.retained_bytes() == 0 { b.sticky_frame = self.scroll.sticky_frame.slice_clone(v + 1..end); }
                    else { b.sticky_frame.prepare_reusing_ancestors(end - (v + 1), None); b.sticky_frame.copy_range_from(0, v + 1, end - (v + 1), &self.scroll.sticky_frame); }
                } else { b.sticky_frame.clear(); }
                b.hits.clear(); b.hits.extend(self.hit.hits[hits_r.clone()].iter().map(|&(_, r)| r));
                b.wheel.clear(); b.wheel.extend(self.hit.wheel_hits[wheel_r.clone()].iter().map(|&(_, r)| r));
                b.overlay.clear(); b.overlay.extend_from_slice(&self.hit.overlay_hits[overlay_r.clone()]);
                b.help.clear(); b.help.extend(self.hit.help_hits[help_r.clone()].iter().map(|&(_, r, _, _)| r));
                b.drop.clear(); b.drop.extend(self.hit.drop_hits[drop_r.clone()].iter().map(|&(_, r, _)| r));
                b.group_rects.clear();
                if (agg_flags & INNER_HOVER) != 0 {
                    for j in v + 1..end {
                        let m = self.tree.node(j);
                        if m.vis.tracks_hover_paint() || m.vis_flags.hover_group() {
                            b.group_rects.push((j, self.paint.inh_cold_of(&self.paint.inh_scratch[j]).group_rect));
                        }
                    }
                }
                painted_base = Some(b);
            } else { painted_base = None; }
            base_clip_ids.clear();
            if has_inner_or_layer { base_clip_ids.extend(self.paint.inh_scratch[v + 1..end].iter().map(|h| h.clip_id)); }
            base_cold_ids.clear();
            if (agg_flags & (INNER_ROUND | INNER_HOVER)) != 0 { base_cold_ids.extend(self.paint.inh_scratch[v + 1..end].iter().map(|h| h.cold)); }
            let check_inst = self.instances[inst_range.clone()].iter().enumerate()
                .find(|(_, q)| q.kind() != Some(Kind::LayerEnd))
                .map(|(off, q)| (inst_range.start + off, q.params[1], q.rect));
            let parent_phase = vn.parent().map_or(0.0, |p| self.paint.inh_cold_of(&self.paint.inh_scratch[p]).snap_phase);
            recorded.push(ScrollSlot {
                node: v, node_id: vn.id, end, inst: inst_range,
                hits: hits_r, wheel: wheel_r, overlay: overlay_r, help: help_r, drop: drop_r,
                viewport_clip: vinh_clip, viewport_paint_clip: vis_clip, safe, vis_vp,
                vis_bounds, has_vis_bounds, span_min_hi, span_max_lo, has_span, off_max_lo, off_min_hi,
                flags: agg_flags, has_pointer_interactive, s, parent_phase, snap_phase: vcold.snap_phase,
                painted_drawn: [drawn_x, drawn_y], applied_drawn: [drawn_x, drawn_y], painted_rigid: vinh.rigid,
                applied_snap: [
                    effective_coord(vinh.rigid[0], 0.0, s, vcold.rigid_gliding[0]),
                    effective_coord(vinh.rigid[1], vcold.snap_phase, s, vcold.rigid_gliding[1]),
                ],
                rigid_gliding: vcold.rigid_gliding,
                check_inst, painted_base, base_clip_ids, base_cold_ids,
                has_rewind_target, rewind_exact: !has_rewind_target || rewind_exact,
                invalidated_keep: false,
            });
        }
        let cyc = &mut self.paint.keep.or_insert().cycles;
        cyc.scrolls = recorded;
        cyc.scroll_pool = pool;
        cyc.scroll_base_inh_clips_len = self.paint.inh_clips.len();
        cyc.scroll_base_inh_cold_len = self.paint.inh_cold.len();
        cyc.scroll_base_sticky_frames_len = self.scroll.sticky_frame.frames_len();
    }

    fn plan_scroll_slots(&mut self, step_dt: f32) -> Result<Option<ScrollStep>, &'static str> {
        if (self.motion.anim_sources() & AnimSource::SCROLL) == 0 { return Ok(None); }
        if self.paint.keep.or_init().cycles.scrolls.is_empty()
            || !self.scroll.requests.is_empty()
            || self.scroll.drag_edge.active() || self.pointer.touch_scroll().is_some()
            || self.pointer.captured() || self.edit.selectable.phase.dragging() || self.autoscroll_cursor().is_some()
        {
            return Err("motion: a scroll");
        }
        let lists = self.node_lists();
        let slots = &self.paint.keep.or_init().cycles.scrolls;
        let track_slots = &self.paint.keep.or_init().cycles.track_slots;
        let fill_slots = &self.paint.keep.or_init().cycles.fill_slots;
        let scale_f64 = f64::from(self.env.scale);
        let land_wheels = !self.wheel_glides();
        let commit_gen = self.commit.commit_gen();
        let mut planned: Option<ScrollStep> = None;
        for &v in &lists.scrolls {
            let vn = self.tree.node(v);
            if vn.scroll.is_none() || self.subtree_exiting(v) { continue; }
            let Some(st) = self.scroll.scrolls.get(&vn.id) else { continue };
            if st.nudge.due().is_some() || st.slack.height() != 0.0 || st.coast_elastic != [false, false] { return Err("motion: a scroll"); }
            let (axes_x, axes_y) = (vn.scroll_axes.x(), vn.scroll_axes.y());
            if !is_scroll_moving(st, axes_x, axes_y) { continue; }
            if planned.is_some() { return Err("motion: a scroll"); }
            let slot_idx = slots.binary_search_by_key(&v, |sl| sl.node).ok().filter(|&i| slots[i].node_id == vn.id).ok_or("motion: a scroll")?;
            let sl = &slots[slot_idx];
            if track_slots.iter().any(|ts| ts.node >= sl.node && ts.node < sl.end)
                || fill_slots.iter().any(|fs| fs.node >= sl.node && fs.node < sl.end)
            { return Err("motion: a scroll"); }
            if sl.has_pointer_interactive && self.pointer.pos.is_some() { return Err("motion: a scroll"); }
            if axes_y && self.scroll_overflow(v).max(0.0).to_bits() != st.max.to_bits() { return Err("motion: a scroll"); }
            if axes_x && self.plain_scroll_overflow_x(v).max(0.0).to_bits() != st.x.max.to_bits() { return Err("motion: a scroll"); }
            let (mut next_x, mut x_moving, mut moved_hand, mut source_x) = (st.x, false, false, None);
            if axes_x && !matches!(next_x.motion, XMotion::Rest) {
                let frame = scroll_mode::XFrame { spring: st.spring, dt: step_dt, catch_up: false, scale: scale_f64, land_wheel: land_wheels, settled: self.settled };
                let stepped = next_x.motion.step(&mut next_x.offset, next_x.max, frame);
                if !stepped.moving || next_x.offset <= 0.0 || next_x.offset >= next_x.max { return Err("motion: a scroll"); }
                moved_hand |= stepped.by_hand;
                source_x = stepped.source;
                x_moving = true;
            }
            let (mut next_offset, mut next_mode, mut y_moving, mut source_y) = (st.offset, st.mode, false, None);
            if axes_y {
                drop(scroll_mode::step(&mut next_mode, scroll_mode::Event::Step { x_v: next_x.coast() }));
                let before = next_offset;
                match next_mode {
                    scroll_mode::ScrollMode::Glide { v: vel, to: aim, direct, .. } => {
                        let to = aim.offset().map_or(st.max, |t| t.min(st.max));
                        if next_offset >= st.max && to >= st.max { return Err("motion: a scroll"); }
                        let mut g = Some(vel);
                        if !scroll_offset::glide_axis(st.glide_spring(), &mut next_offset, &mut g, to, step_dt) { return Err("motion: a scroll"); }
                        let nv = g.ok_or("motion: a scroll")?;
                        next_mode = next_mode.to_glide_with(nv, aim, direct);
                        moved_hand |= direct;
                        if (next_offset - before).abs() > 1e-6 {
                            source_y = Some(if direct { crate::ScrollSource::Direct } else if matches!(aim, GlideTo::Snap(_)) { crate::ScrollSource::Momentum } else { crate::ScrollSource::Programmatic });
                        }
                        y_moving = true;
                    }
                    scroll_mode::ScrollMode::Momentum { v: vel, .. } if vel.abs() > 1.0 => {
                        let decay = (-SCROLL_DECAY * step_dt).exp();
                        next_offset += f64::from(vel * (1.0 - decay) / SCROLL_DECAY);
                        if next_offset <= 0.0 || next_offset >= st.max { return Err("motion: a scroll"); }
                        next_mode = next_mode.to_momentum(vel * decay);
                        if (next_offset - before).abs() > 1e-6 { source_y = Some(crate::ScrollSource::Momentum); }
                        y_moving = true;
                    }
                    scroll_mode::ScrollMode::Wheel { mut curve, .. } => {
                        curve.follow(next_offset);
                        if curve.target() > st.max { curve.retarget(st.max, scale_f64); }
                        if land_wheels { curve.advance(f64::INFINITY, false); } else { curve.advance(f64::from(step_dt), false); }
                        next_offset = if curve.done() {
                            scroll_wheel::on_grid_or_end(curve.value(), st.max, scale_f64)
                        } else {
                            curve.value().clamp(0.0, st.max)
                        };
                        curve.applied(next_offset);
                        moved_hand = true;
                        if (next_offset - before).abs() > 1e-6 { source_y = Some(crate::ScrollSource::Direct); }
                        if curve.done() || next_offset <= 0.0 || next_offset >= st.max { return Err("motion: a scroll"); }
                        next_mode = next_mode.to_wheel(curve);
                        y_moving = true;
                    }
                    scroll_mode::ScrollMode::Momentum { .. } | scroll_mode::ScrollMode::Pinned(_) => return Err("motion: a scroll"),
                    scroll_mode::ScrollMode::Rest(_) => {}
                }
                if y_moving && (next_offset.clamp(0.0, st.max) - next_offset).abs() > 1e-6 { return Err("motion: a scroll"); }
                drop(scroll_mode::step(&mut next_mode, scroll_mode::Event::Laid(None)));
            }
            if !x_moving && !y_moving { return Err("motion: a scroll"); }
            let s = sl.s;
            if self.scroll_slot_snap_mode_changed(sl.node_id, (axes_x, axes_y), next_x.motion, next_mode, sl.rigid_gliding, s) {
                return Err("motion: a scroll");
            }
            let (next_drawn_y64, next_hold) = if axes_y { st.drawn.draw(next_offset, next_offset, false, s) } else { (st.drawn.y(), st.drawn) };
            let next_drawn_y = next_drawn_y64 as f32;
            let next_drawn_x = if axes_x { grid(next_x.shift() as f32, s) } else { st.drawn_x };
            if st.snap_phase.needs_sample(commit_gen, false, s) { return Err("motion: a scroll"); }
            let phase_px = st.snap_phase.current_phase();
            if crate::runtime::scroll::drawn::wrap_phase_px(f64::from(sl.parent_phase) + f64::from(phase_px)).to_bits() != sl.snap_phase.to_bits() {
                return Err("motion: a scroll");
            }
            let next_held = self.scene.presented(vn.id).is_some_and(|p| {
                self.bottom_offset(v, p.rect.edges()[3]).is_some_and(|b| (next_offset - b).abs() < 0.5)
            });
            let (total_ddx, total_ddy) = (-(next_drawn_x - sl.painted_drawn[0]), -(next_drawn_y - sl.painted_drawn[1]));
            let (ddx, ddy) = (-(next_drawn_x - sl.applied_drawn[0]), -(next_drawn_y - sl.applied_drawn[1]));
            if !total_ddx.is_finite() || !total_ddy.is_finite() || !ddx.is_finite() || !ddy.is_finite() { return Err("motion: a scroll"); }
            if sl.has_rewind_target
                && (!sl.rewind_exact
                    || grid(ddx, s) != ddx
                    || grid(ddy, s) != ddy
                    || total_ddx.abs() >= 32768.0
                    || total_ddy.abs() >= 32768.0)
                && self.motion.rewind_recording()
            {
                return Err("motion: a scroll");
            }
            let (new_rx, new_ry) = (sl.painted_rigid[0] + total_ddx, sl.painted_rigid[1] + total_ddy);
            let max_mag = if is_pow2_scale(s) { 65536.0 } else { 8192.0 };
            if new_rx.abs() >= max_mag || new_ry.abs() >= max_mag { return Err("motion: a scroll"); }
            let target_snap = [
                effective_coord(new_rx, 0.0, s, sl.rigid_gliding[0]),
                effective_coord(new_ry, sl.snap_phase, s, sl.rigid_gliding[1]),
            ];
            let paint_snap = [
                effective_coord(sl.painted_rigid[0], 0.0, s, sl.rigid_gliding[0]),
                effective_coord(sl.painted_rigid[1], sl.snap_phase, s, sl.rigid_gliding[1]),
            ];
            let step_x = target_snap[0] - sl.applied_snap[0];
            let step_y = target_snap[1] - sl.applied_snap[1];
            let is_int_step = step_x == step_x.trunc() && step_y == step_y.trunc();
            if !is_int_step && (sl.flags & (HAS_ATLAS_GLYPH | HAS_UNBOXED_SHAPE)) != 0 {
                return Err("motion: a scroll");
            }
            let next_gliding = sl.rigid_gliding[0] || sl.rigid_gliding[1];
            let next_subpx = (target_snap[0] - target_snap[0].round()).abs() >= 1.0 / 256.0 || (target_snap[1] - target_snap[1].round()).abs() >= 1.0 / 256.0;
            if (sl.flags & HAS_OUTLINE_GLYPH) != 0 && (!self.text.draws_outline_glides() || !next_gliding || !next_subpx) { return Err("motion: a scroll"); }
            if (sl.flags & HAS_ATLAS_GLYPH) != 0 && next_gliding && next_subpx && self.text.draws_outline_glides() { return Err("motion: a scroll"); }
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
            planned = Some(ScrollStep {
                slot_idx, next_offset, next_mode, next_x, next_drawn_y, next_hold, next_drawn_x,
                next_held, moved_hand, source_y, source_x, ddx, ddy, total_ddx, total_ddy,
                step_x, step_y, total_step_x: tsx, total_step_y: tsy, target_snap, next_raw,
            });
        }
        let Some(step) = planned else { return Err("motion: a scroll"); };
        if slots.iter().enumerate().any(|(idx, sl)| idx != step.slot_idx && sl.invalidated_keep) {
            return Err("motion: a scroll");
        }
        Ok(Some(step))
    }

    fn predict_scroll_steps(&self, steps: &[ScrollStep], predicted: &mut [Instance]) {
        let slots = &self.paint.keep.or_init().cycles.scrolls;
        for step in steps {
            let sl = &slots[step.slot_idx];
            if step.step_x != 0.0 || step.step_y != 0.0 {
                shift::layers::translate_subtree_instances(&mut predicted[sl.inst.clone()], sl.viewport_paint_clip, (sl.flags & INNER_CLIP) != 0, step.step_x, step.step_y);
            }
        }
    }

    fn apply_scroll_steps(&mut self, steps: &[ScrollStep], patched: &mut Vec<u32>) {
        let cyc = &self.paint.keep.or_init().cycles;
        let (base_clips_len, base_cold_len, base_sticky_len) =
            (cyc.scroll_base_inh_clips_len, cyc.scroll_base_inh_cold_len, cyc.scroll_base_sticky_frames_len);
        for step in steps {
            let (node, node_id, end, inst, hits, wheel, overlay, help, drop_r, vp_clip, vp_pclip, flags, s, need_inval, base, base_clip_ids, base_cold_ids) = {
                let sl = &mut self.paint.keep.or_insert().cycles.scrolls[step.slot_idx];
                sl.applied_drawn = [step.next_drawn_x, step.next_drawn_y];
                sl.applied_snap = step.target_snap;
                if let Some((_, _, ref mut r)) = sl.check_inst { r[0] += step.step_x; r[1] += step.step_y; }
                let inval = !sl.invalidated_keep;
                sl.invalidated_keep = true;
                (sl.node, sl.node_id, sl.end, sl.inst.clone(), sl.hits.clone(), sl.wheel.clone(),
                    sl.overlay.clone(), sl.help.clone(), sl.drop.clone(), sl.viewport_clip,
                    sl.viewport_paint_clip, sl.flags, sl.s, inval, sl.painted_base.take(),
                    std::mem::take(&mut sl.base_clip_ids), std::mem::take(&mut sl.base_cold_ids))
            };
            if let Some(st) = self.scroll.scrolls.get_mut(&node_id) {
                (st.offset, st.mode, st.x, st.held, st.drawn, st.drawn_x) = (
                    step.next_offset, step.next_mode, step.next_x, step.next_held,
                    step.next_hold, step.next_drawn_x,
                );
                st.snap_phase.note_still(f64::from(step.next_drawn_y), step.next_offset);
                if step.moved_hand { st.moved(); }
                if let Some(src) = step.source_x { st.note_source(src); }
                if let Some(src) = step.source_y { st.note_source(src); }
            }
            if step.moved_hand && self.tracks_hand_scroll_hover() {
                self.note_hand_scroll_frame(node_id, self.clock);
                let due = self.earliest_retained_scroll_hold_due(self.clock); self.wake_for_scroll_hold(due);
            }
            self.paint.pixel_snap.or_insert().advance_rigid_raw(node_id, step.next_raw);
            let (has_inner, has_layer, has_round, has_hover) =
                ((flags & INNER_CLIP) != 0, (flags & HAS_LAYER) != 0, (flags & INNER_ROUND) != 0, (flags & INNER_HOVER) != 0);
            if step.step_x != 0.0 || step.step_y != 0.0 {
                shift::layers::translate_subtree_instances(&mut self.instances[inst.clone()], vp_pclip, has_inner, step.step_x, step.step_y);
                for (off, q) in self.instances[inst.clone()].iter().enumerate() {
                    if q.kind() != Some(Kind::LayerEnd) { patched.push((inst.start + off) as u32); }
                }
            }
            if step.ddx != 0.0 || step.ddy != 0.0 {
                let pow2 = is_pow2_scale(s);
                if let Some(ref b) = base {
                    for ((_, r), &br) in self.hit.hits[hits].iter_mut().zip(&b.hits) { *r = shift_rect(br, step.total_ddx, step.total_ddy); }
                    for ((_, r), &br) in self.hit.wheel_hits[wheel].iter_mut().zip(&b.wheel) { *r = shift_rect(br, step.total_ddx, step.total_ddy); }
                    for (r, &br) in self.hit.overlay_hits[overlay].iter_mut().zip(&b.overlay) { *r = shift_rect(br, step.total_ddx, step.total_ddy); }
                    for ((_, r, _, _), &br) in self.hit.help_hits[help].iter_mut().zip(&b.help) { *r = shift_rect(br, step.total_ddx, step.total_ddy); }
                    for ((_, r, _), &br) in self.hit.drop_hits[drop_r].iter_mut().zip(&b.drop) { *r = shift_rect(br, step.total_ddx, step.total_ddy); }
                } else {
                    for (_, r) in &mut self.hit.hits[hits] { *r = shift_rect(*r, step.ddx, step.ddy); }
                    for (_, r) in &mut self.hit.wheel_hits[wheel] { *r = shift_rect(*r, step.ddx, step.ddy); }
                    for r in &mut self.hit.overlay_hits[overlay] { *r = shift_rect(*r, step.ddx, step.ddy); }
                    for (_, r, _, _) in &mut self.hit.help_hits[help] { *r = shift_rect(*r, step.ddx, step.ddy); }
                    for (_, r, _) in &mut self.hit.drop_hits[drop_r] { *r = shift_rect(*r, step.ddx, step.ddy); }
                }
                self.hit.invalidate_grids();
                let update_sticky_frame = self.tree.has_sticky && self.scroll.sticky_frame.len() == self.tree.nodes.len();
                if has_inner || has_layer { self.paint.inh_clips.truncate(base_clips_len); }
                if has_round || has_hover { self.paint.inh_cold.truncate(base_cold_len); }
                if update_sticky_frame && base.is_some() { self.scroll.sticky_frame.truncate_frames(base_sticky_len); }
                let mut layer_end = 0usize;
                for (d, j) in (node + 1..end).enumerate() {
                    if has_layer && (self.paint.keep.or_init().shift[j].flags & SELF_LAYER) != 0 {
                        layer_end = layer_end.max(self.paint.keep.or_init().recs[j].end as usize);
                    }
                    let mut h = self.paint.inh_scratch[j];
                    if let Some(ref b) = base {
                        let bi = b.inh[d];
                        h.dx = shift_offset(bi[0], step.total_ddx, s, false);
                        h.dy = shift_offset(bi[1], step.total_ddy, s, false);
                        h.rigid[0] = shift_offset(bi[2], step.total_ddx, s, false);
                        h.rigid[1] = shift_offset(bi[3], step.total_ddy, s, false);
                        let bd = b.drawn[d];
                        let old_d = self.paint.drawn[j];
                        let nx = if step.total_ddx == 0.0 { bd[0] } else { grid(bd[0] + step.total_ddx, s) };
                        let ny = if step.total_ddy == 0.0 { bd[1] } else { grid(bd[1] + step.total_ddy, s) };
                        self.paint.drawn[j] = [nx, ny, old_d[2], old_d[3]];
                    } else {
                        h.dx = shift_offset(h.dx, step.ddx, s, pow2);
                        h.dy = shift_offset(h.dy, step.ddy, s, pow2);
                        h.rigid[0] = shift_offset(h.rigid[0], step.ddx, s, pow2);
                        h.rigid[1] = shift_offset(h.rigid[1], step.ddy, s, pow2);
                        let old_d = self.paint.drawn[j];
                        self.paint.drawn[j] = [old_d[0] + step.ddx, old_d[1] + step.ddy, old_d[2], old_d[3]];
                    }
                    if has_inner || has_layer {
                        let mut orig = h;
                        orig.clip_id = base_clip_ids[d];
                        let (mut c, mut pc) = self.paint.inh_clips_of(&orig);
                        shift::layers::shift_clip_against_outer(&mut c, vp_clip, step.total_step_x, step.total_step_y);
                        if j < layer_end { shift::layers::shift_open_clip(&mut pc, step.total_step_x, step.total_step_y); }
                        else { shift::layers::shift_clip_against_outer(&mut pc, vp_pclip, step.total_step_x, step.total_step_y); }
                        let parent_cid = self.tree.node(j).parent().map_or(inh::CLIP_DEFAULT, |p| self.paint.inh_scratch[p].clip_id);
                        self.paint.set_inh_clips(&mut h, parent_cid, c, pc);
                    }
                    if has_round || has_hover {
                        let m = self.tree.node(j);
                        let parent_cold = m.parent().map_or(0, |p| self.paint.inh_scratch[p].cold);
                        let src_cold = base_cold_ids[d];
                        let mut cold = if src_cold == 0 { InhCold::DEFAULT } else { self.paint.inh_cold[src_cold as usize - 1] };
                        if has_hover {
                            if m.vis.tracks_hover_paint() || m.vis_flags.hover_group() {
                                let br = base.as_ref().and_then(|b| b.group_rects.binary_search_by_key(&j, |&(idx, _)| idx).ok().map(|k| b.group_rects[k].1)).unwrap_or(cold.group_rect);
                                cold.group_rect = shift_rect(br, step.total_ddx, step.total_ddy);
                            } else {
                                cold.group_rect = if parent_cold == 0 { inh::DEFAULT_GROUP_RECT } else { self.paint.inh_cold[parent_cold as usize - 1].group_rect };
                            }
                        }
                        if has_round { shift::layers::shift_rounded_mask(&mut cold.rounded, step.total_step_x, step.total_step_y); }
                        h.cold = if cold == InhCold::DEFAULT { 0 }
                            else if parent_cold != 0 && self.paint.inh_cold[parent_cold as usize - 1] == cold { parent_cold }
                            else { let nc = self.paint.inh_cold.len() as u32 + 1; self.paint.inh_cold.push(cold); nc };
                    }
                    self.paint.inh_scratch[j] = h;
                    if update_sticky_frame {
                        if let Some(sf) = base.as_ref().and_then(|b| b.sticky_frame.get(d).copied()) {
                            self.scroll.sticky_frame.set(j, [
                                sf[0], sf[1], sf[2] + step.total_ddy, sf[3] + step.total_ddy,
                                sf[4], sf[5], sf[6] + step.total_ddx, sf[7] + step.total_ddx,
                            ]);
                        } else {
                            let sf = self.scroll.sticky_frame[j];
                            self.scroll.sticky_frame.set(j, [
                                sf[0], sf[1], sf[2] + step.ddy, sf[3] + step.ddy,
                                sf[4], sf[5], sf[6] + step.ddx, sf[7] + step.ddx,
                            ]);
                        }
                    }
                }
                if node + 1 < end {
                    self.paint.bump_drawn_gen();
                }
                let vh = &mut self.paint.inh_scratch[node];
                if let Some(ref b) = base {
                    vh.dx = shift_offset(b.v_inh[0], step.total_ddx, s, false);
                    vh.dy = shift_offset(b.v_inh[1], step.total_ddy, s, false);
                    vh.rigid[0] = shift_offset(b.v_inh[2], step.total_ddx, s, false);
                    vh.rigid[1] = shift_offset(b.v_inh[3], step.total_ddy, s, false);
                } else {
                    vh.dx = shift_offset(vh.dx, step.ddx, s, pow2);
                    vh.dy = shift_offset(vh.dy, step.ddy, s, pow2);
                    vh.rigid[0] = shift_offset(vh.rigid[0], step.ddx, s, pow2);
                    vh.rigid[1] = shift_offset(vh.rigid[1], step.ddy, s, pow2);
                }
            }
            let sl = &mut self.paint.keep.or_insert().cycles.scrolls[step.slot_idx];
            (sl.painted_base, sl.base_clip_ids, sl.base_cold_ids) = (base, base_clip_ids, base_cold_ids);
            if need_inval { invalidate_keep_chain(&self.tree.nodes, &mut self.paint.keep.or_insert().recs, node, end); }
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintCycleScrollCoreExt {
    fn plain_scroll_overflow_x(&self, v: usize) -> f64;
    fn collect_above_dep_targets(&self) -> Vec<usize>;
    fn record_scroll_slots(&mut self, vp: [f32; 4]);
    fn plan_scroll_slots(&mut self, step_dt: f32) -> Result<Option<ScrollStep>, &'static str>;
    fn predict_scroll_steps(&self, steps: &[ScrollStep], predicted: &mut [Instance]);
    fn apply_scroll_steps(&mut self, steps: &[ScrollStep], patched: &mut Vec<u32>);
}
