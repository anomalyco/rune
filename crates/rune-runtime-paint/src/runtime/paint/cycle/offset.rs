//! In-place `loop_step` translation-slot recording, validation, and patching for active
//! `El::live_offset(Tween::linear(..))` (`AnimSource::LIVE`, no `enter`/`leave`) and non-gliding
//! `prop::OFFSET` tracks (`AnimSource::TRACKS`) under a stationary clipped parent.
//!
//! Covers plain elided `El::cache` `[Kind::Layer(params[3] == 1.0, blur == 0.0), Kind::LayerEnd]`
//! pairs (which may overflow the stationary outer clip while strictly overlapping it) and
//! translatable non-layer rigid primitives staying strictly inside `safe` clip margins. Any
//! ambiguity declines recording or stepping so an ordinary `FrameDecision::Full` paint runs.

use std::ops::Range;

use crate::live::{LatchOp, LiveValue, Property};
use crate::render::{Blend, Kind, MAX_CACHE_DIM, layer_blur, unpack_u64_f32};
use crate::runtime::node_lists::NodeLists;
use crate::runtime::paint::build::pose;
use crate::runtime::paint::cache_layer::{RasterPhase, ScaleSettle};
use crate::runtime::paint::inh;
#[allow(unused_imports)]
use crate::runtime::paint::paint_ext::*;
use crate::runtime::rect::intersect;

use crate::runtime::paint::state::expand_text_line_layout_x;

use super::fast::invalidate_keep_chain;
use super::super::SCAN_DYNAMIC_EXCL;
use super::super::layout_shift::{node_hit_xy_bounds, offscreen::offscreen_node_rect_px};
use super::super::reclip::OPEN_EDGE;
use super::super::scan::{dynamic_ok, static_ok_ignoring_live};
use super::super::shift::{
    self, CLIP_HIT, HAS_ATLAS_GLYPH, HAS_LAYER, HAS_OUTLINE_GLYPH, HAS_TEXT_FADE,
    HAS_UNBOXED_SHAPE, INNER_CLIP, INNER_HOVER, INNER_ROUND, SHIFT_VIS, is_pow2_scale,
};
use super::super::slide::subtree_end;
use super::*;

const SAFE_PAD: f32 = 3.0;
const DISALLOWED_RIGID: u16 = INNER_CLIP | INNER_HOVER | CLIP_HIT | HAS_LAYER | INNER_ROUND
    | HAS_TEXT_FADE | HAS_UNBOXED_SHAPE | HAS_OUTLINE_GLYPH;

#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub enum OffsetSource { Track, LiveTween }

enum OffsetKind {
    Cached {
        caches: Vec<(NodeId, u64, [f32; 4])>,
        desc_ranges: Vec<Range<usize>>,
        vis_nodes: Vec<[f32; 4]>,
        vis_clip: [f32; 4],
    },
    Rigid {
        safe: [f32; 4],
        vis_bounds: [f32; 4],
        has_pointer_interactive: bool,
        has_hits: bool,
        ranges: [Range<usize>; 4],
        overlay_nodes: Vec<NodeId>,
    },
}

#[doc(hidden)] pub struct OffsetTrackSlot {
    #[doc(hidden)] pub node: usize,
    #[doc(hidden)] pub node_id: NodeId,
    #[doc(hidden)] pub end: usize,
    #[doc(hidden)] pub source: OffsetSource,
    #[doc(hidden)] pub inst: Range<usize>,
    outer_hit_clip: [f32; 4],
    outer_paint_clip: [f32; 4],
    vis_vp: [f32; 4],
    parent_dxy: [f32; 2],
    parent_snap_rest: Option<pixel_snap::Rest>,
    snap_boxes: Vec<[f32; 4]>,
    in_scroll: bool,
    s: f32,
    painted_off: [f32; 2],
    applied_off: [f32; 2],
    painted_snap: [f32; 2],
    applied_snap: [f32; 2],
    check_inst: Option<(usize, f32, [f32; 4])>,
    kind: OffsetKind,
    #[doc(hidden)] pub has_rewind_target: bool,
    rewind_exact: bool,
    pub(super) invalidated_keep: bool,
}

#[derive(Clone, Copy)]
#[doc(hidden)] pub struct OffsetStep {
    #[doc(hidden)] pub slot_idx: usize,
    #[doc(hidden)] pub next_off: [f32; 2],
    next_snap: [f32; 2],
    step_x: f32,
    step_y: f32,
}

#[derive(Default)]
#[doc(hidden)] pub struct OffsetPlan {
    #[doc(hidden)] pub track_updates: Vec<OffsetStep>,
    #[doc(hidden)] pub live_updates: Vec<OffsetStep>,
}

#[derive(Clone, Copy)]
struct RecordCtx {
    v: usize, end: usize, source: OffsetSource, pinh: Inh,
    pinh_clip: [f32; 4], pinh_paint_clip: [f32; 4], cache_vis_clip: [f32; 4], vis_vp: [f32; 4],
    painted_off: [f32; 2], off_d_painted: [f32; 2], rigid_px: [f32; 2],
    parent_snap_rest: Option<pixel_snap::Rest>, max_mag: f32, s: f32,
}

impl OffsetPlan {
    #[inline] #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.track_updates.is_empty() && self.live_updates.is_empty()
    }
}

impl OffsetTrackSlot {
    #[inline] #[doc(hidden)] pub fn holds(&self, instances: &[Instance]) -> bool {
        self.inst.end <= instances.len()
            && self.check_inst.is_none_or(|(at, k, r)| instances.get(at).is_some_and(|q| q.params[1] == k && q.rect == r))
    }

    #[inline] #[doc(hidden)] pub fn shift_check_after(&mut self, start: usize) {
        if let Some((at, _, _)) = &mut self.check_inst && *at > start { *at -= 1; }
    }

    #[inline] #[doc(hidden)] pub fn rebase_check(&mut self, old_start: usize, new_start: usize) {
        if let Some((at, _, _)) = &mut self.check_inst { *at = new_start + at.saturating_sub(old_start); }
    }

    #[inline] #[doc(hidden)] pub fn has_overlay_hits(&self) -> bool {
        matches!(&self.kind, OffsetKind::Rigid { ranges, .. } if !ranges[2].is_empty())
    }

    #[cfg_attr(not(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn push_rewind_nodes(&self, nodes: &[Node], out: &mut Vec<usize>) {
        if !self.has_rewind_target { return; }
        for (j, n) in nodes.iter().enumerate().take(self.end).skip(self.node) {
            if n.key.is_some() || n.trace_name.is_some() { out.push(j); }
        }
    }
}

#[inline] #[doc(hidden)] pub fn decode_offset_op(op: LatchOp) -> [f32; 2] {
    let b = match op { LatchOp::Snap(b) | LatchOp::Set(b) | LatchOp::Moving { to: b, .. } | LatchOp::Pulse { rest: b, .. } => b };
    <[f32; 2]>::decode(b)
}

/// Whole-pixel device translation matching `v * s + pixel_snap::offset_delta_px(v, s)` verbatim
/// (`state/pixel_snap.rs:96`).
#[inline] fn snap_offset_px(v: f32, s: f32) -> f32 {
    if v == 0.0 || !v.is_finite() || s <= 0.0 || !s.is_finite() { 0.0 } else { pixel_snap::round(v * s) }
}

/// True near `k + 0.5 - 1/128`, where 1-ULP `f32` drift can flip `quantize_px` across `0.5`.
#[inline] fn edge_near_snap_tie(v_px: f32) -> bool {
    !v_px.is_finite() || ((v_px - v_px.floor()) - (0.5 - 1.0 / 128.0)).abs() < 1.0 / 256.0
}

