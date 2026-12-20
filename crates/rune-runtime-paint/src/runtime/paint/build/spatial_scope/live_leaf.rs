//! Lazy `SpatialKind::LiveRect` scope promotion, opening, baseline snapshotting, and pure-scroll
//! change absorption (EG1-PR7E).
//!
//! Keeps translating out-of-flow `live_rect` subtrees (such as `ScrollBar` `thumb-slot` nodes) on
//! `try_spatial_pure_scroll` with zero instance writes, zero heap allocations in steady state, and
//! zero coupling to `retained/`. Idle or hidden `live_rect` nodes stay at their enclosing scope
//! until a scroll tick fails solely because an unpromoted translating `live_rect` moved.

#![forbid(unsafe_code)]

use rune_motion::{NodeId, Phase, Presented, Rect, Transform, prop, snap::grid};
use rune_paint::{MAX_SPATIAL_NODES, NO_CLIP};
use rune_runtime::runtime::RuntimeCore;
use rune_runtime::runtime::paint::inh::{self, Inh, InhCold};
use rune_runtime::runtime::paint::spatial::{
    MAX_PROMOTED_LIVE_RECTS, PresentedVisualBits, SpatialEntry, SpatialKind, SpatialLiveChild,
    SpatialLiveRect, SpatialWaitingNode, has_nonzero_fade,
};
use rune_runtime::runtime::paint::state::pixel_snap as snap;

use super::super::pose;
use crate::runtime::paint::PaintSlotExt;

const MAX_ABSORBED_IDS: usize = 64;
const MAX_HIDDEN_RANGES: usize = 64;
const MAX_WAITING_NODES: usize = 64;

/// Verified changes absorbed during `try_spatial_pure_scroll` (applied only after `committed`).
#[cfg_attr(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))), allow(dead_code))]
pub(super) struct AbsorbedLiveChanges {
    pub(super) moved_live_mask: u32,
    pub(super) next_delta_px: [[f32; 2]; MAX_PROMOTED_LIVE_RECTS],
    pub(super) hidden_ranges: [(usize, usize); MAX_HIDDEN_RANGES],
    pub(super) hidden_len: usize,
    pub(super) any_changed: bool,
}

impl AbsorbedLiveChanges {
    const EMPTY: Self = Self {
        moved_live_mask: 0,
        next_delta_px: [[0.0; 2]; MAX_PROMOTED_LIVE_RECTS],
        hidden_ranges: [(0, 0); MAX_HIDDEN_RANGES],
        hidden_len: 0,
        any_changed: false,
    };

    fn push_hidden_range(&mut self, start: usize, end: usize) -> bool {
        if end <= start || self.hidden_ranges[..self.hidden_len].iter().any(|&(s, e)| s <= start && end <= e) {
            return true;
        }
        if self.hidden_len >= MAX_HIDDEN_RANGES {
            return false;
        }
        self.hidden_ranges[self.hidden_len] = (start, end);
        self.hidden_len += 1;
        true
    }
}

/// Outcome of classifying `scene.changed()` and `keep.moved` for `try_spatial_pure_scroll`.
pub(super) enum AbsorbResult {
    Ok(AbsorbedLiveChanges),
    Promote([NodeId; MAX_PROMOTED_LIVE_RECTS], usize),
    Reject,
}

#[inline]
pub(super) fn visual_bits(p: &Presented) -> PresentedVisualBits {
    let phase = match p.phase {
        Phase::Entering => 0,
        Phase::Present => 1,
        Phase::Exiting { generation } => (2u64 << 32) | u64::from(generation),
    };
    PresentedVisualBits {
        size: [p.rect.w.to_bits(), p.rect.h.to_bits()],
        opacity: p.opacity.to_bits(),
        blur: p.blur.to_bits(),
        radius: p.radius.0.map(f32::to_bits),
        fill: [p.fill.r, p.fill.g, p.fill.b, p.fill.a].map(f32::to_bits),
        mask_inset: p.mask.inset.0.map(f32::to_bits),
        mask_feather: p.mask.feather.0.map(f32::to_bits),
        draw: p.draw.to_bits(),
        flags: p.flags,
        phase,
        in_flow: p.in_flow,
    }
}

#[inline]
pub(super) fn visual_eq_except_size(a: &PresentedVisualBits, b: &PresentedVisualBits) -> bool {
    a.opacity == b.opacity && a.blur == b.blur && a.radius == b.radius && a.fill == b.fill
        && a.mask_inset == b.mask_inset && a.mask_feather == b.mask_feather
        && a.draw == b.draw && a.flags == b.flags && a.phase == b.phase && a.in_flow == b.in_flow
}