/// Wider tie guard for non-power-of-two `OffsetSource::Track` scales (e.g. `1.25x`, `1.5x`), where
/// `grid(base + off, s) * s` can differ from `base * s + quantize_px(off * s)` near half-pixels.
#[inline] fn track_near_snap_tie(v_px: f32, pow2: bool) -> bool {
    if pow2 { edge_near_snap_tie(v_px) }
    else { !v_px.is_finite() || ((v_px - v_px.floor()) - (0.5 - 1.0 / 128.0)).abs() < 1.0 / 32.0 }
}

#[inline] fn shift_rect(r: [f32; 4], dx: f32, dy: f32) -> [f32; 4] { [r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy] }
#[inline] fn overlaps_padded(e: [f32; 4], c: [f32; 4], p: f32) -> bool { e[2] > c[0] + p && e[0] < c[2] - p && e[3] > c[1] + p && e[1] < c[3] - p }
#[inline] fn sign_safe(lo: f32, hi: f32, d: f32) -> bool { (lo > 0.0 && lo + d > 0.0) || (hi < 0.0 && hi + d < 0.0) }

#[inline] fn centred_matches_plain(sp: pixel_snap::Rest, axis: usize, ra: f32, rb: f32) -> bool {
    pixel_snap::resting(sp, axis, (ra, rb)).is_none_or(|(lo, hi)| {
        let p_lo = pixel_snap::round(ra);
        lo == p_lo && hi == pixel_snap::round(rb).max(p_lo + 1.0)
    })
}

#[inline] fn translatable_kind(inst: &Instance) -> bool {
    matches!(inst.kind(), Some(Kind::Rect | Kind::Glyph | Kind::Gradient | Kind::Dashed | Kind::Image
        | Kind::Segment | Kind::Triangle | Kind::Radial | Kind::Inset | Kind::Shadow))
}

#[inline] fn node_pointer_interactive(m: &Node) -> bool {
    m.vis.tracks_hover_paint() || m.vis.tracks_hover_scale() || m.vis.tracks_press()
        || m.vis_flags.hit() || m.vis_flags.hover_group() || m.window_drag() != crate::el::WindowDrag::None
        || m.focus.get().is_some_and(|f| f.enabled) || m.help.is_some()
        || m.vis.cold.get().is_some_and(|c| c.image_menu.is_some())
        || m.handlers.get().is_some_and(|h| h.cursor.is_some() || h.takes_hit() || h.edge_drags.is_some() || h.drop.is_some() || h.app_drop.is_some())
        || m.text_spec().is_some_and(|t| t.selectable || t.cold.get().is_some_and(|tc| {
            !tc.links.is_empty() || !tc.helps.is_empty() || tc.on_hover_offset.is_some()
        }))
}

fn node_tree_plain(m: &Node) -> bool {
    m.above.is_none() && m.matched.is_none() && !m.vis_flags.raise()
        && m.scroll.is_none() && m.sticky.is_none() && m.growth.is_none() && m.looping.is_none()
        && !m.virtual_list() && !m.collapsing() && m.input.is_none() && !m.ime_cursor()
        && m.help.is_none() && m.material.is_none() && m.native_view.is_none()
        && !m.vis.has_surface() && m.elided.is_none()
}

fn node_vis_plain(m: &Node, allow_motion_snaps: bool) -> bool {
    !m.vis_flags.no_pixel_snap() && m.vis.effect.is_none() && m.vis.backdrop_blur == 0.0
        && m.vis.cutouts.is_empty() && m.vis.clip.is_none()
        && m.vis.clip_radius.is_none() && m.vis.clip_corners.is_none()
        && m.vis.opacity >= 1.0 && m.vis.layer_opacity >= 1.0 && m.vis.paint_alpha == 1.0
        && m.vis.group_opacity.is_none() && !m.group_fade() && m.vis.blend_mode().is_normal() && m.vis.layer_filter().is_linear() && !m.vis.layer_mips()
        && m.static_scale == 1.0 && !m.scale_track() && !m.vis.screen_box()
        && !m.vis.resolve_screen_units(crate::el::ScreenScale::NONE).any()
        && m.vis.cold.get().is_none_or(|vc| {
            vc.shader.is_none() && vc.mask.is_none() && vc.motion_blur.is_none() && vc.dot_cycle.is_none()
                && !vc.hairline && vc.growth_card.is_none() && !vc.no_offset_snap && vc.paint_contain.is_none()
                && (allow_motion_snaps || !vc.motion_snaps) && !vc.clip_in_scroll && !vc.clip_fade_while_moving
                && vc.slant == 0.0 && vc.affine.is_none() && vc.rotate_x == 0.0 && vc.rotate_y == 0.0
                && vc.transform_3d.is_none()
        })
}

fn text_is_static(m: &Node, check_nowrap: bool) -> bool {
    m.text_spec().is_none_or(|t| !t.selectable && !t.redacted && (!check_nowrap || t.positioned().is_none())
        && t.cold.get().is_none_or(|tc| tc.live.is_none() && tc.advance_in.is_none()
            && tc.links.is_empty() && tc.helps.is_empty() && (!check_nowrap || !tc.has_nowrap_line_layout())
            && !tc.pills.iter().any(|p| p.has_image() || p.bare.as_deref().is_some_and(|b| b.help.is_some()))))
}

#[inline] fn drawn_from_screen(screen_r: [f32; 4], s: f32) -> [f32; 4] {
    [screen_r[0] / s, screen_r[1] / s, (screen_r[2] - screen_r[0]) / s, (screen_r[3] - screen_r[1]) / s]
}

/// Upright zero-margin visibility check matching `build.rs:624-638` verbatim (`m = 2.0`).
#[inline] fn node_visible_in(
    m: &Node, geom: types::NodeGeom<'_>, screen_r: [f32; 4],
    vis_clip: [f32; 4], vis_vp: [f32; 4], s: f32,
) -> bool {
    let vis_r = expand_text_line_layout_x(m, geom.inset(m), screen_r, 1.0, s);
    vis_clip[2] > vis_clip[0] && vis_clip[3] > vis_clip[1]
        && vis_r[2] >= vis_vp[0] - 2.0 && vis_r[0] <= vis_vp[2] + 2.0
        && vis_r[3] >= vis_vp[1] - 2.0 && vis_r[1] <= vis_vp[3] + 2.0
}

fn offset_slot_source(rt: &RuntimeCore, v: usize, parent: usize) -> Option<OffsetSource> {
    let n = rt.tree.node(v);
    if !node_tree_plain(n) || n.vis.cold.get().is_some_and(|c| c.dot_cycle.is_some())
        || rt.scene.presented(n.id)?.phase != rune_motion::Phase::Present { return None; }
    let store = rt.scene.store();
    let has_active = store.active_len() > 0;
    if has_active && store.is_animating(n.id, rune_motion::prop::OFFSET) {
        if !n.live.is_empty() || store.active().filter(|&(id, _)| id == n.id).count() != 1 { return None; }
        let steps = rt.paint.inh_scratch[parent].snap_steps() || n.vis.cold.get().is_some_and(|c| c.motion_snaps);
        return steps.then_some(OffsetSource::Track);
    }
    if (has_active && store.is_node_animating(n.id)) || n.live.len() != 1 { return None; }
    let b = &n.live[0];
    if b.property != Property::Offset || !b.is_tween() || b.enter.is_some() || b.leave.is_some() || b.seen.is_none() { return None; }
    b.peek_read(&rt.frame.live_clock, rt.clock).1.then_some(OffsetSource::LiveTween)
}

fn stationary_clipped_ancestors(rt: &RuntimeCore, parent: usize) -> bool {
    let (store, mut saw_clip, mut cur) = (rt.scene.store(), false, Some(parent));
    let has_active = store.active_len() > 0;
    while let Some(p) = cur {
        let an = rt.tree.node(p);
        if an.looping.is_some() || an.growth.is_some() || an.sticky.is_some()
            || an.above.is_some() || an.vis_flags.raise() || rt.paint.is_lifted_anchor(p)
            || an.vis_flags.cache() || an.vis.effect.is_some() || an.vis.backdrop_blur > 0.0
            || !an.vis.cutouts.is_empty() || !an.vis.blend_mode().is_normal() || !an.vis.layer_filter().is_linear() || an.vis.layer_mips() || an.vis.layer_opacity < 1.0
            || an.vis.cold.get().is_some_and(|vc| vc.shader.is_some() || vc.mask.is_some() || vc.motion_blur.is_some())
            || (has_active && store.is_node_animating(an.id))
            || an.live.iter().any(|b| matches!(b.property, Property::Offset | Property::Scale | Property::Rotation
                | Property::RotateX | Property::RotateY | Property::Rect | Property::Width | Property::Height
                | Property::WidthFrac | Property::HeightFrac))
        { return false; }
        if an.scroll.is_some() && rt.scroll.scrolls.get(&an.id).is_some_and(|st| {
            !matches!(st.mode, scroll_mode::ScrollMode::Rest(_)) || !matches!(st.x.motion, XMotion::Rest)
                || st.slack.height() != 0.0 || st.coast_elastic != [false, false] || st.nudge.due().is_some()
        }) { return false; }
        if an.vis.clip.is_some() {
            if an.vis.clip != Some([0.0; 4]) || an.vis.clip_radius.is_some() || an.vis.clip_corners.is_some() { return false; }
            saw_clip = true;
        }
        cur = an.parent();
    }
    saw_clip
}

/// Whether `s` (ascending by `key`; duplicates permitted) contains a key in `[lo, hi)`.
#[inline] fn sorted_key_in_range<T>(s: &[T], lo: u32, hi: u32, key: impl Fn(&T) -> u32) -> bool {
    s.get(s.partition_point(|d| key(d) < lo)).is_some_and(|d| key(d) < hi)
}

fn range_conflicts(
    rt: &RuntimeCore, v: usize, end: usize, inst: &Range<usize>,
    recorded: &[OffsetTrackSlot], lists: &NodeLists, above_deps: &mut Option<Vec<usize>>,
) -> bool {
    let hit = |s: &[usize]| sorted_has_in_range(s, v, end);
    if rt.tree.has_above && hit(above_deps.get_or_insert_with(|| { let mut d = rt.collect_above_dep_targets(); rune_core::sort::sort_usize(&mut d); d.dedup(); d })) { return true; }
    if hit(&lists.on_visible) || hit(&lists.on_drawn_layout) || hit(&lists.on_screen_layout)
        || hit(&lists.on_layout) || hit(&lists.on_visible_rows) || hit(&lists.drawn_rect) || hit(&lists.reveal_caret) { return true; }
    let (c, p, is, ie) = (&rt.paint.keep.or_init().cycles, &rt.paint, inst.start as u32, inst.end as u32);
    let (ov, pt) = (|a: usize, b: usize| a < end && v < b, |i: usize| i >= v && i < end);
    recorded.iter().any(|s| ov(s.node, s.end)) || c.scrolls.iter().any(|s| s.inst.start < inst.end && inst.start < s.inst.end)
        || c.track_slots.iter().any(|s| ov(s.node, s.end)) || c.fill_slots.iter().any(|s| pt(s.node))
        || c.slides.iter().any(|s| ov(s.window, s.end)) || c.slots.iter().any(|s| pt(s.node))
        || c.sequences.iter().any(|s| ov(s.node, s.end)) || c.dot_cycles.iter().any(|s| ov(s.node, s.end))
        || c.rotations.iter().any(|r| pt(r.node)) || c.icons.iter().any(|ic| ic.at >= inst.start && ic.at < inst.end) || c.caret_pulse.as_ref().is_some_and(|cp| pt(cp.node))
        || sorted_key_in_range(&p.element_shaders, is, ie, |d| d.layer_instance) || sorted_key_in_range(&p.layer_masks, is, ie, |d| d.layer_instance)
        || sorted_key_in_range(&p.layer_motion_blurs, is, ie, |d| d.layer_instance) || sorted_key_in_range(&p.layer_scroll_fade_blurs, is, ie, |d| d.layer_instance)
        || sorted_key_in_range(&p.layer_drop_shadows, is, ie, |d| d.layer_instance) || sorted_key_in_range(&p.backdrop_filters, is, ie, |d| d.instance)
        || sorted_key_in_range(&p.effect_backdrops, is, ie, |d| d.at) || sorted_has_in_range(&p.selection_rect_indices, inst.start, inst.end)
}

fn check_node_pose(rt: &RuntimeCore, ctx: &RecordCtx, j: usize, snap_boxes: &mut Vec<[f32; 4]>) -> Option<()> {
    let (m, store) = (rt.tree.node(j), rt.scene.store());
    if !node_tree_plain(m) || !node_vis_plain(m, ctx.source == OffsetSource::Track)
        || rt.paint.is_lifted_anchor(j) || rt.subtree_exiting(j) || rt.motion.reveal_fading(m.id)
        || rt.paint.row_dy_at(j) != 0.0 || rt.paint.row_h_at(j) >= 0.0 || rt.paint.row_mask_at(j) >= 0.0
        || rt.paint.pixel_snap.or_init().node_gliding(m.id)
        || (ctx.source == OffsetSource::LiveTween && rt.scene.rest(m.id).is_some()) { return None; }
    if j != ctx.v && (!m.live.is_empty() || (store.active_len() > 0 && store.is_node_animating(m.id))
        || rt.scene.get(m.id, rune_motion::prop::OFFSET).is_some_and(|o| o != rune_motion::Vec2::ZERO)) { return None; }
    let p = rt.scene.presented(m.id)?;
    if p.phase != rune_motion::Phase::Present || p.blur != 0.0 || !p.mask.is_none()
        || p.transform.rotate != 0.0 || (p.transform.scale.x - 1.0).abs() > 1e-5
        || (p.transform.scale.y - 1.0).abs() > 1e-5 || p.opacity < 1.0
        || has_presented_3d(&rt.scene, m) || presented_press_scale_xy(&rt.scene, m, rt.tree.geom(&rt.commit.layout).target(&rt.tree.nodes, j)).is_some()
        || pose::size_frac(&rt.scene, m) != [None, None] { return None; }
    let h = rt.paint.inh_scratch[j];
    if h.snap_off() || h.dx != ctx.pinh.dx || h.dy != ctx.pinh.dy || h.rigid != ctx.pinh.rigid { return None; }
    let (ex, x64, y64) = (rt.scene.exact_rect(m.id)?, rt.scene.exact_x_f64(m.id)?, rt.scene.exact_y_f64(m.id)?);
    let (s, dx, dy) = (ctx.s, ctx.pinh.dx, ctx.pinh.dy);
    let (bx, by) = ((x64 - f64::from(ctx.painted_off[0])) + f64::from(dx), (y64 - f64::from(ctx.painted_off[1])) + f64::from(dy));
    let base = [(bx * f64::from(s)) as f32, (by * f64::from(s)) as f32, ((bx + f64::from(ex.w)) * f64::from(s)) as f32, ((by + f64::from(ex.h)) * f64::from(s)) as f32];
    if base.iter().any(|&e| !e.is_finite() || e.abs() >= ctx.max_mag || edge_near_snap_tie(e)) { return None; }
    if ctx.source == OffsetSource::Track && base.iter().any(|&e| (e - e.round()).abs() > 1e-4) { return None; }
    if let Some(sp) = ctx.parent_snap_rest {
        if ex.w * s <= 1.5 || ex.h * s <= 1.5 { return None; }
        let b = [
            pixel_snap::quantize_px((ex.x + dx) * s + ctx.off_d_painted[0]) - ctx.rigid_px[0],
            pixel_snap::quantize_px((ex.y + dy) * s + ctx.off_d_painted[1]) - ctx.rigid_px[1],
            pixel_snap::quantize_px((ex.x + ex.w + dx) * s + ctx.off_d_painted[0]) - ctx.rigid_px[0],
            pixel_snap::quantize_px((ex.y + ex.h + dy) * s + ctx.off_d_painted[1]) - ctx.rigid_px[1],
        ];
        if !centred_matches_plain(sp, 0, b[0], b[2]) || !centred_matches_plain(sp, 1, b[1], b[3]) { return None; }
        snap_boxes.push(b);
    }
    let (_, screen_r) = offscreen_node_rect_px(&p, m, rt.geom(), dx, dy, -1.0, s);
    (drawn_from_screen(screen_r, s).map(f32::to_bits) == rt.paint.drawn[j].map(f32::to_bits)).then_some(())
}