#[inline]
fn size_within_tol(rect: Rect, base_size_bits: [u32; 2], s: f32) -> bool {
    let (bw, bh) = (f32::from_bits(base_size_bits[0]), f32::from_bits(base_size_bits[1]));
    rect.w.is_finite() && rect.h.is_finite()
        && ((rect.w - bw) * s).abs() < 1e-3 && ((rect.h - bh) * s).abs() < 1e-3
}

#[inline]
fn exact_span_within_tol(r_exact: [f32; 4], base_span: [f32; 2]) -> bool {
    ((r_exact[2] - r_exact[0]) - base_span[0]).abs() < 1e-3
        && ((r_exact[3] - r_exact[1]) - base_span[1]).abs() < 1e-3
}

#[inline]
pub(super) fn transform_bits(t: Transform) -> [u32; 5] {
    [t.translate.x, t.translate.y, t.scale.x, t.scale.y, t.rotate].map(f32::to_bits)
}

#[inline]
pub(super) fn is_identity_transform(t: Transform) -> bool {
    t.translate.x == 0.0 && t.translate.y == 0.0
        && (t.scale.x - 1.0).abs() <= 1e-5 && (t.scale.y - 1.0).abs() <= 1e-5
        && t.rotate == 0.0
}

/// Computes `build.rs`'s resting snapped device-pixel `(lo, extent, r_exact)` for a non-scrolling,
/// unscaled node using `snap::snap_with_shift_cap` (exact parity at 1x, 1.25x, 1.5x, 2x).
#[inline]
pub(super) fn snap_box_px(
    rect: Rect, inh_d_pt: [f32; 2], layout_sz_pt: [f32; 2], rigid_px: [f32; 2],
    parent_rest: Option<snap::Rest>, s: f32, cap_thin: bool,
) -> Option<([f32; 2], [f32; 2], [f32; 4])> {
    if !(rect.x.is_finite() && rect.y.is_finite() && rect.w.is_finite() && rect.h.is_finite()) {
        return None;
    }
    let mut e = rect.edges();
    (e[0], e[2], e[1], e[3]) = (e[0] + inh_d_pt[0], e[2] + inh_d_pt[0], e[1] + inh_d_pt[1], e[3] + inh_d_pt[1]);
    for (axis, &lsz) in layout_sz_pt.iter().enumerate() {
        let target = grid(lsz, s);
        if ((e[axis + 2] - e[axis]) - target).abs() * s < 1.0 / 32.0 {
            e[axis + 2] = e[axis] + target;
        }
    }
    let r_exact = e.map(|v| grid(v, s) * s);
    let shift = [snap::round(rigid_px[0]), snap::round(rigid_px[1])];
    let (out, rest) = snap::snap_with_shift_cap(r_exact, [0.0; 4], rigid_px, shift, parent_rest, cap_thin, |_, c| c);
    if rest.exact[2] - rest.exact[0] < 0.5 || rest.exact[3] - rest.exact[1] < 0.5 {
        return None;
    }
    Some(([out[0], out[1]], [out[2] - out[0], out[3] - out[1]], r_exact))
}

#[inline]
fn node_disallows_live_rect(rt: &RuntimeCore, i: usize) -> bool {
    let n = rt.tree.node(i);
    n.scroll.is_some() || n.scroll_axes.x() || n.growth.is_some() || n.looping.is_some()
        || n.above.is_some() || n.sticky.is_some() || n.vis.has_surface()
        || n.vis.backdrop_blur > 0.0 || n.vis.effect.is_some() || n.vis.has_layer_affine()
        || n.vis.has_transform_3d() || n.vis_flags.no_pixel_snap() || n.vis_flags.cache()
        || n.static_scale != 1.0 || n.vis.uniform_scale_xy() != 1.0 || n.scale_track()
        || pose::size_frac(&rt.scene, n) != [None, None]
        || n.vis.cold.get().is_some_and(|c| {
            c.paint_contain.is_some() || c.clip_in_scroll || c.no_offset_snap
                || c.press_color.is_some() || c.hover_scale.is_some() || c.group_scale.is_some()
        })
        || n.handlers.get().is_some_and(|h| h.press_offset.is_some())
        || rt.paint.row_h_at(i) >= 0.0
        || rt.scene.get(n.id, prop::OFFSET).is_some_and(|o| o.x != 0.0 || o.y != 0.0)
}

/// Exclusive end index of `i`'s pre-order subtree (`TreeState::subtree_end` is inclusive).
#[inline(always)]
pub(super) fn subtree_end_excl(rt: &RuntimeCore, i: usize) -> usize {
    let n = rt.tree.nodes.len();
    if rt.tree.fresh_input_indices().is_some_and(|idx| idx.preorder)
        && let Some(end) = rt.paint.keep.get().and_then(|k| k.subtree_end_for_gen(i, n, rt.tree.nodes_gen()))
    {
        return end.min(n);
    }
    (rt.tree.subtree_end(i) + 1).min(n)
}

/// Clears dangling `spatial_id` tags and hit spatial runs when a frame emitted only `LiveRect`
/// (and no `Scroll`) spatial scopes, then disables `PaintKeep` once and drops `SpatialTree`.
#[cold]
#[inline(never)]
pub(super) fn clear_spatial_without_scroll(rt: &mut RuntimeCore) {
    for inst in &mut rt.instances {
        if inst.spatial_id() != 0 {
            *inst = inst.with_spatial_id(0);
        }
    }
    rt.hit.spatial_runs.clear();
    rt.hit.wheel_spatial_runs.clear();
    rt.hit.help_spatial_runs.clear();
    rt.hit.drop_spatial_runs.clear();
    rt.hit.has_spatial_overlay_hit = false;
    rt.hit.invalidate_grids();
    rt.invalidate_upload_prefix();
    rt.paint.keep.or_insert().off_once = true;
    rt.paint.spatial.clear();
}

#[inline]
pub(super) fn inh_disallows_live_rect(pinh: &Inh, pmod: &inh::InhMod, pcold: &InhCold) -> bool {
    pinh.snap_off() || pinh.snap_shifted() || (pmod.scale - 1.0).abs() > 1e-5 || pmod.turn != 0
        || pcold.snap_layer != 0 || pcold.snap_offset != [0.0; 2]
        || pcold.in_scroll || pcold.rigid_gliding != [false; 2]
        || pcold.anchor != pcold.anchor_to || pcold.scroll_rigid_err != 0.0
        || pcold.snap_phase != 0.0 || pcold.snap_phase_err != 0.0
        || pcold.press_off_by != [0.0; 2]
}

/// Opens a `SpatialKind::LiveRect` scope for a lazily promoted out-of-flow `has_live_rect()` node.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn try_open_spatial_live_rect(
    rt: &mut RuntimeCore, i: usize, p: &Presented, pinh: &Inh, pinh_clips: ([f32; 4], [f32; 4]),
    pcold_buf: Option<&InhCold>, layers: &[(usize, usize, usize)], is_flight: bool, raised: bool, s: f32,
) -> bool {
    if !rt.paint.spatial.frame_enabled || rt.paint.spatial.needs_retry || rt.paint.spatial.promoted_live_rects.is_empty() {
        return false;
    }
    let id = rt.tree.node(i).id;
    if !rt.tree.node(i).has_live_rect() || !rt.paint.spatial.is_live_rect_promoted(id) {
        return false;
    }
    let eff_op = (p.opacity * pinh.opacity).clamp(0.0, 1.0);
    if !(p.rect.w > 0.0 && p.rect.h > 0.0 && p.opacity > 0.001 && eff_op > 0.001 && s.is_finite() && s > 0.0) {
        rt.paint.spatial.evict_live_rect(id);
        return false;
    }
    let pmod = rt.paint.inh_mod_of(pinh);
    let pcold = pcold_buf.unwrap_or_else(|| rt.paint.inh_cold_of(pinh));
    let n = rt.tree.node(i);
    if n.in_flow() || n.vis.clip.is_some() || n.vis.layer_opacity < 1.0
        || n.vis_flags.hover_group() || n.vis.tracks_hover_paint()
        || node_disallows_live_rect(rt, i) || inh_disallows_live_rect(pinh, pmod, pcold)
        || rt.paint.spatial.is_owner_of_top(i) || rt.paint.spatial.current_is_leaf()
        || !layers.is_empty() || !rt.paint.spatial.can_push() || rt.paint.spatial.is_spilled(id)
        || rt.paint.spatial.live_rect_count() >= MAX_PROMOTED_LIVE_RECTS
        || is_flight || raised || pinh.in_cache() || pinh_clips.1 != NO_CLIP
        || pcold.rounded.is_some() || has_nonzero_fade(pcold.paint_fade)
        || pcold.snap_parent.is_some_and(|sp| sp.left_moving())
        || pcold.group_hidden || pcold.group_rect != inh::DEFAULT_GROUP_RECT
        || !rt.paint.row_dy.is_empty() || p.phase != Phase::Present || p.blur != 0.0
        || !p.mask.is_none() || !is_identity_transform(p.transform)
        || rt.scene.store().is_animating(id, prop::FRAME) || rt.scene.rest(id).is_some()
    {
        return false;
    }
    let (nw, nh) = rt.tree.geom(&rt.commit.layout).size(rt.tree.node(i));
    let (base_inh_d_pt, base_layout_sz_pt) = ([pinh.dx, pinh.dy], [nw, nh]);
    let base_rigid_px = [snap::quantize_px(pinh.rigid[0] * s), snap::quantize_px(pinh.rigid[1] * s)];
    let base_parent_rest = pcold.snap_parent.map(|sp| sp.rest);
    let Some((base_lo_px, base_extent_px, r_exact)) =
        snap_box_px(p.rect, base_inh_d_pt, base_layout_sz_pt, base_rigid_px, base_parent_rest, s, true)
    else { return false; };
    let cull_vp = rt.paint.spatial.active_cull_vp(rt.paint.spatial.frame_vp);
    if r_exact[2] < cull_vp[0] - 2.0 || r_exact[0] > cull_vp[2] + 2.0
        || r_exact[3] < cull_vp[1] - 2.0 || r_exact[1] > cull_vp[3] + 2.0
    {
        return false;
    }
    let parent_sid = rt.paint.spatial.cur_sid();
    let pe = rt.paint.spatial.entries.get(usize::from(parent_sid)).copied().unwrap_or(SpatialEntry::IDENTITY);
    let entry = SpatialEntry {
        parent: parent_sid, node_id: id, node_idx: i, kind: SpatialKind::LiveRect,
        snap_int: [true, true], outline_glide: pe.outline_glide,
        rigid_corr_px: pe.rigid_corr_px, pixel_locked_y: pe.pixel_locked_y,
        ..SpatialEntry::IDENTITY
    };
    let Some(sid) = rt.paint.spatial.push_entry(entry, s) else { return false; };
    rt.paint.spatial.active_stack.push((i, sid));
    let subtree_end = subtree_end_excl(rt, i);
    let tracks_fp = rt.scene.store().node_tracks_fingerprint_except(id, prop::FRAME.id);
    rt.paint.spatial.live_rects.push(SpatialLiveRect {
        sid, node_id: id, node_idx: i, base_pos_pt: [p.rect.x, p.rect.y],
        base_inh_d_pt, base_layout_sz_pt, base_rigid_px, base_parent_rest,
        base_lo_px, base_extent_px, base_exact_span_px: [r_exact[2] - r_exact[0], r_exact[3] - r_exact[1]],
        delta_px: [0.0; 2], cap_thin: true, visual: visual_bits(p), transform: transform_bits(p.transform),
        tracks_fp, children_start: 0, children_len: 0, subtree_end,
    });
    true
}