fn classify_cached(rt: &RuntimeCore, ctx: &RecordCtx, inst_range: &Range<usize>, snap_boxes: &mut Vec<[f32; 4]>) -> Option<OffsetKind> {
    let k = rt.paint.keep.or_init();
    let vrec = k.recs[ctx.v];
    if [vrec.hits(&k.rec_extras), vrec.wheel(&k.rec_extras), vrec.overlay(&k.rec_extras),
        vrec.help(&k.rec_extras), vrec.drop_hits(&k.rec_extras)].iter().any(|r| r[0] != r[1]) { return None; }
    let (mut caches, mut desc_ranges, mut vis_nodes, mut j) = (Vec::new(), Vec::new(), Vec::new(), ctx.v);
    while j < ctx.end {
        check_node_pose(rt, ctx, j, snap_boxes)?;
        let (m, mrec) = (rt.tree.node(j), k.recs[j]);
        let mend = mrec.end as usize;
        if mrec.id != m.id || mrec.capture_slot() != 0 || mend <= j || mend > ctx.end
            || !rt.paint.seen.get(j).copied().unwrap_or(false) { return None; }
        let d = rt.paint.drawn[j];
        let dpx = [d[0] * ctx.s, d[1] * ctx.s, (d[0] + d[2]) * ctx.s, (d[1] + d[3]) * ctx.s];
        if !overlaps_padded(dpx, ctx.vis_vp, SAFE_PAD) { return None; }
        if m.vis_flags.cache() {
            let [ms, me] = mrec.inst(&k.rec_extras);
            if me != ms + 2 || (ms as usize) < inst_range.start || (me as usize) > inst_range.end
                || !m.vis.shadows.is_empty()
                || rt.paint.cache_live_scratch.get(j).copied().unwrap_or(true)
                || rt.paint.cache_check_scratch.get(j).copied().unwrap_or(true) { return None; }
            let entry = rt.paint.node_caches.get().and_then(|map| map.get(&m.id))?;
            if entry.awaiting_elision || !matches!(entry.phase, RasterPhase::Raster { .. })
                || !matches!(entry.scale, ScaleSettle::Still(sc) if (sc - ctx.s).abs() <= 1e-4)
                || entry.commit_gen != rt.commit.commit_gen()
                || (entry.raster_scale - ctx.s).abs() > 1e-4 || (entry.env_scale - ctx.s).abs() > 1e-4
                || entry.has_screen_units || !entry.materials.is_empty()
                || rt.text.atlas.resident_caches.get(&m.id.0) != Some(&entry.signature)
                || rt.text.atlas.resident_cache_tiles.contains_key(&m.id.0) { return None; }
            let (mk, cl) = (&rt.instances[ms as usize], &rt.instances[ms as usize + 1]);
            if mk.kind() != Some(Kind::Layer) || cl.kind() != Some(Kind::LayerEnd) || mk.params[3] != 1.0
                || layer_blur::sigma(mk.params[2]) != 0.0 || mk.fill[3] < 1.0
                || mk.layer_blend() != Blend::SourceOver || !mk.layer_blend_mode().is_normal() || !mk.layer_filter().is_linear() || mk.layer_mips()
                || mk.layer_transform().is_some() || mk.layer_fade_stops().is_some() || mk.fade != [0; 4]
                || mk.clip.map(f32::to_bits) != ctx.pinh_paint_clip.map(f32::to_bits)
                || unpack_u64_f32(mk.radii) != m.id.0 || unpack_u64_f32(mk.uv) != entry.signature { return None; }
            let mr = mk.rect;
            let me_px = [mr[0], mr[1], mr[0] + mr[2], mr[1] + mr[3]];
            if !mr.iter().all(|x| x.is_finite()) || !me_px[2].is_finite() || !me_px[3].is_finite()
                || !(mr[2] > 0.0 && mr[3] > 0.0) || mr[2] > MAX_CACHE_DIM as f32 || mr[3] > MAX_CACHE_DIM as f32
                || !overlaps_padded(me_px, ctx.vis_vp, SAFE_PAD) { return None; }
            let (store, has_ver) = (rt.scene.store(), rt.tree.has_versioned_shapes());
            let has_active = store.active_len() > 0;
            for c_idx in j + 1..mend {
                let (cm, ch) = (rt.tree.node(c_idx), rt.paint.inh_scratch[c_idx]);
                if cm.hidden() || ch.anchor_hidden() {
                    if rt.paint.drawn[c_idx] != [0.0; 4] || rt.paint.seen.get(c_idx).copied().unwrap_or(false) { return None; }
                    continue;
                }
                if !node_tree_plain(cm) || !cm.live.is_empty() || cm.vis_flags.cache() || cm.vis_flags.no_pixel_snap()
                    || rt.paint.is_lifted_anchor(c_idx) || rt.subtree_exiting(c_idx) || rt.motion.reveal_fading(cm.id)
                    || (has_active && store.is_node_animating(cm.id)) || !text_is_static(cm, false)
                    || cm.text_spec().is_some_and(|t| t.paint_bleed_pt() != 0.0)
                    || node_pointer_interactive(cm) || cm.handlers.get().is_some()
                    || cm.is_portal_surface() || cm.role() == "textbox" || rt.is_line_widget_child(c_idx)
                    || cm.vis.pixels.is_some() || cm.vis.web_image.is_some() || cm.vis.effect.is_some()
                    || cm.vis.backdrop_blur != 0.0 || !cm.vis.shadows.is_empty() || cm.vis.outline.is_some()
                    || cm.vis.clip.is_some() || cm.vis.clip_radius.is_some() || cm.vis.clip_corners.is_some()
                    || !cm.vis.cutouts.is_empty() || cm.static_scale != 1.0 || cm.scale_track()
                    || cm.vis.screen_box() || cm.vis.resolve_screen_units(crate::el::ScreenScale::NONE).any()
                    || cm.vis.cold.get().is_some_and(|vc| vc.dot_cycle.is_some() || vc.shader.is_some()
                        || vc.mask.is_some() || vc.motion_blur.is_some() || vc.hairline || vc.growth_card.is_some()
                        || vc.slant != 0.0 || vc.affine.is_some() || vc.rotate_x != 0.0 || vc.rotate_y != 0.0
                        || vc.transform_3d.is_some()
                        || (has_ver && vc.shape_builder.as_ref().is_some_and(|sb| sb.is_versioned())))
                    || rt.paint.row_dy_at(c_idx) != 0.0 || rt.paint.row_h_at(c_idx) >= 0.0 || rt.paint.row_mask_at(c_idx) >= 0.0
                    || ch.snap_off() || ch.dx != ctx.pinh.dx || ch.dy != ctx.pinh.dy || ch.rigid != ctx.pinh.rigid
                { return None; }
                let cp = rt.scene.presented(cm.id)?;
                if cp.phase != rune_motion::Phase::Present || cp.blur != 0.0 || !cp.mask.is_none()
                    || cp.transform.rotate != 0.0 || (cp.transform.scale.x - 1.0).abs() > 1e-5
                    || (cp.transform.scale.y - 1.0).abs() > 1e-5
                    || has_presented_3d(&rt.scene, cm) || presented_press_scale_xy(&rt.scene, cm, rt.tree.geom(&rt.commit.layout).target(&rt.tree.nodes, c_idx)).is_some()
                    || pose::size_frac(&rt.scene, cm) != [None, None] { return None; }
                let (pc0, pc1) = rt.paint.inh_clips_of(&rt.paint.inh_scratch[cm.parent()?]);
                if intersect(pc0, pc1).map(f32::to_bits) != ctx.cache_vis_clip.map(f32::to_bits) { return None; }
                let (_, screen_r) = offscreen_node_rect_px(&cp, cm, rt.geom(), ctx.pinh.dx, ctx.pinh.dy, -1.0, ctx.s);
                if drawn_from_screen(screen_r, ctx.s).map(f32::to_bits) != rt.paint.drawn[c_idx].map(f32::to_bits)
                    || node_visible_in(cm, rt.geom(), screen_r, ctx.cache_vis_clip, ctx.vis_vp, ctx.s)
                        != rt.paint.seen.get(c_idx).copied().unwrap_or(false) { return None; }
            }
            caches.push((m.id, entry.signature, me_px));
            if j + 1 < mend { desc_ranges.push(j + 1..mend); }
            vis_nodes.push(dpx);
            j = mend;
        } else {
            let own = if j + 1 < mend { mrec.inst_start != k.recs[j + 1].inst_start } else { mrec.inst_end(&k.rec_extras) > mrec.inst_start };
            if own || !m.vis.shadows.is_empty() || m.vis.outline.is_some() || m.vis.has_shape()
                || m.text().is_some() || m.vis.icon.is_some() || m.vis.pixels.is_some()
                || m.vis.pixels_wrap.is_some() || m.vis.web_image.is_some() || m.vis.grid.is_some() { return None; }
            vis_nodes.push(dpx);
            j += 1;
        }
    }
    (!caches.is_empty() && inst_range.len() == caches.len() * 2)
        .then_some(OffsetKind::Cached { caches, desc_ranges, vis_nodes, vis_clip: ctx.cache_vis_clip })
}