/// Returns the earliest strictly-future waiting deadline when every active store track is a
/// strictly-waiting (or frozen) `prop::OPACITY` track and `store.running()` is true.
#[inline]
pub(super) fn waiting_opacity_deadline(rt: &RuntimeCore) -> Option<f64> {
    let store = rt.scene.store();
    if !store.running() { return None; }
    let due = store.waiting_until().filter(|&d| d > rt.t && d > store.now())?;
    store.active().all(|(_, prop_id)| prop_id == prop::OPACITY.id).then_some(due)
}

/// Snapshots descendant baselines for active `LiveRect` scopes and waiting-opacity track nodes
/// at the end of a full spatial `build()` (`0 B` when neither is present).
pub(super) fn snapshot_spatial_live_and_waiting(rt: &mut RuntimeCore, s: f32) {
    let live_len = rt.paint.spatial.live_rects.len();
    if live_len > 0 {
        let n_nodes = rt.tree.nodes.len();
        if rt.paint.inh_scratch.len() != n_nodes || !(s.is_finite() && s > 0.0) {
            rt.paint.spatial.pure_scroll_stamp = None;
            return;
        }
        for k in 0..live_len {
            let lr = rt.paint.spatial.live_rects[k];
            if !rt.paint.seen.get(lr.node_idx).copied().unwrap_or(false) {
                rt.paint.spatial.pure_scroll_stamp = None;
                return;
            }
            let start = rt.paint.spatial.live_children.len() as u32;
            for c in (lr.node_idx + 1)..lr.subtree_end.min(n_nodes) {
                let cn = rt.tree.node(c);
                if cn.hidden() || rt.paint.inh_scratch[c].anchor_hidden() { continue; }
                let Some(cp) = rt.scene.presented(cn.id) else { continue; };
                if !rt.paint.seen.get(c).copied().unwrap_or(false)
                    || rt.paint.spatial.cur_sid_of(c) != lr.sid
                {
                    rt.paint.spatial.pure_scroll_stamp = None;
                    return;
                }
                let Some(pr) = cn.parent() else {
                    rt.paint.spatial.pure_scroll_stamp = None;
                    return;
                };
                let c_pinh = rt.paint.inh_scratch[pr];
                let (c_pmod, c_pcold) = (rt.paint.inh_mod_of(&c_pinh), rt.paint.inh_cold_of(&c_pinh));
                if node_disallows_live_rect(rt, c) || inh_disallows_live_rect(&c_pinh, c_pmod, c_pcold)
                    || c_pcold.snap_parent.is_some() || cp.blur != 0.0 || !cp.mask.is_none()
                    || !is_identity_transform(cp.transform)
                    || rt.scene.store().is_animating(cn.id, prop::FRAME) || rt.scene.rest(cn.id).is_some()
                {
                    rt.paint.spatial.pure_scroll_stamp = None;
                    return;
                }
                let (nw, nh) = rt.tree.geom(&rt.commit.layout).size(cn);
                let (base_inh_d_pt, base_layout_sz_pt) = ([c_pinh.dx, c_pinh.dy], [nw, nh]);
                let base_rigid_px = [snap::quantize_px(c_pinh.rigid[0] * s), snap::quantize_px(c_pinh.rigid[1] * s)];
                let cap_thin = !cn.in_flow();
                let (base_lo_px, base_extent_px, base_exact_span_px) = if cp.rect.w <= 0.0 || cp.rect.h <= 0.0 {
                    ([0.0; 2], [f32::NAN; 2], [0.0; 2])
                } else {
                    let Some((lo, ext, re)) =
                        snap_box_px(cp.rect, base_inh_d_pt, base_layout_sz_pt, base_rigid_px, None, s, cap_thin)
                    else { rt.paint.spatial.pure_scroll_stamp = None; return; };
                    (lo, ext, [re[2] - re[0], re[3] - re[1]])
                };
                let tracks_fp = rt.scene.store().node_tracks_fingerprint_except(cn.id, prop::FRAME.id);
                rt.paint.spatial.live_children.push(SpatialLiveChild {
                    node_id: cn.id, node_idx: c, base_pos_pt: [cp.rect.x, cp.rect.y],
                    base_inh_d_pt, base_layout_sz_pt, base_rigid_px, base_lo_px, base_extent_px,
                    base_exact_span_px, cap_thin, visual: visual_bits(&cp), transform: transform_bits(cp.transform),
                    tracks_fp, visible: cp.opacity > 0.001,
                });
            }
            let len = rt.paint.spatial.live_children.len() as u32 - start;
            (rt.paint.spatial.live_rects[k].children_start, rt.paint.spatial.live_rects[k].children_len) = (start, len);
        }
    }
    if let Some(due) = waiting_opacity_deadline(rt) {
        let (mut ids, mut count, mut overflow) = ([NodeId(0); MAX_WAITING_NODES], 0usize, false);
        for (id, _) in rt.scene.store().active() {
            if ids[..count].contains(&id) { continue; }
            if count >= MAX_WAITING_NODES { overflow = true; break; }
            ids[count] = id;
            count += 1;
        }
        if overflow {
            rt.paint.spatial.pure_scroll_stamp = None;
        } else {
            rt.paint.spatial.waiting_wake_at = Some(due);
            for &id in &ids[..count] {
                if let Some(p) = rt.scene.presented(id) {
                    let tracks_fp = rt.scene.store().node_tracks_fingerprint(id);
                    rt.paint.spatial.waiting_nodes.push(SpatialWaitingNode {
                        node_id: id, pos: [p.rect.x.to_bits(), p.rect.y.to_bits()],
                        anchor: [p.anchor.x.to_bits(), p.anchor.y.to_bits()],
                        transform: transform_bits(p.transform), visual: visual_bits(&p),
                        tracks_fp, visible: p.opacity > 0.001,
                    });
                }
            }
        }
    }
}

#[inline]
fn is_hidden_in_both_frames(rt: &RuntimeCore, changed: &[Presented], idx: usize, p: &Presented) -> bool {
    if rt.paint.inh_scratch.len() != rt.tree.nodes.len() { return false; }
    let n = rt.tree.node(idx);
    if n.scroll.is_some() || n.scroll_axes.x() || n.sticky.is_some() || n.above.is_some()
        || n.input.is_some() || n.ime_cursor()
    { return false; }
    let sid = rt.paint.spatial.cur_sid_of(idx);
    if sid != 0 && rt.paint.spatial.entries.get(usize::from(sid)).is_some_and(|e| e.is_live_rect() || e.is_rigid_translate()) { return false; }
    let store = rt.scene.store();
    let h = rt.paint.inh_scratch[idx];
    let hm = rt.paint.inh_mod_of(&h);
    if p.opacity <= 0.001 && h.opacity <= 0.001 && hm.hit_opacity <= 0.001
        && p.phase != Phase::Entering
        && !store.is_moving(p.node, prop::OPACITY)
        && !store.is_moving(p.node, prop::PRESENCE_OPACITY)
    {
        return true;
    }
    let mut anc_opt = n.parent();
    while let Some(anc) = anc_opt {
        let ah = rt.paint.inh_scratch[anc];
        if ah.opacity <= 0.001 && rt.paint.inh_mod_of(&ah).hit_opacity <= 0.001 {
            let anc_id = rt.tree.node(anc).id;
            let presented_hidden = rt.scene.presented(anc_id).is_some_and(|ap| ap.opacity <= 0.001 && ap.phase != Phase::Entering);
            let stayed_hidden = !changed.iter().any(|cp| cp.node == anc_id && (cp.opacity > 0.001 || cp.phase == Phase::Entering));
            if presented_hidden && stayed_hidden && !store.is_moving(anc_id, prop::PRESENCE_OPACITY) {
                return true;
            }
        }
        anc_opt = rt.tree.node(anc).parent();
    }
    false
}