fn classify_rigid(rt: &RuntimeCore, ctx: &RecordCtx, inst_range: &Range<usize>, snap_boxes: &mut Vec<[f32; 4]>) -> Option<OffsetKind> {
    let k = rt.paint.keep.or_init();
    let (mut vis_bounds, mut has_pi, mut has_text) = ([f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY], false, false);
    for j in ctx.v..ctx.end {
        check_node_pose(rt, ctx, j, snap_boxes)?;
        let (m, rec, sr) = (rt.tree.node(j), k.recs[j], k.shift[j]);
        let keep_ok = if j == ctx.v && ctx.source == OffsetSource::LiveTween {
            // `keep_scan::static_ok` always excludes `!n.live.is_empty()`, so validate the
            // moving root's own keep invariants directly (matching `content/live_fill.rs`).
            let flags = k.scan_flags.get(j).copied().unwrap_or(0);
            static_ok_ignoring_live(m) && dynamic_ok(rt, j, flags) && (flags & SCAN_DYNAMIC_EXCL) == 0 && !rt.subtree_exiting(j)
                && !rec.has_marker() && rec.layout_vis()
                && (m.vis.icon.is_none() || !rt.text.has_animated_icons())
                && ((m.text().is_none() && m.vis.icon.is_none()) || rt.text.atlas.missed() == 0)
        } else { rec.keep() };
        if rec.id != m.id || rec.capture_slot() != 0 || !keep_ok
            || !rt.paint.seen.get(j).copied().unwrap_or(false)
            || (sr.flags & SHIFT_VIS) == 0 || (sr.flags & DISALLOWED_RIGID) != 0 || sr.contain != 0
            || m.vis.tracks_hover_paint() || m.vis_flags.hover_group()
            || m.vis.web_image.is_some() || m.vis.grid.is_some() || m.vis.pixels.is_some() || m.vis.pixels_wrap.is_some()
            || rt.motion.has_retreating_shadows(m.id) || !text_is_static(m, true)
            || m.handlers.get().is_some_and(|h| h.drawn_rect.is_some() || h.reveal_caret.is_some()) { return None; }
        has_text |= m.text().is_some() || (sr.flags & HAS_ATLAS_GLYPH) != 0;
        has_pi |= node_pointer_interactive(m);
        let d = rt.paint.drawn[j];
        let b = if j + 1 < rec.end as usize && m.text().is_none() {
            [d[0] * ctx.s - 2.0, d[1] * ctx.s - 2.0, (d[0] + d[2]) * ctx.s + 2.0, (d[1] + d[3]) * ctx.s + 2.0]
        } else { sr.bounds };
        vis_bounds = shift::union_bounds(vis_bounds, b);
    }
    if has_text && !is_pow2_scale(ctx.s) { return None; }
    let root_own_end = if ctx.v + 1 < ctx.end { k.recs[ctx.v + 1].inst_start as usize } else { inst_range.end };
    for (off, q) in rt.instances[inst_range.clone()].iter().enumerate() {
        if !translatable_kind(q)
            || (ctx.source == OffsetSource::LiveTween && inst_range.start + off < root_own_end && q.kind() == Some(Kind::Image))
            || (q.kind() == Some(Kind::Glyph) && q.radii[3] > 0.0)
            || q.fade != [0; 4] || q.clip.map(f32::to_bits) != ctx.pinh_paint_clip.map(f32::to_bits) { return None; }
        vis_bounds = shift::union_bounds(vis_bounds, shift::reach(q));
    }
    if !vis_bounds.iter().all(|x| x.is_finite()) { return None; }
    let vrec = k.recs[ctx.v];
    let help = vrec.help(&k.rec_extras);
    if help[0] != help[1] { return None; }
    let to_r = |sp: [u32; 2], len: usize| (sp[0] <= sp[1] && sp[1] as usize <= len).then_some(sp[0] as usize..sp[1] as usize);
    let ranges = [
        to_r(vrec.hits(&k.rec_extras), rt.hit.hits.len())?,
        to_r(vrec.wheel(&k.rec_extras), rt.hit.wheel_hits.len())?,
        to_r(vrec.overlay(&k.rec_extras), rt.hit.overlay_hits.len())?,
        to_r(vrec.drop_hits(&k.rec_extras), rt.hit.drop_hits.len())?,
    ];
    let has_hits = ranges.iter().any(|r| !r.is_empty());
    let mut overlay_nodes = Vec::new();
    if has_hits {
        if rt.tree.has_hover_scale || rt.tree.has_group_scale { return None; }
        for j in ctx.v..ctx.end {
            let m = rt.tree.node(j);
            if m.text().is_some() || rt.is_line_widget_child(j)
                || m.handlers.get().is_some_and(|h| h.press_offset.is_some())
                || m.has_press_scale() || m.vis.tracks_press()
                || m.inert() || m.is_portal_surface() || m.role() == "textbox" { return None; }
            if m.vis_flags.hit() {
                let ex = rt.scene.exact_rect(m.id)?;
                if ex.w * ctx.s <= 1.0 || ex.h * ctx.s <= 1.0 { return None; }
                overlay_nodes.push(m.id);
            }
        }
        let [h, w, o, dr] = &ranges;
        if overlay_nodes.len() != o.len() { return None; }
        let check = |id: NodeId, rect: [f32; 4], for_hit: bool| {
            rt.tree.node_index.get(&id).is_some_and(|&idx| idx >= ctx.v && idx < ctx.end)
                && node_hit_xy_bounds(&rt.tree, rt.geom(), &rt.paint, &rt.scene, id, ctx.v, ctx.pinh_clip, ctx.s, for_hit)
                    .is_some_and(|b| b.map(f32::to_bits) == rect.map(f32::to_bits))
        };
        if !rt.hit.hits[h.clone()].iter().all(|&(id, r)| check(id, r, true))
            || !rt.hit.wheel_hits[w.clone()].iter().all(|&(id, r)| check(id, r, false))
            || !rt.hit.drop_hits[dr.clone()].iter().all(|&(id, r, _)| check(id, r, false))
            || !overlay_nodes.iter().zip(&rt.hit.overlay_hits[o.clone()]).all(|(&id, &r)| r[2] > r[0] && r[3] > r[1] && check(id, r, true))
        { return None; }
    }
    Some(OffsetKind::Rigid { safe: ctx.vis_vp, vis_bounds, has_pointer_interactive: has_pi, has_hits, ranges, overlay_nodes })
}