#[inline]
fn is_promotion_candidate(rt: &RuntimeCore, idx: usize, p: &Presented, s: f32) -> bool {
    let n = rt.tree.node(idx);
    if !n.has_live_rect() || n.in_flow() || n.vis.clip.is_some()
        || rt.paint.spatial.is_spilled(n.id) || rt.paint.spatial.is_live_rect_promoted(n.id)
        || !(p.rect.w > 0.0 && p.rect.h > 0.0 && p.opacity > 0.001)
        || p.phase != Phase::Present || p.blur != 0.0 || !p.mask.is_none()
        || !is_identity_transform(p.transform) || rt.scene.store().is_animating(n.id, prop::FRAME)
    {
        return false;
    }
    let inh_vis = rt.paint.inh_scratch.get(idx).is_some_and(|h| h.opacity > 0.001);
    let drawn = rt.paint.drawn.get(idx).copied().unwrap_or([0.0; 4]);
    inh_vis && drawn[2] > 0.0 && drawn[3] > 0.0
        && ((drawn[2] - p.rect.w) * s).abs() <= 1.0 && ((drawn[3] - p.rect.h) * s).abs() <= 1.0
}

#[inline]
fn push_absorbed_id(ids: &mut [NodeId; MAX_ABSORBED_IDS], len: &mut usize, id: NodeId) -> bool {
    if ids[..*len].contains(&id) { return true; }
    if *len >= MAX_ABSORBED_IDS { return false; }
    ids[*len] = id;
    *len += 1;
    true
}

/// Validates every entry in `scene.changed()` and `keep.moved` against active `LiveRect` scopes,
/// waiting-opacity snapshots, and strictly-hidden nodes. Returns `Promote` only when the sole
/// reason for failing is one or more unpromoted translating `has_live_rect()` subtrees.
pub(super) fn absorb_spatial_live_changes(
    rt: &RuntimeCore, s: f32,
    next_offsets: &mut [[f64; 2]; MAX_SPATIAL_NODES],
    offset_changed: &mut [bool; MAX_SPATIAL_NODES],
    evict_id: &mut Option<NodeId>,
) -> AbsorbResult {
    if rt.scene.changed_snapshots_truncated() { return AbsorbResult::Reject; }
    let mut out = AbsorbedLiveChanges::EMPTY;
    let sp = &rt.paint.spatial;
    let live_len = sp.live_rects.len().min(MAX_PROMOTED_LIVE_RECTS);
    for (dst, lr) in out.next_delta_px.iter_mut().zip(&sp.live_rects).take(live_len) {
        *dst = lr.delta_px;
    }
    let changed = rt.scene.changed();
    let moved_slice: &[NodeId] = rt.paint.keep.get().map_or(&[], |k| k.moved.as_slice());
    if changed.is_empty() && moved_slice.is_empty() { return AbsorbResult::Ok(out); }
    if changed.is_empty() { return AbsorbResult::Reject; }
    let (mut absorbed_ids, mut absorbed_len) = ([NodeId(0); MAX_ABSORBED_IDS], 0usize);
    let (mut unresolved, mut unresolved_len) = ([0usize; MAX_ABSORBED_IDS], 0usize);
    let (mut cands, mut cand_len) = ([(NodeId(0), 0usize, 0usize); MAX_PROMOTED_LIVE_RECTS], 0usize);
    let store = rt.scene.store();
    let pos_tol = 1.0 / (32.0 * f64::from(s));

    // Pass 1: strictly active `LiveRect` owners so child deltas in Pass 2 see final offsets.
    for p in changed {
        let Some(&idx) = rt.tree.node_index.get(&p.node) else { return AbsorbResult::Reject; };
        let Some(k) = (0..live_len).find(|&k| sp.live_rects[k].node_id == p.node) else { continue; };
        let lr = sp.live_rects[k];
        let sid = usize::from(lr.sid);
        let vb = visual_bits(p);
        let size_ok = size_within_tol(p.rect, lr.visual.size, s);
        if lr.node_idx != idx || sid == 0 || sid >= MAX_SPATIAL_NODES
            || store.is_animating(p.node, prop::FRAME) || rt.scene.rest(p.node).is_some()
            || !visual_eq_except_size(&vb, &lr.visual) || !size_ok
            || transform_bits(p.transform) != lr.transform
            || store.node_tracks_fingerprint_except(p.node, prop::FRAME.id) != lr.tracks_fp
            || p.opacity <= 0.001
        {
            if !size_ok || p.opacity <= 0.001 { *evict_id = Some(p.node); }
            return AbsorbResult::Reject;
        }
        let Some((next_lo, next_ext, next_re)) =
            snap_box_px(p.rect, lr.base_inh_d_pt, lr.base_layout_sz_pt, lr.base_rigid_px, lr.base_parent_rest, s, lr.cap_thin)
        else { return AbsorbResult::Reject; };
        if next_ext != lr.base_extent_px || !exact_span_within_tol(next_re, lr.base_exact_span_px) {
            return AbsorbResult::Reject;
        }
        let dpx = [next_lo[0] - lr.base_lo_px[0], next_lo[1] - lr.base_lo_px[1]];
        let next_pt = [f64::from(p.rect.x - lr.base_pos_pt[0]), f64::from(p.rect.y - lr.base_pos_pt[1])];
        next_offsets[sid] = next_pt;
        out.next_delta_px[k] = dpx;
        if next_pt != sp.entries[sid].offset_pt || dpx != lr.delta_px {
            offset_changed[sid] = true;
            out.moved_live_mask |= 1u32 << k;
        }
        out.any_changed = true;
        if !push_absorbed_id(&mut absorbed_ids, &mut absorbed_len, p.node) { return AbsorbResult::Reject; }
    }

    // Pass 2: absorb `live_children` -> `waiting_nodes` -> `is_hidden_in_both_frames` before
    // considering unabsorbed entries for lazy promotion (so stationary `waiting_nodes` like
    // `ScrollBar` `track` never get promoted above `thumb-slot`).
    for (pos, p) in changed.iter().enumerate() {
        if (0..live_len).any(|k| sp.live_rects[k].node_id == p.node) { continue; }
        let Some(&idx) = rt.tree.node_index.get(&p.node) else { return AbsorbResult::Reject; };
        let is_last = !changed[pos + 1..].iter().any(|q| q.node == p.node);
        let vb = visual_bits(p);
        if let Some((k, ch)) = (0..live_len).find_map(|k| {
            let lr = sp.live_rects[k];
            if idx <= lr.node_idx || idx >= lr.subtree_end { return None; }
            let cs = lr.children_start as usize;
            sp.live_children.get(cs..cs + lr.children_len as usize)?.iter().find(|c| c.node_id == p.node).map(|c| (k, *c))
        }) {
            let sid = usize::from(sp.live_rects[k].sid);
            let zero_sized = ch.base_extent_px[0].is_nan();
            let size_ok = if zero_sized {
                p.rect.w.to_bits() == ch.visual.size[0] && p.rect.h.to_bits() == ch.visual.size[1]
            } else {
                size_within_tol(p.rect, ch.visual.size, s)
            };
            if ch.node_idx != idx || store.is_animating(p.node, prop::FRAME) || rt.scene.rest(p.node).is_some()
                || !visual_eq_except_size(&vb, &ch.visual) || !size_ok
                || transform_bits(p.transform) != ch.transform
                || store.node_tracks_fingerprint_except(p.node, prop::FRAME.id) != ch.tracks_fp
                || (p.opacity > 0.001) != ch.visible
            {
                return AbsorbResult::Reject;
            }
            if is_last {
                let (cdx, cdy) = (f64::from(p.rect.x - ch.base_pos_pt[0]), f64::from(p.rect.y - ch.base_pos_pt[1]));
                if (cdx - next_offsets[sid][0]).abs() > pos_tol || (cdy - next_offsets[sid][1]).abs() > pos_tol {
                    return AbsorbResult::Reject;
                }
                if !zero_sized {
                    let Some((c_lo, c_ext, c_re)) =
                        snap_box_px(p.rect, ch.base_inh_d_pt, ch.base_layout_sz_pt, ch.base_rigid_px, None, s, ch.cap_thin)
                    else { return AbsorbResult::Reject; };
                    if c_ext != ch.base_extent_px
                        || !exact_span_within_tol(c_re, ch.base_exact_span_px)
                        || [c_lo[0] - ch.base_lo_px[0], c_lo[1] - ch.base_lo_px[1]] != out.next_delta_px[k]
                    {
                        return AbsorbResult::Reject;
                    }
                }
            }
            out.any_changed = true;
            if !push_absorbed_id(&mut absorbed_ids, &mut absorbed_len, p.node) { return AbsorbResult::Reject; }
            continue;
        }
        if let Some(wn) = sp.waiting_nodes.iter().find(|w| w.node_id == p.node)
            && [p.rect.x.to_bits(), p.rect.y.to_bits()] == wn.pos
            && [p.anchor.x.to_bits(), p.anchor.y.to_bits()] == wn.anchor
            && transform_bits(p.transform) == wn.transform
            && vb == wn.visual
            && store.node_tracks_fingerprint(p.node) == wn.tracks_fp
            && (p.opacity > 0.001) == wn.visible
        {
            out.any_changed = true;
            if !push_absorbed_id(&mut absorbed_ids, &mut absorbed_len, p.node) { return AbsorbResult::Reject; }
            continue;
        }
        if is_hidden_in_both_frames(rt, changed, idx, p) {
            let end = subtree_end_excl(rt, idx);
            if !out.push_hidden_range(idx, end) || !push_absorbed_id(&mut absorbed_ids, &mut absorbed_len, p.node) {
                return AbsorbResult::Reject;
            }
            out.any_changed = true;
            continue;
        }
        if !unresolved[..unresolved_len].contains(&idx) {
            if unresolved_len >= MAX_ABSORBED_IDS { return AbsorbResult::Reject; }
            unresolved[unresolved_len] = idx;
            unresolved_len += 1;
        }
        if is_last
            && is_promotion_candidate(rt, idx, p, s)
            && !(0..live_len).any(|k| { let lr = sp.live_rects[k]; lr.node_idx < idx && idx < lr.subtree_end })
        {
            let end = subtree_end_excl(rt, idx);
            let contains_active = (0..live_len).any(|k| idx < sp.live_rects[k].node_idx && sp.live_rects[k].node_idx < end);
            if !contains_active && !cands[..cand_len].iter().any(|&(cid, _, _)| cid == p.node) {
                if cand_len >= MAX_PROMOTED_LIVE_RECTS { return AbsorbResult::Reject; }
                cands[cand_len] = (p.node, idx, end);
                cand_len += 1;
            }
        }
    }

    if unresolved_len > 0 {
        if cand_len > 1 {
            let prev = cands;
            let mut write = 0usize;
            for (a, &cand) in prev.iter().enumerate().take(cand_len) {
                if !prev.iter().enumerate().take(cand_len).any(|(b, &o)| b != a && o.1 <= cand.1 && cand.2 <= o.2) {
                    cands[write] = cand;
                    write += 1;
                }
            }
            cand_len = write;
        }
        if unresolved[..unresolved_len].iter().any(|&uidx| !cands[..cand_len].iter().any(|&(_, cs, ce)| cs <= uidx && uidx < ce)) {
            return AbsorbResult::Reject;
        }
    }

    let paint_changed = rt.scene.paint_changed();
    for &id in moved_slice {
        if !paint_changed.contains(&id) { return AbsorbResult::Reject; }
        if absorbed_ids[..absorbed_len].contains(&id) { continue; }
        if cand_len > 0 && let Some(&idx) = rt.tree.node_index.get(&id)
            && cands[..cand_len].iter().any(|&(_, cs, ce)| cs <= idx && idx < ce)
        {
            continue;
        }
        return AbsorbResult::Reject;
    }

    if cand_len > 0 {
        let mut ids = [NodeId(0); MAX_PROMOTED_LIVE_RECTS];
        for (dst, cand) in ids.iter_mut().zip(&cands).take(cand_len) { *dst = cand.0; }
        return AbsorbResult::Promote(ids, cand_len);
    }
    AbsorbResult::Ok(out)
}