impl PaintCycleOffsetCoreExt for RuntimeCore {
    #[inline] fn has_live_offset_slots(&self) -> bool {
        self.paint.keep.or_init().cycles.offsets.iter().any(|s| s.source == OffsetSource::LiveTween)
    }

    fn record_offset_slots(&mut self, vp: [f32; 4]) {
        let s = self.env.scale;
        if !self.paint.keep.or_init().recording || self.paint.is_snapshot() || self.reduced_motion
            || !self.motion.flying.is_empty() || !self.scene.exiting().is_empty() || !(s > 0.0 && s.is_finite()) { return; }
        let has_active_tracks = self.scene.store().active_len() > 0;
        if has_active_tracks { super::fill::record_slots(self); }
        let lists = self.node_lists();
        if lists.live.is_empty() && !has_active_tracks { return; }
        let mut candidates = Vec::new();
        for &i in &lists.live {
            if self.tree.get_node(i).is_some_and(|n| n.live.iter().any(|b| b.property == Property::Offset && b.is_tween() && b.enter.is_none() && b.leave.is_none())) { candidates.push(i); }
        }
        if has_active_tracks {
            let live_len = candidates.len();
            for (nid, pid) in self.scene.store().active() {
                if pid == rune_motion::prop::OFFSET.id && let Some(&i) = self.tree.node_index.get(&nid) { candidates.push(i); }
            }
            if candidates.len() > live_len && candidates.len() > 1 { rune_core::sort::sort_usize(&mut candidates); candidates.dedup(); }
        }
        if candidates.is_empty() { return; }
        let mut recorded = std::mem::take(&mut self.paint.keep.or_insert().cycles.offsets);
        recorded.clear();
        let (k, store, pow2) = (self.paint.keep.or_init(), self.scene.store(), is_pow2_scale(s));
        let max_mag = if pow2 { 65_536.0 } else { 8_192.0 };
        let mut above_deps: Option<Vec<usize>> = None;
        for v in candidates {
            if v >= k.recs.len() || v >= self.tree.nodes.len() { continue; }
            let vn = self.tree.node(v);
            let Some(parent) = vn.parent() else { continue };
            let Some(source) = offset_slot_source(self, v, parent) else { continue };
            let vrec = k.recs[v];
            let end = vrec.end as usize;
            if vrec.id != vn.id || vrec.capture_slot() != 0 || end <= v || end > self.tree.nodes.len()
                || end != subtree_end(&self.tree.nodes, v) || !self.paint.seen.get(v).copied().unwrap_or(false) { continue; }
            let [is, ie] = vrec.inst(&k.rec_extras);
            let inst = is as usize..ie as usize;
            // Skip spatial-tagged subtrees: `vis_vp` and `seen` checks below use window space.
            if inst.is_empty() || inst.end > self.instances.len() || (self.paint.spatial.is_active_entries() && (self.paint.spatial.cur_sid_of(v) != 0 || self.instances[inst.clone()].iter().any(|q| q.spatial_id() != 0))) || !stationary_clipped_ancestors(self, parent)
                || range_conflicts(self, v, end, &inst, &recorded, &lists, &mut above_deps) { continue; }
            let pinh = self.paint.inh_scratch[parent];
            let (pinh_clip, pinh_paint_clip) = self.paint.inh_clips_of(&pinh);
            let (pcold, pmod) = (self.paint.inh_cold_of(&pinh), self.paint.inh_mod_of(&pinh));
            if pinh.in_cache() || pinh.skip_paint() || pinh.anchor_hidden() || pinh.snap_off()
                || pinh.held_moving() || pinh.scale_tracked() || pinh.scale_motion != ScaleMotion::Still
                || pinh.clip_id == inh::CLIP_OVERFLOW || pmod.scale != 1.0 || pmod.turn != 0
                || pmod.paint_opacity < 1.0 || pinh.opacity < 1.0 || pcold.anchor != pcold.anchor_to
                || pcold.rounded.is_some() || pcold.blur != 0.0 || pcold.fade != [0.0; 4] || pcold.paint_fade != [0.0; 4]
                || pcold.snap_layer != 0 || pcold.snap_offset != [0.0; 2] || pcold.cover != [0.0; 2] || pcold.press_off_by != [0.0; 2]
                || pcold.scroll_dy_err != 0.0 || pcold.scroll_rigid_err != 0.0 || pcold.snap_phase_err != 0.0
                || pcold.rigid_corr != [0.0; 2] || pcold.rigid_gliding != [false; 2] || pcold.growth_bottom.is_some()
                || pcold.snap_parent.is_some_and(|p| p.left_moving()) || pcold.screen_units != crate::el::ScreenScale::NONE
                || self.paint.self_origin_delta.get(parent).is_some_and(|&x| x != ([0.0; 2], [0.0; 2]))
                || self.paint.offset_snap_now.get(parent).is_some_and(Option::is_some)
                || !pinh_clip.iter().chain(&pinh_paint_clip).all(|e| e.is_finite())
                || pinh_clip[2] <= pinh_clip[0] || pinh_clip[3] <= pinh_clip[1]
                || pinh_paint_clip[2] <= pinh_paint_clip[0] || pinh_paint_clip[3] <= pinh_paint_clip[1]
                || !pinh_paint_clip.iter().any(|e| e.abs() < OPEN_EDGE) { continue; }
            let cache_vis_clip = intersect(pinh_clip, pinh_paint_clip);
            let vis_vp = intersect(cache_vis_clip, vp);
            if vis_vp[2] <= vis_vp[0] + SAFE_PAD * 2.0 || vis_vp[3] <= vis_vp[1] + SAFE_PAD * 2.0 { continue; }
            let off_now = self.scene.get(vn.id, rune_motion::prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
            if !off_now.x.is_finite() || !off_now.y.is_finite() || (off_now.x * s).abs() >= max_mag || (off_now.y * s).abs() >= max_mag { continue; }
            let rigid_px = [pixel_snap::quantize_px(pinh.rigid[0] * s), pixel_snap::quantize_px(pinh.rigid[1] * s + pcold.snap_phase)];
            let painted_off = [off_now.x, off_now.y];
            let (painted_snap, off_d_painted) = match source {
                OffsetSource::LiveTween => (
                    [snap_offset_px(off_now.x, s), snap_offset_px(off_now.y, s)],
                    [pixel_snap::offset_delta_px(off_now.x, s), pixel_snap::offset_delta_px(off_now.y, s)],
                ),
                OffsetSource::Track => {
                    if track_near_snap_tie(off_now.x * s, pow2) || track_near_snap_tie(off_now.y * s, pow2)
                        || rigid_px[0] != rigid_px[0].trunc() || rigid_px[1] != rigid_px[1].trunc()
                    { continue; }
                    let target = store.target(vn.id, rune_motion::prop::OFFSET).unwrap_or(off_now);
                    if pixel_snap::offset_delta_px(target.x, s) != 0.0 || pixel_snap::offset_delta_px(target.y, s) != 0.0 { continue; }
                    // `apply_offset_snap_cold` supplies `offset_delta_px(target, s) == 0.0` while
                    // `prop::OFFSET` animates, so `build()` snaps via `round(quantize_px(off * s))`.
                    ([pixel_snap::round(pixel_snap::quantize_px(off_now.x * s)), pixel_snap::round(pixel_snap::quantize_px(off_now.y * s))], [0.0, 0.0])
                }
            };
            let parent_snap_rest = pcold.snap_parent.map(|p| p.rest);
            let ctx = RecordCtx { v, end, source, pinh, pinh_clip, pinh_paint_clip, cache_vis_clip, vis_vp, painted_off, off_d_painted, rigid_px, parent_snap_rest, max_mag, s };
            let mut snap_boxes = Vec::new();
            let has_cache = self.tree.nodes[v..end].iter().any(|m| m.vis_flags.cache());
            let Some(kind) = (if has_cache { classify_cached(self, &ctx, &inst, &mut snap_boxes) }
                else { classify_rigid(self, &ctx, &inst, &mut snap_boxes) }) else { continue };
            let check_inst = self.instances[inst.clone()].iter().enumerate()
                .find(|(_, q)| q.kind() != Some(Kind::LayerEnd)).map(|(off, q)| (inst.start + off, q.params[1], q.rect));
            let has_rewind_target = self.tree.nodes[v..end].iter().any(|m| m.key.is_some() || m.trace_name.is_some());
            // `Cached` can toggle `paint.seen` on `desc_ranges`, which slot-delta recording cannot emit.
            let rewind_exact = !has_rewind_target || match &kind {
                OffsetKind::Rigid { .. } => true,
                OffsetKind::Cached { desc_ranges, .. } => desc_ranges.iter().all(|r| {
                    self.tree.nodes[r.clone()].iter().all(|m| m.key.is_none() && m.trace_name.is_none())
                }),
            };
            recorded.push(OffsetTrackSlot {
                node: v, node_id: vn.id, end, source, inst, outer_hit_clip: pinh_clip, outer_paint_clip: pinh_paint_clip, vis_vp,
                parent_dxy: [pinh.dx, pinh.dy], parent_snap_rest, snap_boxes, in_scroll: pcold.in_scroll,
                s, painted_off, applied_off: painted_off, painted_snap, applied_snap: painted_snap, check_inst, kind,
                has_rewind_target, rewind_exact, invalidated_keep: false,
            });
        }
        self.paint.keep.or_insert().cycles.offsets = recorded;
    }

    fn plan_offset_step(&self, idx: usize, next_off: [f32; 2]) -> Option<OffsetStep> {
        if self.paint.has_busy_retained_layers()
            || self.paint.keep.or_init().cycles.retained_conflict
        { return None; }
        let sl = self.paint.keep.or_init().cycles.offsets.get(idx)?;
        if !sl.rewind_exact && self.motion.rewind_recording() { return None; }
        if sl.in_scroll && (self.motion.anim_sources() & AnimSource::SCROLL) != 0 { return None; }
        let s = sl.s;
        if s.to_bits() != self.env.scale.to_bits() || !next_off[0].is_finite() || !next_off[1].is_finite() { return None; }
        let pow2 = is_pow2_scale(s);
        let max_mag = if pow2 { 65_536.0 } else { 8_192.0 };
        if (next_off[0] * s).abs() >= max_mag || (next_off[1] * s).abs() >= max_mag { return None; }
        let next_snap = match sl.source {
            OffsetSource::LiveTween => [snap_offset_px(next_off[0], s), snap_offset_px(next_off[1], s)],
            OffsetSource::Track => {
                if track_near_snap_tie(next_off[0] * s, pow2) || track_near_snap_tie(next_off[1] * s, pow2) { return None; }
                [pixel_snap::round(pixel_snap::quantize_px(next_off[0] * s)), pixel_snap::round(pixel_snap::quantize_px(next_off[1] * s))]
            }
        };
        let (step_x, step_y) = (next_snap[0] - sl.applied_snap[0], next_snap[1] - sl.applied_snap[1]);
        let (tsx, tsy) = (next_snap[0] - sl.painted_snap[0], next_snap[1] - sl.painted_snap[1]);
        let (total_ddx, total_ddy) = (next_off[0] - sl.painted_off[0], next_off[1] - sl.painted_off[1]);
        let (tdpx, tdpy) = (total_ddx * s, total_ddy * s);
        if !step_x.is_finite() || !step_y.is_finite() || !total_ddx.is_finite() || !total_ddy.is_finite()
            || step_x != step_x.trunc() || step_y != step_y.trunc() { return None; }
        if let Some(sp) = sl.parent_snap_rest && sl.snap_boxes.iter().any(|b| {
            !centred_matches_plain(sp, 0, b[0] + tsx, b[2] + tsx) || !centred_matches_plain(sp, 1, b[1] + tsy, b[3] + tsy)
        }) { return None; }
        match &sl.kind {
            OffsetKind::Cached { caches, vis_nodes, .. } => {
                let atlas = &self.text.atlas;
                if caches.iter().any(|&(id, sig, e)| atlas.resident_caches.get(&id.0) != Some(&sig)
                    || atlas.resident_cache_tiles.contains_key(&id.0) || !overlaps_padded(shift_rect(e, tsx, tsy), sl.vis_vp, SAFE_PAD)) { return None; }
                let (lo_x, hi_x, lo_y, hi_y) = (tdpx.min(tsx), tdpx.max(tsx), tdpy.min(tsy), tdpy.max(tsy));
                if vis_nodes.iter().any(|e| e[2] + lo_x <= sl.vis_vp[0] + SAFE_PAD || e[0] + hi_x >= sl.vis_vp[2] - SAFE_PAD
                    || e[3] + lo_y <= sl.vis_vp[1] + SAFE_PAD || e[1] + hi_y >= sl.vis_vp[3] - SAFE_PAD) { return None; }
            }
            OffsetKind::Rigid { safe, vis_bounds, has_pointer_interactive, has_hits, .. } => {
                if (*has_pointer_interactive || *has_hits)
                    && (self.pointer.captured() || self.pointer.pos.is_some_and(|(x, y)| {
                        let (px, py, pad) = (x * s, y * s, s.max(1.0));
                        let (cdx, cdy) = ((sl.applied_off[0] - sl.painted_off[0]) * s, (sl.applied_off[1] - sl.painted_off[1]) * s);
                        let (csx, csy) = (sl.applied_snap[0] - sl.painted_snap[0], sl.applied_snap[1] - sl.painted_snap[1]);
                        let (min_x, max_x) = (0.0_f32.min(cdx).min(csx).min(tdpx).min(tsx), 0.0_f32.max(cdx).max(csx).max(tdpx).max(tsx));
                        let (min_y, max_y) = (0.0_f32.min(cdy).min(csy).min(tdpy).min(tsy), 0.0_f32.max(cdy).max(csy).max(tdpy).max(tsy));
                        !px.is_finite() || !py.is_finite()
                            || (px >= vis_bounds[0] + min_x - pad && px <= vis_bounds[2] + max_x + pad
                                && py >= vis_bounds[1] + min_y - pad && py <= vis_bounds[3] + max_y + pad)
                    }))
                { return None; }
                let axis_ok = |a: usize, d_pt: f32, d_px: f32, d_sn: f32| (d_pt == 0.0 && d_sn == 0.0)
                    || (sign_safe(vis_bounds[a], vis_bounds[a + 2], d_px)
                        && vis_bounds[a] >= safe[a] + SAFE_PAD && vis_bounds[a + 2] <= safe[a + 2] - SAFE_PAD
                        && vis_bounds[a] + d_px.min(d_sn) >= safe[a] + SAFE_PAD
                        && vis_bounds[a + 2] + d_px.max(d_sn) <= safe[a + 2] - SAFE_PAD);
                if !axis_ok(0, total_ddx, tdpx, tsx) || !axis_ok(1, total_ddy, tdpy, tsy) { return None; }
            }
        }
        Some(OffsetStep { slot_idx: idx, next_off, next_snap, step_x, step_y })
    }

    fn predict_offset_steps(&self, plan: &OffsetPlan, predicted: &mut [Instance]) {
        let slots = &self.paint.keep.or_init().cycles.offsets;
        for step in plan.track_updates.iter().chain(&plan.live_updates) {
            if step.step_x != 0.0 || step.step_y != 0.0 {
                let sl = &slots[step.slot_idx];
                shift::layers::translate_subtree_instances(&mut predicted[sl.inst.clone()], sl.outer_paint_clip, false, step.step_x, step.step_y);
            }
        }
    }

    fn apply_single_offset_slot(&mut self, step: OffsetStep, patched: &mut Vec<u32>) {
        let (node, end, inst, outer_hit_clip, outer_paint_clip, vis_vp, s, parent_dxy, mut mutated, already_inval, hit_info, cache_vis) = {
            let sl = &mut self.paint.keep.or_insert().cycles.offsets[step.slot_idx];
            let off_changed = sl.applied_off.map(f32::to_bits) != step.next_off.map(f32::to_bits);
            sl.applied_off = step.next_off;
            sl.applied_snap = step.next_snap;
            if let Some((_, _, r)) = &mut sl.check_inst { r[0] += step.step_x; r[1] += step.step_y; }
            let (hi, cv) = match &mut sl.kind {
                OffsetKind::Cached { desc_ranges, vis_clip, .. } => (None, Some((*vis_clip, std::mem::take(desc_ranges)))),
                OffsetKind::Rigid { has_hits, ranges, overlay_nodes, .. } => ((*has_hits).then(|| (ranges.clone(), std::mem::take(overlay_nodes))), None),
            };
            (sl.node, sl.end, sl.inst.clone(), sl.outer_hit_clip, sl.outer_paint_clip, sl.vis_vp, sl.s, sl.parent_dxy,
                off_changed || step.step_x != 0.0 || step.step_y != 0.0, sl.invalidated_keep, hi, cv)
        };
        if step.step_x != 0.0 || step.step_y != 0.0 {
            shift::layers::translate_subtree_instances(&mut self.instances[inst.clone()], outer_paint_clip, false, step.step_x, step.step_y);
            for (off, q) in self.instances[inst.clone()].iter().enumerate() {
                if q.kind() != Some(Kind::LayerEnd) { patched.push((inst.start + off) as u32); }
            }
        }
        if let Some((ranges, overlay_nodes)) = &hit_info {
            let [h, w, o, dr] = ranges;
            let mut hits_changed = false;
            {
                let (tree, geom, paint, scene) = (&self.tree, self.tree.geom(&self.commit.layout), &self.paint, &self.scene);
                let mut sync = |id: NodeId, dst: &mut [f32; 4], for_hit: bool| {
                    if let Some(b) = node_hit_xy_bounds(tree, geom, paint, scene, id, node, outer_hit_clip, s, for_hit)
                        && dst.map(f32::to_bits) != b.map(f32::to_bits) { *dst = b; hits_changed = true; }
                };
                for (id, dst) in &mut self.hit.hits[h.clone()] { sync(*id, dst, true); }
                for (id, dst) in &mut self.hit.wheel_hits[w.clone()] { sync(*id, dst, false); }
                for (dst, id) in self.hit.overlay_hits[o.clone()].iter_mut().zip(overlay_nodes) { sync(*id, dst, true); }
                for (id, dst, _) in &mut self.hit.drop_hits[dr.clone()] { sync(*id, dst, false); }
            }
            if hits_changed {
                if !o.is_empty()
                    && let Some(bridge) = self.paint.present.as_deref_mut()
                    && bridge.has_base_stream()
                    && bridge.base_overlay_hits.len() >= o.end
                {
                    bridge.base_overlay_hits[o.clone()].copy_from_slice(&self.hit.overlay_hits[o.clone()]);
                    bridge.invalidate_base_fingerprint();
                }
                self.hit.invalidate_grids();
                mutated = true;
            }
        }
        if self.paint.drawn.len() == self.tree.nodes.len() {
            let mut drawn_changed = false;
            for j in node..end {
                let m = self.tree.node(j);
                if m.hidden() || self.paint.inh_scratch[j].anchor_hidden() { continue; }
                let Some(p) = self.scene.presented(m.id) else { continue };
                let (_, screen_r) = offscreen_node_rect_px(&p, m, self.tree.geom(&self.commit.layout), parent_dxy[0], parent_dxy[1], -1.0, s);
                let next = drawn_from_screen(screen_r, s);
                if self.paint.drawn[j].map(f32::to_bits) != next.map(f32::to_bits) { self.paint.drawn[j] = next; drawn_changed = true; }
                if let Some((vis_clip, ranges)) = &cache_vis && ranges.iter().any(|r| r.contains(&j))
                    && let Some(was) = self.paint.seen.get(j).copied()
                {
                    let vis = node_visible_in(m, self.tree.geom(&self.commit.layout), screen_r, *vis_clip, vis_vp, s);
                    if was != vis { self.paint.seen.set(j, vis); mutated = true; }
                }
            }
            if drawn_changed { self.paint.bump_drawn_gen(); mutated = true; }
        }
        {
            let sl = &mut self.paint.keep.or_insert().cycles.offsets[step.slot_idx];
            match (&mut sl.kind, hit_info, cache_vis) {
                (OffsetKind::Rigid { overlay_nodes, .. }, Some((_, nodes)), _) => *overlay_nodes = nodes,
                (OffsetKind::Cached { desc_ranges, .. }, _, Some((_, ranges))) => *desc_ranges = ranges,
                _ => {}
            }
            if mutated && !already_inval { sl.invalidated_keep = true; }
        }
        if mutated && !already_inval { invalidate_keep_chain(&self.tree.nodes, &mut self.paint.keep.or_insert().recs, node, end); }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
#[doc(hidden)] pub trait PaintCycleOffsetCoreExt {
    fn has_live_offset_slots(&self) -> bool;
    fn record_offset_slots(&mut self, vp: [f32; 4]);
    fn plan_offset_step(&self, idx: usize, next_off: [f32; 2]) -> Option<OffsetStep>;
    fn predict_offset_steps(&self, plan: &OffsetPlan, predicted: &mut [Instance]);
    fn apply_single_offset_slot(&mut self, step: OffsetStep, patched: &mut Vec<u32>);
}

#[cfg(test)]
mod tests {
    use super::sorted_key_in_range;
    use super::super::sorted_has_in_range;

    #[test]
    fn sorted_range_helpers_match_linear_scan() {
        let empty: &[(u32, u8)] = &[];
        assert!(!sorted_key_in_range(empty, 0, 10, |d| d.0));
        assert!(!sorted_key_in_range(empty, 0, 0, |d| d.0));
        let samples: &[&[(u32, u8)]] = &[
            &[(5, 0)],
            &[(2, 0), (2, 1), (4, 2), (7, 3), (7, 4), (7, 5), (12, 6)],
            &[(0, 0), (1, 1), (u32::MAX - 1, 2), (u32::MAX, 3)],
        ];
        let probes = [0, 1, 2, 3, 4, 5, 6, 7, 8, 11, 12, 13, u32::MAX - 1, u32::MAX];
        for &s in samples {
            for &lo in &probes {
                for &hi in &probes {
                    let want = s.iter().any(|d| d.0 >= lo && d.0 < hi);
                    assert_eq!(sorted_key_in_range(s, lo, hi, |d| d.0), want, "lo={lo} hi={hi}");
                }
            }
        }
        let usize_s = [0usize, 3, 3, 9, usize::MAX];
        for &(lo, hi, want) in &[
            (0, 0, false), (4, 4, false), (9, 3, false), (0, 1, true), (1, 3, false),
            (1, 4, true), (3, 4, true), (4, 9, false), (9, 10, true),
            (10, usize::MAX, false), (usize::MAX, usize::MAX, false),
        ] {
            assert_eq!(sorted_has_in_range(&usize_s, lo, hi), want, "lo={lo} hi={hi}");
        }
    }
}