/// Invalidates `PaintKeep` ancestor/subtree chains for moved `LiveRect` owners and rule-4 hidden
/// moved nodes, then clears `keep.moved`. Must run strictly after `committed == true`.
pub(super) fn commit_absorbed_live_changes(
    rt: &mut RuntimeCore, absorbed: &AbsorbedLiveChanges, next_wait_at: Option<f64>,
) {
    let cur_wake = rt.motion.raw_loop_wake().is_some().then_some(rt.paint.spatial.waiting_wake_at).flatten();
    rt.paint.spatial.waiting_wake_at = next_wait_at.map(|next_w| cur_wake.map_or(next_w, |cur| cur.min(next_w)));
    #[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
    if absorbed.moved_live_mask != 0 || absorbed.hidden_len > 0 {
        let live_len = rt.paint.spatial.live_rects.len().min(MAX_PROMOTED_LIVE_RECTS);
        let (mut ranges, mut rlen) = ([(0usize, 0usize); MAX_PROMOTED_LIVE_RECTS], 0usize);
        for (k, lr) in rt.paint.spatial.live_rects.iter().enumerate().take(live_len) {
            if (absorbed.moved_live_mask >> k) & 1 != 0 {
                ranges[rlen] = (lr.node_idx, lr.subtree_end);
                rlen += 1;
            }
        }
        if let Some(keep) = rt.paint.keep.get_mut() {
            let nodes = &rt.tree.nodes;
            for &(start, end) in &ranges[..rlen] {
                crate::runtime::paint::keep::cycle::fast::invalidate_keep_chain(nodes, &mut keep.recs, start, end);
            }
            for &(start, end) in &absorbed.hidden_ranges[..absorbed.hidden_len] {
                crate::runtime::paint::keep::cycle::fast::invalidate_keep_chain(nodes, &mut keep.recs, start, end);
            }
        }
    }
    if absorbed.any_changed && let Some(keep) = rt.paint.keep.get_mut() {
        keep.moved.clear();
    }
}
