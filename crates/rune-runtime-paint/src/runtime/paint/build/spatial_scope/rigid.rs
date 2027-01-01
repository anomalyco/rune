//! Lazy `SpatialKind::RigidTranslate` promotion, opening, coordinate rebasing, `SCAN_MOVED`
//! reconciliation, and baseline snapshotting (PM-3B).
//!
//! Promotes constant-size subtrees that translate rigidly during live-size motion (such as a
//! fixed-width side pane behind a widening/narrowing clip or centered `max_w` rows inside a
//! resizing scrollport) into integer-snapped `SpatialNode` container scopes inside `build()`.
//! Instances remain in frame-1 content-local coordinates so `PaintKeep` replays descendants in
//! place and GPU `DrawChunk` revisions stay unchanged (`0 B` at rest).

#![forbid(unsafe_code)]

use rune_motion::{Phase, Presented, Rect, prop};
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use rune_motion::{NodeId, RigidChildPose, Vec2, snap::grid};
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use rune_paint::NO_CLIP;
use rune_runtime::runtime::RuntimeCore;
use rune_runtime::runtime::paint::inh::{Inh, InhCold};
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use rune_runtime::runtime::paint::inh;
use rune_runtime::runtime::paint::spatial::{
    MAX_RIGID_TOTAL_CHILDREN, SpatialRigidChild, SpatialRigidScope, SpatialRigidState,
};
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use rune_runtime::runtime::paint::spatial::{
    MAX_PROMOTED_RIGID, PresentedVisualBits, SpatialEntry, SpatialKind, SpatialTree,
    has_nonzero_fade, rigid::has_spilled_rigid_ancestor,
};
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use rune_runtime::runtime::paint::state::pixel_snap as snap;

use super::super::pose;
use super::live_leaf;
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use crate::el::PaintContain;
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use crate::runtime::paint::PaintSlotExt;
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
use crate::runtime::paint::keep::{NONE, SCAN_CLEAN, SCAN_LAYOUT_CAND, SCAN_MOVED};

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
const WOBBLE_PX: f32 = 1.0 / 32.0 + 1e-4;
/// Strictly under half a 1/64 px `quantize_px` step so cached glyph masks keep their phase.
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
const GLYPH_WOBBLE_PX: f64 = 1.0 / 128.0 - 1e-6;
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
const RESTING_TRANSFORM_BITS: [u32; 5] = [0, 0, 1.0_f32.to_bits(), 1.0_f32.to_bits(), 0];
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
const RESTING_DRAW_BITS: u32 = 1.0_f32.to_bits();

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline(always)]
fn resting_visual_eq(rp: &RigidChildPose, b: &PresentedVisualBits, transform: [u32; 5]) -> bool {
    b.opacity == rp.opacity.to_bits()
        && b.blur == 0
        && b.radius == rp.radius.0.map(f32::to_bits)
        && b.fill == [rp.fill.r, rp.fill.g, rp.fill.b, rp.fill.a].map(f32::to_bits)
        && b.mask_inset == [0; 4]
        && b.mask_feather == [0; 4]
        && b.draw == RESTING_DRAW_BITS
        && b.flags == rp.flags
        && b.phase == 1
        && b.in_flow
        && transform == RESTING_TRANSFORM_BITS
}

/// Minimum subtree node count before a `prop::OFFSET` (`live_offset`) node is promoted into its
/// own `RigidTranslate` scope, keeping tiny 1–3 node knobs/badges off the 32-slot table.
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
const MIN_OFFSET_RIGID_SUBTREE: usize = 4;

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline(always)]
fn node_has_glyphs(n: &crate::runtime::types::Node, include_icons: bool) -> bool {
    n.text().is_some() || n.vis.grid.is_some() || (include_icons && n.vis.cold.get().is_some_and(|c| c.icon.is_some()))
}

/// Returns `true` when any descendant of `root` carries text or a terminal grid (plus icons when
/// `include_icons` is set) whose rasterized glyph phase depends on sub-pixel placement.
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
fn descendants_have_glyphs(tree: &crate::runtime::types::TreeState, root: usize, sub_len: usize, dense: bool, include_icons: bool) -> bool {
    let want = sub_len.saturating_sub(1);
    if want == 0 { return false; }
    if dense {
        let start = root.saturating_add(1);
        return (start..start.saturating_add(want)).any(|c| tree.get_node(c).is_some_and(|cn| node_has_glyphs(cn, include_icons)));
    }
    let mut walk = crate::runtime::paint::helpers::SameBandSubtree::descendants(tree, root);
    while let Some(c) = walk.next(tree) {
        if node_has_glyphs(tree.node(c), include_icons) { return true; }
    }
    false
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline]
fn scope_has_glyphs(tree: &crate::runtime::types::TreeState, root: usize, sub_len: usize, dense: bool) -> bool {
    node_has_glyphs(tree.node(root), true) || descendants_have_glyphs(tree, root, sub_len, dense, true)
}

/// Updates `SpatialRigidState::motion` and `offset_motion`, ticks quiet-frame TTLs down, and evicts
/// unmounted nodes.
#[inline]
pub(super) fn sync_rigid_frame(rt: &mut RuntimeCore) {
    let store = rt.scene.store();
    let offset_motion = store.has_active_or_touched_prop(prop::OFFSET.id) || store.has_active_or_touched_prop(prop::PRESENCE.id);
    let sp = &mut rt.paint.spatial;
    let live_resize_x = sp.live_resize_x;
    sp.rigid.sync_motion(live_resize_x, rt.frame.live_size_springs, rt.frame.live_layout_gen);
    sp.rigid.offset_motion = offset_motion;
    if !sp.rigid.promoted.is_empty() {
        let tree = &rt.tree;
        sp.rigid.promoted.retain(|p| tree.slot_of_id(p.id).is_some());
    }
}

/// Returns `true` when `try_spatial_pure_scroll` must fail closed because an active
/// `RigidTranslate` scope lacks side-table baselines or appeared in `scene.changed()`.
#[inline]
pub(super) fn pure_scroll_blocks_rigid(rt: &RuntimeCore, len: usize) -> bool {
    let sp = &rt.paint.spatial;
    if !sp.entries[1..len].iter().any(|e| e.is_rigid_translate()) { return false; }
    if sp.rigid.scopes.is_empty() { return true; }
    rt.scene.changed_ids().iter().any(|&id| sp.entries[1..len].iter().any(|e| e.is_rigid_translate() && e.node_id == id))
}

/// Iterates a `RigidTranslate` scope owner's descendant slots in same-band pre-order, using a
/// plain counter when the subtree is contiguous and `SameBandSubtree` when edits scattered it.
enum Below {
    Run(usize),
    Walk(crate::runtime::paint::helpers::SameBandSubtree),
}

impl Below {
    #[inline]
    fn new(tree: &crate::runtime::types::TreeState, rs: &SpatialRigidScope) -> Self {
        if rs.dense_preorder {
            Self::Run(rs.node_idx.saturating_add(1))
        } else {
            Self::Walk(crate::runtime::paint::helpers::SameBandSubtree::descendants(tree, rs.node_idx))
        }
    }

    #[inline]
    fn next(&mut self, tree: &crate::runtime::types::TreeState) -> Option<usize> {
        match self {
            Self::Run(at) => {
                let c = *at;
                *at += 1;
                Some(c)
            }
            Self::Walk(sub) => sub.next(tree),
        }
    }
}

/// Subtracts `d` (points) from node `i`'s unrounded `f64` scene origin before re-applying
/// `presented_snap`, avoiding ±0.5/64 px half-pixel flips when painting an offset scope at zero.
#[inline]
fn unoffset_rect(
    ctx: crate::runtime::motion::scene_access::SceneReadCtx<'_>,
    i: usize,
    id: rune_motion::NodeId,
    rect: Rect,
    d: [f64; 2],
) -> Rect {
    let ex = crate::runtime::motion::scene_access::exact_x_f64_at(ctx, i, id).unwrap_or(f64::from(rect.x));
    let ey = crate::runtime::motion::scene_access::exact_y_f64_at(ctx, i, id).unwrap_or(f64::from(rect.y));
    ctx.scene.presented_snap().snap_rect(Rect::new((ex - d[0]) as f32, (ey - d[1]) as f32, rect.w, rect.h))
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline]
fn centred_matches_plain(sp: snap::Rest, axis: usize, ra: f32, rb: f32) -> bool {
    snap::resting(sp, axis, (ra, rb)).is_none_or(|(lo, hi)| {
        let p_lo = snap::round(ra);
        lo == p_lo && hi == snap::round(rb).max(p_lo + 1.0)
    })
}

/// Returns `true` when node `i` uses unrebased `Scene` pose sources inside `RigidTranslate`.
#[inline]
pub(super) fn node_spills_active_rigid(rt: &RuntimeCore, i: usize) -> bool {
    let Some(rsid) = rt.paint.spatial.active_rigid_sid() else { return false; };
    let n = rt.tree.node(i);
    if let Some(rs) = rt.paint.spatial.rigid.scopes.iter().find(|rs| rs.sid == rsid && rs.offset_owned) {
        let is_frac = rt.paint.spatial.entries.get(usize::from(rsid)).is_some_and(|e| !e.snap_int[0]);
        if n.looping.is_some() || n.material.is_some() || ((n.scroll.is_some() || n.scroll_axes.x()) && (rs.node_idx == i || is_frac)) {
            return true;
        }
        if rt.paint.spatial.cur_outline_glide()
            && (n.vis.grid.is_some()
                || n.vis.cold.rare_extra_get().is_some_and(|e| e.font_smoothing.is_some()))
        {
            return true;
        }
        if !rt.text.draws_outline_glides()
            && rt.paint.spatial.entries.get(usize::from(rsid)).is_some_and(|e| !e.snap_int[0])
            && (n.text().is_some() || n.vis.grid.is_some())
        {
            return true;
        }
        let store = rt.scene.store();
        if rs.node_idx == i {
            return store.is_animating(n.id, prop::FRAME);
        }
        return store.is_animating(n.id, prop::FRAME)
            || store.is_animating(n.id, prop::OFFSET)
            || rt.scene_get(n.id, prop::OFFSET).is_some_and(|o| o.x != 0.0 || o.y != 0.0);
    }
    n.looping.is_some() || rt.scene_rest(n.id).is_some() || rt.scene_get(n.id, prop::OFFSET).is_some_and(|o| o.x != 0.0 || o.y != 0.0)
}

/// Rebases descendant `i`'s presented pose into the active enclosing `RigidTranslate` scope's
/// content-local frame. Returns `true` when `i` is inside an active `RigidTranslate` scope.
#[inline]
pub(super) fn rebase_active_rigid(rt: &RuntimeCore, i: usize, p: &mut Presented) -> bool {
    let sp = &rt.paint.spatial;
    let Some(rsid) = sp.active_rigid_sid() else { return false; };
    let Some(rs) = sp.rigid.scopes.iter().find(|rs| rs.sid == rsid) else { return false; };
    if rs.prev_scope_idx != u16::MAX
        && let Some(pr) = sp.rigid.prev_scopes.get(usize::from(rs.prev_scope_idx))
        && let Some(ch) = sp.rigid.prev_child(pr, i)
        && ch.reconciled && ch.valid && ch.node_id == p.node
    {
        p.rect = Rect::new(ch.base_rect[0], ch.base_rect[1], ch.base_rect[2], ch.base_rect[3]);
        (p.anchor.x, p.anchor.y) = (ch.base_anchor[0], ch.base_anchor[1]);
        return true;
    }
    let d = rs.delta_pt;
    if d[0] != 0.0 || d[1] != 0.0 {
        if rs.offset_owned {
            p.rect = unoffset_rect(rt.scene_ctx(), i, p.node, p.rect, d);
        } else {
            p.rect.x = (f64::from(p.rect.x) - d[0]) as f32;
            p.rect.y = (f64::from(p.rect.y) - d[1]) as f32;
        }
        p.anchor.x = (f64::from(p.anchor.x) - d[0]) as f32;
        p.anchor.y = (f64::from(p.anchor.y) - d[1]) as f32;
    }
    true
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline]
fn node_disallows_rigid(rt: &RuntimeCore, i: usize, id: NodeId, allow_own_offset: bool) -> bool {
    let n = rt.tree.node(i);
    n.has_live_rect() || n.scroll.is_some() || n.scroll_axes.x() || n.sticky.is_some()
        || n.growth.is_some() || n.looping.is_some() || n.above.is_some() || n.vis.has_surface()
        || n.vis.backdrop_blur > 0.0 || n.vis.effect.is_some() || n.vis.has_layer_affine()
        || n.vis.has_transform_3d() || n.vis_flags.no_pixel_snap() || n.vis_flags.cache()
        || n.vis.layer_opacity < 1.0 || n.static_scale != 1.0 || n.vis.uniform_scale_xy() != 1.0
        || n.scale_track() || n.handlers.get().is_some_and(|h| h.press_offset.is_some())
        || pose::size_frac(&rt.scene, n) != [None, None] || rt.paint.row_h_at(i) >= 0.0
        || (allow_own_offset && n.material.is_some())
        || (!allow_own_offset && rt.scene_get(id, prop::OFFSET).is_some_and(|o| o.x != 0.0 || o.y != 0.0))
        || n.vis.cold.get().is_some_and(|c| {
            matches!(c.paint_contain, Some(PaintContain::Origin(_)))
                || c.clip_in_scroll || c.no_offset_snap || c.hover_scale.is_some() || c.group_scale.is_some()
        })
        || (rt.tree.has_sticky && (rt.sticky_y_of(i).is_some() || rt.sticky_x_of(i).is_some()))
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline(always)]
fn overlaps_cull(r: [f32; 4], vp: [f32; 4]) -> bool {
    r[2] >= vp[0] - 2.0 && r[0] <= vp[2] + 2.0 && r[3] >= vp[1] - 2.0 && r[1] <= vp[3] + 2.0
}

#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[allow(clippy::too_many_arguments)]
#[inline]
fn fresh_rigid_scope(
    node_id: NodeId, node_idx: usize, subtree_len: usize, dense_preorder: bool, offset_owned: bool,
    parent_sid: u16, self_origin: bool, scale: f32, rect: Rect, anchor: [f32; 2],
    base_inh_d_pt: [f32; 2], base_rigid_pt: [f32; 2], base_layout_sz_pt: [f32; 2],
    parent_snap: Option<snap::Parent>, base_lo_px: [f32; 2], base_extent_px: [f32; 2],
    r_exact: [f32; 4], delta_pt: [f64; 2], delta_px: [f32; 2],
) -> SpatialRigidScope {
    SpatialRigidScope {
        sid: 0, parent_sid, prev_scope_idx: u16::MAX, self_origin, dense_preorder, offset_owned,
        node_id, node_idx, subtree_len, scale,
        base_pos_pt: [rect.x, rect.y], base_rect: [rect.x, rect.y, rect.w, rect.h],
        base_anchor: anchor, base_inh_d_pt, base_rigid_pt, base_layout_sz_pt,
        base_parent_snap: if self_origin { None } else { parent_snap },
        base_lo_px, base_extent_px,
        base_exact_span_px: [r_exact[2] - r_exact[0], r_exact[3] - r_exact[1]],
        base_bounds_px: [base_lo_px[0], base_lo_px[1], base_lo_px[0] + base_extent_px[0], base_lo_px[1] + base_extent_px[1]],
        delta_pt, delta_px, children_start: 0, children_len: 0,
    }
}

/// Stub when compiled without `retained-paint`.
#[cfg(not(any(feature = "retained-paint", any(test, feature = "test-helpers"))))]
#[allow(clippy::too_many_arguments)]
#[inline(always)]
pub(super) fn try_open_spatial_rigid_translate(
    _: &mut RuntimeCore, _: usize, _: &mut Presented, _: &mut Inh, _: &mut ([f32; 4], [f32; 4]),
    _: &mut Option<InhCold>, _: &[(usize, usize, usize)], _: bool, _: bool, _: f32,
) -> bool { false }

/// Opens a lazy `SpatialKind::RigidTranslate` container scope for `i` when eligible, hoisting
/// `pinh_clips` into `SpatialEntry::local_clip_px` and rebasing `p` to frame-1 content-local coords.
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn try_open_spatial_rigid_translate(
    rt: &mut RuntimeCore, i: usize, p: &mut Presented, pinh: &mut Inh,
    pinh_clips: &mut ([f32; 4], [f32; 4]), pcold_buf: &mut Option<InhCold>,
    layers: &[(usize, usize, usize)], is_flight: bool, raised: bool, s: f32,
) -> bool {
    if !rt.paint.spatial.frame_enabled || rt.paint.spatial.needs_retry { return false; }
    let id = rt.tree.node(i).id;
    let promoted = rt.paint.spatial.rigid.is_promoted(id);
    let off_pose = if promoted || rt.paint.spatial.rigid.offset_motion {
        super::rigid_offset::resolve_offset_pose(&rt.scene, id)
    } else {
        None
    };
    let (own_off_opt, off_anim, pres_off) = off_pose.map_or((None, false, false), |op| (Some(op.cur), op.anim, op.has_presence));
    let has_own_off = off_pose.is_some();
    if !promoted && !rt.paint.spatial.rigid.motion && !(rt.paint.spatial.rigid.offset_motion && has_own_off) {
        return false;
    }
    if rt.paint.spatial.is_spilled(id) { rt.paint.spatial.rigid.evict(id); return false; }
    let prev_pk = promoted.then(|| rt.paint.spatial.rigid.prev_scopes.iter().position(|ps| ps.node_id == id)).flatten();
    let is_offset_scope = has_own_off || prev_pk.is_some_and(|pk| rt.paint.spatial.rigid.prev_scopes[pk].offset_owned);
    if !is_offset_scope && has_spilled_rigid_ancestor(&rt.tree, &rt.paint.spatial.spilled_nodes, i) { if promoted { rt.paint.spatial.rigid.evict(id); } return false; }
    let clip_px = pinh_clips.1;
    if rt.paint.spatial.is_owner_of_top(i) || rt.paint.spatial.current_is_leaf()
        || rt.paint.spatial.active_rigid_sid().is_some() || !rt.paint.spatial.can_push()
        || pinh.clip_id == inh::CLIP_OVERFLOW || pinh_clips.0.map(f32::to_bits) != clip_px.map(f32::to_bits)
        || !(clip_px[2] > clip_px[0] && clip_px[3] > clip_px[1])
        || node_disallows_rigid(rt, i, id, is_offset_scope)
    {
        return false;
    }
    let n = rt.tree.node(i);
    let self_origin = n.vis.cold.get().is_some_and(|c| matches!(c.paint_contain, Some(PaintContain::SelfOrigin)));
    let worthy_leaf = n.text().is_some() || n.vis.cold.get().is_some_and(|c| c.icon.is_some());
    let cap_thin = !n.in_flow();
    let steps = pinh.snap_steps() || rt.reduced_motion || n.vis.cold.get().is_some_and(|c| c.motion_snaps);
    let gliding = is_offset_scope && off_anim && !steps;
    let pmod = *rt.paint.inh_mod_of(pinh);
    let pcold = *pcold_buf.as_ref().unwrap_or_else(|| rt.paint.inh_cold_of(pinh));
    // Atlas-mask text (e.g. macOS `FontSmoothing::On`, `DirectWrite`, `ClearType`) snaps gliding
    // `RigidTranslate` scopes to whole device pixels (matching scroll) so glyph masks keep their
    // exact rasterized phase and stay crisp while still moving off-thread during app stalls.
    let outline_glides = rt.text.draws_outline_glides();
    let frac_glide_endpoint = gliding && super::rigid_offset::has_frac_endpoint(off_pose, promoted, s);
    if gliding
        && (rt.host.renderer_kind.is_cpu()
            || frac_glide_endpoint
            || pcold.font_smoothing.is_some()
            || n.vis.grid.is_some()
            || n.vis.cold.rare_extra_get().is_some_and(|e| e.font_smoothing.is_some()))
    {
        if promoted { rt.paint.spatial.rigid.evict(id); }
        return false;
    }
    let inh_bad = if self_origin && !n.has_press_scale() && (!pcold.in_scroll || super::super::motion_cold::in_scroll_rest_fallback(rt.scene_ctx(), id, s).is_none()) {
        let mut pc_check = pcold;
        pc_check.clear_scroll_snap();
        pc_check.snap_offset = [0.0; 2];
        live_leaf::inh_disallows_live_rect(pinh, &pmod, &pc_check)
    } else {
        live_leaf::inh_disallows_live_rect(pinh, &pmod, &pcold)
    };
    let rest_bad = if is_offset_scope {
        (p.flags & rune_motion::flags::ANCESTOR_ANIMATED) != 0 || (!off_anim && rt.scene_rest(id).is_some())
    } else {
        rt.scene_rest(id).is_some()
    };
    if !layers.is_empty() || is_flight || raised || pinh.in_cache() || !rt.paint.row_dy.is_empty() || inh_bad
        || pcold.rounded.is_some() || has_nonzero_fade(pcold.paint_fade) || has_nonzero_fade(pcold.fade)
        || pcold.group_hidden || pcold.group_rect != inh::DEFAULT_GROUP_RECT
        || (!self_origin && pcold.snap_parent.is_some_and(|sp| sp.left_moving()))
        || (p.phase != Phase::Present && !(pres_off && matches!(p.phase, Phase::Entering | Phase::Exiting { .. }))) || p.blur != 0.0 || !(p.opacity >= 1.0)
        || !(p.opacity * pinh.opacity > 0.001) || !p.mask.is_none()
        || !live_leaf::is_identity_transform(p.transform)
        || !(p.rect.x.is_finite() && p.rect.y.is_finite() && p.rect.w > 0.0 && p.rect.h > 0.0
            && p.rect.w.is_finite() && p.rect.h.is_finite() && s.is_finite() && s > 0.0)
        || rt.scene.store().is_animating(id, prop::FRAME) || rest_bad
    {
        return false;
    }
    let (sub_len, dense) = {
        let k = rt.paint.keep.or_init();
        if k.on && k.end_nodes_gen == Some(rt.tree.nodes_gen()) && k.subtree_len.len() == rt.tree.slot_cap() {
            let sl = k.subtree_len.get(i).copied().unwrap_or(0) as usize;
            (sl, k.cur_subtree_dense(i, sl))
        } else {
            crate::runtime::paint::helpers::subtree_len_and_dense(&rt.tree, i)
        }
    };
    let has_atlas_text = gliding && !outline_glides
        && (rt.tree.node(i).text().is_some() || descendants_have_glyphs(&rt.tree, i, sub_len, dense, false));
    // Keep small step-snapped (`motion_snaps`) offset tracks off `RigidTranslate` so
    // `OffsetTrackSlot` can continue patching them in place during `loop_step` and quiet polls.
    // Also keep tiny non-presence atlas-text glides on the normal path so quantized `TextQuads`
    // sub-pixel phases, unsnapped inline images, and settled `PaintKeep` reuse stay intact.
    let allow_small_anim_offset = gliding
        && (!has_atlas_text || pres_off)
        && !rt.host.renderer_kind.is_cpu()
        && rt.paint.spatial.rigid.promoted.len() < MAX_PROMOTED_RIGID / 2;
    if sub_len == 0
        || (!promoted
            && if is_offset_scope {
                sub_len < MIN_OFFSET_RIGID_SUBTREE && !allow_small_anim_offset
            } else {
                sub_len <= 1 && !worthy_leaf
            })
    {
        return false;
    }
    let frac_glide = gliding && !has_atlas_text
        && !super::rigid_offset::descendants_have_scroll(&rt.tree, i, sub_len, dense);
    let (nw, nh) = rt.tree.geom(&rt.commit.layout).size(rt.tree.node(i));
    if !(nw > 0.0 && nh > 0.0 && nw.is_finite() && nh.is_finite()) {
        if promoted { rt.paint.spatial.rigid.evict(id); }
        return false;
    }
    let parent_sid = rt.paint.spatial.cur_sid();
    let rigid_snap = |rect: Rect, inh_d: [f32; 2], rigid_pt: [f32; 2], psnap: Option<snap::Parent>| {
        let rpx = if self_origin {
            [snap::quantize_px(grid(rect.x + inh_d[0], s) * s), snap::quantize_px(grid(rect.y + inh_d[1], s) * s)]
        } else {
            [snap::quantize_px(rigid_pt[0] * s), snap::quantize_px(rigid_pt[1] * s)]
        };
        live_leaf::snap_box_px(rect, inh_d, [nw, nh], rpx, if self_origin { None } else { psnap.map(|sp| sp.rest) }, s, cap_thin)
    };
    let inh_d = [pinh.dx, pinh.dy];
    let cull_vp = rt.paint.spatial.active_cull_vp(rt.paint.spatial.frame_vp);
    let (mut restore_snap, mut rebase_owner) = (None, None);
    let (off_pt, off_px, target_rect, target_anc) = if is_offset_scope {
        let o = own_off_opt.unwrap_or(Vec2::ZERO);
        if !(o.x.is_finite() && o.y.is_finite()) { return false; }
        let dpt = [f64::from(o.x), f64::from(o.y)];
        let dpx = if frac_glide { [o.x * s, o.y * s] } else { [snap::round(o.x * s), snap::round(o.y * s)] };
        if !(dpx[0].is_finite() && dpx[1].is_finite()) { return false; }
        let zr = unoffset_rect(rt.scene_ctx(), i, id, p.rect, dpt);
        let za = [(f64::from(p.anchor.x) - dpt[0]) as f32, (f64::from(p.anchor.y) - dpt[1]) as f32];
        (dpt, dpx, zr, za)
    } else {
        ([0.0; 2], [0.0; 2], p.rect, [p.anchor.x, p.anchor.y])
    };
    let check_offset_centred = |re: [f32; 4], psnap: Option<snap::Parent>| -> bool {
        if !is_offset_scope || self_origin { return true; }
        let Some(sp) = psnap else { return true; };
        let rpx = [snap::quantize_px(pinh.rigid[0] * s), snap::quantize_px(pinh.rigid[1] * s)];
        centred_matches_plain(sp.rest, 0, re[0] - rpx[0], re[2] - rpx[0])
            && centred_matches_plain(sp.rest, 1, re[1] - rpx[1], re[3] - rpx[1])
            && centred_matches_plain(sp.rest, 0, re[0] + off_px[0] - rpx[0], re[2] + off_px[0] - rpx[0])
            && centred_matches_plain(sp.rest, 1, re[1] + off_px[1] - rpx[1], re[3] + off_px[1] - rpx[1])
    };
    let mut scope = if let Some(pk) = prev_pk {
        let ps = rt.paint.spatial.rigid.prev_scopes[pk];
        let size_same = ((nw - ps.base_layout_sz_pt[0]) * s).abs() < 1e-3
            && ((nh - ps.base_layout_sz_pt[1]) * s).abs() < 1e-3
            && ((p.rect.w - ps.base_rect[2]) * s).abs() <= WOBBLE_PX
            && ((p.rect.h - ps.base_rect[3]) * s).abs() <= WOBBLE_PX;
        let base_same = !is_offset_scope
            || (((target_rect.x - ps.base_pos_pt[0]) * s).abs() <= WOBBLE_PX
                && ((target_rect.y - ps.base_pos_pt[1]) * s).abs() <= WOBBLE_PX);
        if !size_same || !base_same || ps.offset_owned != is_offset_scope || ps.self_origin != self_origin
            || pinh.dx.to_bits() != ps.base_inh_d_pt[0].to_bits()
            || pinh.dy.to_bits() != ps.base_inh_d_pt[1].to_bits()
            || (!self_origin && pinh.rigid.map(f32::to_bits) != ps.base_rigid_pt.map(f32::to_bits))
        {
            rt.paint.spatial.rigid.evict(id);
            return false;
        }
        let Some((cur_lo, cur_ext, cur_re)) = rigid_snap(target_rect, inh_d, pinh.rigid, ps.base_parent_snap) else { return false; };
        let vis_re = [cur_re[0] + off_px[0], cur_re[1] + off_px[1], cur_re[2] + off_px[0], cur_re[3] + off_px[1]];
        if !overlaps_cull(vis_re, cull_vp) { return false; }
        if !check_offset_centred(cur_re, ps.base_parent_snap) { rt.paint.spatial.rigid.evict(id); return false; }
        let ext_ok = if self_origin || is_offset_scope {
            cur_ext == ps.base_extent_px
                && (cur_re[2] - cur_re[0] - ps.base_exact_span_px[0]).abs() <= WOBBLE_PX
                && (cur_re[3] - cur_re[1] - ps.base_exact_span_px[1]).abs() <= WOBBLE_PX
        } else {
            (cur_ext[0] - ps.base_extent_px[0]).abs() <= 1.0 && (cur_ext[1] - ps.base_extent_px[1]).abs() <= 1.0
        };
        if !ext_ok { rt.paint.spatial.rigid.evict(id); return false; }
        if ps.parent_sid == parent_sid && ps.node_idx == i && ps.subtree_len == sub_len && ps.dense_preorder == dense
            && ps.scale.to_bits() == s.to_bits() && pk < usize::from(u16::MAX)
        {
            let (delta_pt, delta_px) = if is_offset_scope {
                (off_pt, off_px)
            } else {
                ([f64::from(p.rect.x) - f64::from(ps.base_pos_pt[0]), f64::from(p.rect.y) - f64::from(ps.base_pos_pt[1])],
                 [cur_lo[0] - ps.base_lo_px[0], cur_lo[1] - ps.base_lo_px[1]])
            };
            if !(delta_pt[0].is_finite() && delta_pt[1].is_finite() && delta_px[0].is_finite() && delta_px[1].is_finite()) { return false; }
            let (sf, wf) = (f64::from(s), f64::from(WOBBLE_PX));
            // Layout scopes slide by integer `delta_px`; evict glyph-bearing scopes on fractional
            // shifts so text and icons repaint at their true sub-pixel phase instead of resting off.
            if !is_offset_scope && !self_origin
                && ((delta_pt[0] * sf - f64::from(delta_px[0])).abs() > GLYPH_WOBBLE_PX
                    || (delta_pt[1] * sf - f64::from(delta_px[1])).abs() > GLYPH_WOBBLE_PX)
                && scope_has_glyphs(&rt.tree, i, sub_len, dense)
            {
                rt.paint.spatial.rigid.evict(id);
                return false;
            }
            if rt.paint.spatial.rigid.motion || off_anim || delta_pt != ps.delta_pt { rt.paint.spatial.rigid.refresh_ttl(id, sub_len as u32); }
            if !self_origin && pcold.snap_parent != ps.base_parent_snap { restore_snap = Some(ps.base_parent_snap); }
            let anc_ok = ((f64::from(p.anchor.x) - f64::from(ps.base_anchor[0]) - delta_pt[0]) * sf).abs() <= wf
                && ((f64::from(p.anchor.y) - f64::from(ps.base_anchor[1]) - delta_pt[1]) * sf).abs() <= wf;
            let next_anc = if anc_ok { ps.base_anchor } else { [(f64::from(p.anchor.x) - delta_pt[0]) as f32, (f64::from(p.anchor.y) - delta_pt[1]) as f32] };
            rebase_owner = Some((ps.base_rect, next_anc));
            SpatialRigidScope { sid: 0, prev_scope_idx: pk as u16, delta_pt, delta_px, children_start: 0, children_len: 0, ..ps }
        } else {
            if !rt.paint.spatial.rigid.motion && !(is_offset_scope && (off_anim || has_own_off)) { return false; }
            rt.paint.spatial.rigid.refresh_ttl(id, sub_len as u32);
            if is_offset_scope { rebase_owner = Some(([target_rect.x, target_rect.y, target_rect.w, target_rect.h], target_anc)); }
            fresh_rigid_scope(id, i, sub_len, dense, is_offset_scope, parent_sid, self_origin, s, target_rect, target_anc, inh_d, pinh.rigid, [nw, nh], pcold.snap_parent, cur_lo, cur_ext, cur_re, off_pt, off_px)
        }
    } else {
        let Some((base_lo, base_ext, r_exact)) = rigid_snap(target_rect, inh_d, pinh.rigid, pcold.snap_parent) else { return false; };
        let vis_re = [r_exact[0] + off_px[0], r_exact[1] + off_px[1], r_exact[2] + off_px[0], r_exact[3] + off_px[1]];
        if !overlaps_cull(vis_re, cull_vp) { return false; }
        if !check_offset_centred(r_exact, pcold.snap_parent) {
            if promoted { rt.paint.spatial.rigid.evict(id); }
            return false;
        }
        let k = rt.paint.keep.or_init();
        let clean_in_parent = k.on && k.scan_flag(i, SCAN_CLEAN);
        let shifted = (is_offset_scope && off_anim && !clean_in_parent) || {
            let o = if k.on { k.old.get(i).copied().unwrap_or(NONE) as usize } else { NONE as usize };
            (o != NONE as usize && rt.paint.spatial.prev_sid_of(o) == parent_sid)
                .then(|| k.drawn.get(o).copied()).flatten()
                .is_some_and(|d| {
                    d[0].is_finite() && d[1].is_finite() && d[2] > 0.0 && d[3] > 0.0
                        && ((grid(nw, s) - d[2]) * s).abs() <= WOBBLE_PX && ((grid(nh, s) - d[3]) * s).abs() <= WOBBLE_PX
                        && ((p.rect.w - nw) * s).abs() <= WOBBLE_PX && ((p.rect.h - nh) * s).abs() <= WOBBLE_PX
                        && {
                            let (dx, dy) = (f64::from((p.rect.x + pinh.dx) - d[0]) * f64::from(s), f64::from((p.rect.y + pinh.dy) - d[1]) * f64::from(s));
                            (dx.abs() >= 1.0 / 128.0 || dy.abs() >= 1.0 / 128.0)
                                && (is_offset_scope || self_origin
                                    || ((dx - dx.round()).abs() <= GLYPH_WOBBLE_PX && (dy - dy.round()).abs() <= GLYPH_WOBBLE_PX)
                                    || !scope_has_glyphs(&rt.tree, i, sub_len, dense))
                        }
                })
        };
        if !promoted {
            if !shifted || !rt.paint.spatial.rigid.promote(id, sub_len as u32) { return false; }
        } else if (rt.paint.spatial.rigid.motion || off_anim) && shifted {
            rt.paint.spatial.rigid.refresh_ttl(id, sub_len as u32);
        } else {
            // Closed last frame and not shifting now: avoid reopening inside a clean `PaintKeep` ancestor.
            if !rt.paint.spatial.rigid.motion && !off_anim { rt.paint.spatial.rigid.evict(id); }
            return false;
        }
        if is_offset_scope { rebase_owner = Some(([target_rect.x, target_rect.y, target_rect.w, target_rect.h], target_anc)); }
        fresh_rigid_scope(id, i, sub_len, dense, is_offset_scope, parent_sid, self_origin, s, target_rect, target_anc, inh_d, pinh.rigid, [nw, nh], pcold.snap_parent, base_lo, base_ext, r_exact, off_pt, off_px)
    };
    if rt.paint.spatial.rigid.scopes.len() >= MAX_PROMOTED_RIGID { return false; }
    let next_sid = rt.paint.spatial.entries.len().max(1) as u16;
    scope.sid = next_sid;
    let pe = rt.paint.spatial.entries.get(usize::from(parent_sid)).copied().unwrap_or(SpatialEntry::IDENTITY);
    let entry = SpatialEntry {
        parent: parent_sid, node_id: id, node_idx: i, kind: SpatialKind::RigidTranslate,
        snap_int: [!frac_glide, !frac_glide], outline_glide: (frac_glide && outline_glides) || pe.outline_glide, pixel_locked_y: pe.pixel_locked_y,
        offset_pt: scope.delta_pt, local_clip_px: clip_px, own_bounds_px: scope.base_bounds_px,
        opacity: 1.0, ..SpatialEntry::IDENTITY
    };
    rt.paint.spatial.rigid.scopes.push(scope);
    let Some(sid) = rt.paint.spatial.push_entry(entry, s) else {
        rt.paint.spatial.rigid.scopes.pop();
        return false;
    };
    debug_assert_eq!(sid, next_sid);
    rt.paint.spatial.active_stack.push((i, sid));
    if let Some((rect, anc)) = rebase_owner {
        p.rect = Rect::new(rect[0], rect[1], rect[2], rect[3]);
        (p.anchor.x, p.anchor.y) = (anc[0], anc[1]);
    }
    if let Some(base_sp) = restore_snap { pcold_buf.get_or_insert(pcold).snap_parent = base_sp; }
    *pinh_clips = (NO_CLIP, NO_CLIP);
    pinh.clip_id = inh::CLIP_DEFAULT;
    true
}

/// Clears `SCAN_MOVED` and marks `SpatialRigidChild::reconciled` on descendants inside prior-frame
/// `RigidTranslate` scopes whose layout size, non-position visuals, and live-track fingerprints
/// stayed unchanged while translating rigidly by the owner's `delta_pt`. Runs inside `keep_begin`
/// right after `k.moved` is stamped (using `SCAN_CLEAN` as a temporary zero-alloc scratch bit).
#[cfg(any(feature = "retained-paint", any(test, feature = "test-helpers")))]
#[inline(never)]
pub(crate) fn reconcile_rigid_scopes(rt: &mut RuntimeCore, n: usize, same_topo: bool) {
    const FROM_SCENE: u8 = SCAN_CLEAN;
    let s = rt.env.scale;
    if !same_topo || !(s.is_finite() && s > 0.0) || n == 0 { return; }
    let (paint_changed, store) = (rt.scene.paint_changed(), rt.scene.store());
    let (geom, tree) = (rt.tree.geom(&rt.commit.layout), &rt.tree);
    let origin_moved = &rt.paint.origin_moved;
    let SpatialTree { rigid, prev_node_sid, spilled_nodes, .. } = &mut rt.paint.spatial;
    let SpatialRigidState { prev_scopes, prev_children, promoted, from_scene_scratch, .. } = rigid;
    if prev_scopes.is_empty() { return; }
    let k = rt.paint.keep.or_insert();
    if k.scan_flags.len() < n { return; }
    let (scan_flags, prev_seen, prev_inh) = (&mut k.scan_flags, &k.seen, &k.inh);
    from_scene_scratch.clear();
    let has_implicit = tree.implicit_static_count() != 0 && tree.topo_is_synced();
    for id in paint_changed.iter().chain(origin_moved.iter()) {
        if let Some(idx) = tree.slot_of_id(*id) && idx < n {
            debug_assert!(u32::try_from(idx).is_ok());
            let was = (scan_flags[idx] & FROM_SCENE) != 0;
            scan_flags[idx] |= FROM_SCENE;
            from_scene_scratch.push(idx as u32);
            if has_implicit && !was && tree.first_present_child(idx).is_some() {
                let mut cursor = tree.walk_present_from_skip(idx);
                while let Some(c) = cursor.next() {
                    if c == idx { continue; }
                    if c >= n || !tree.node(c).is_implicit_static() || (scan_flags[c] & FROM_SCENE) != 0 {
                        cursor.skip_subtree(c);
                        continue;
                    }
                    scan_flags[c] |= FROM_SCENE;
                    from_scene_scratch.push(c as u32);
                }
            }
        }
    }
    let (wf, sf) = (f64::from(WOBBLE_PX), f64::from(s));
    let mut origins = pose::PresentedOriginStack::new();
    for rs in prev_scopes.iter() {
        let want = rs.subtree_len.saturating_sub(1);
        let cs = rs.children_start as usize;
        let in_bounds = if rs.dense_preorder {
            rs.node_idx.saturating_add(1).saturating_add(want) <= n
        } else {
            rs.node_idx < n && tree.topo_is_synced()
        };
        if !in_bounds || want == 0 || rs.children_len as usize != want || cs.saturating_add(want) > prev_children.len() { continue; }
        for ch in &mut prev_children[cs..cs + want] { ch.reconciled = false; }
        if rs.scale.to_bits() != s.to_bits() || tree.get_node(rs.node_idx).is_none_or(|rn| rn.id != rs.node_id)
            || !promoted.iter().any(|p| p.id == rs.node_id && p.ttl > 0)
            || spilled_nodes.iter().any(|sp| sp.id == rs.node_id && sp.ttl > 0)
            || (!rs.offset_owned && has_spilled_rigid_ancestor(tree, spilled_nodes, rs.node_idx))
        { continue; }
        let Some(op) = origins.get_rigid(crate::runtime::motion::scene_access::SceneReadCtx::from_geom(tree, geom, &rt.scene), rs.node_idx, rs.node_id, None, true) else { continue; };
        let (onw, onh) = geom.size(tree.node(rs.node_idx));
        if !(((onw - rs.base_layout_sz_pt[0]) * s).abs() < 1e-3 && ((onh - rs.base_layout_sz_pt[1]) * s).abs() < 1e-3
            && ((op.rect.w - rs.base_rect[2]) * s).abs() <= WOBBLE_PX && ((op.rect.h - rs.base_rect[3]) * s).abs() <= WOBBLE_PX)
        { continue; }
        let d = if rs.offset_owned {
            if store.is_animating(rs.node_id, prop::FRAME) { continue; }
            let o = super::rigid_offset::current_total_offset(&rt.scene, rs.node_id);
            if !(o.x.is_finite() && o.y.is_finite()) { continue; }
            let d = [f64::from(o.x), f64::from(o.y)];
            if ((f64::from(op.rect.x) - d[0] - f64::from(rs.base_pos_pt[0])) * sf).abs() > wf
                || ((f64::from(op.rect.y) - d[1] - f64::from(rs.base_pos_pt[1])) * sf).abs() > wf
            { continue; }
            d
        } else {
            [f64::from(op.rect.x) - f64::from(rs.base_pos_pt[0]), f64::from(op.rect.y) - f64::from(rs.base_pos_pt[1])]
        };
        if !d[0].is_finite() || !d[1].is_finite() { continue; }
        if !rs.offset_owned && !rs.self_origin
            && ((d[0] * sf - (d[0] * sf).round()).abs() > GLYPH_WOBBLE_PX
                || (d[1] * sf - (d[1] * sf).round()).abs() > GLYPH_WOBBLE_PX)
            && scope_has_glyphs(tree, rs.node_idx, rs.subtree_len, rs.dense_preorder)
        { continue; }
        let mut below = Below::new(tree, rs);
        for rel in 0..want {
            let Some(c) = below.next(tree) else { break; };
            if c >= n { continue; }
            let ch = &mut prev_children[cs + rel];
            let cn = tree.node(c);
            let flags = scan_flags[c];
            if !ch.valid || ch.node_id != cn.id || cn.hidden() || cn.vis_flags.no_pixel_snap() || prev_inh.get(c).is_some_and(|h| h.snap_off())
                || (flags & SCAN_LAYOUT_CAND) != 0 || ((flags & SCAN_MOVED) != 0 && (flags & FROM_SCENE) == 0)
                || !prev_seen.get(c).copied().unwrap_or(false) || prev_node_sid.get(c).copied().unwrap_or(0) == 0
            { continue; }
            let Some(rp) = origins.get_rigid(crate::runtime::motion::scene_access::SceneReadCtx::from_geom(tree, geom, &rt.scene), c, cn.id, cn.parent(), crate::runtime::paint::helpers::tree_has_child(tree, c)) else { continue; };
            if (rp.has_rest && !rs.offset_owned) || (rs.offset_owned && store.is_animating(cn.id, prop::FRAME)) { continue; }
            let (cnw, cnh) = geom.size(cn);
            if !(((cnw - ch.base_layout_sz_pt[0]) * s).abs() < 1e-3 && ((cnh - ch.base_layout_sz_pt[1]) * s).abs() < 1e-3) { continue; }
            let tol = if !rs.offset_owned && node_has_glyphs(cn, true) { GLYPH_WOBBLE_PX } else { wf };
            let pose_ok = |rect: Rect, anchor: Vec2| {
                f64::from(((rect.w - ch.base_rect[2]) * s).abs()) <= tol && f64::from(((rect.h - ch.base_rect[3]) * s).abs()) <= tol
                    && ((f64::from(rect.x) - f64::from(ch.base_rect[0]) - d[0]) * sf).abs() <= tol
                    && ((f64::from(rect.y) - f64::from(ch.base_rect[1]) - d[1]) * sf).abs() <= tol
                    && ((f64::from(anchor.x) - f64::from(ch.base_anchor[0]) - d[0]) * sf).abs() <= tol
                    && ((f64::from(anchor.y) - f64::from(ch.base_anchor[1]) - d[1]) * sf).abs() <= tol
            };
            let matches = if rp.is_resting {
                pose_ok(rp.rect, rp.anchor) && resting_visual_eq(&rp, &ch.visual, ch.transform) && (rp.opacity > 0.001) == ch.visible
            } else if let Some(cp) = crate::runtime::motion::scene_access::presented_at(crate::runtime::motion::scene_access::SceneReadCtx::from_geom(tree, geom, &rt.scene), c, cn.id) {
                pose_ok(cp.rect, cp.anchor)
                    && live_leaf::visual_eq_except_size(&live_leaf::visual_bits(&cp), &ch.visual)
                    && live_leaf::transform_bits(cp.transform) == ch.transform
                    && (cp.opacity > 0.001) == ch.visible
            } else { false };
            if !matches { continue; }
            let (animating, tracks_fp) = store.node_animating_and_fingerprint_except(cn.id, prop::FRAME.id);
            if animating || tracks_fp != ch.tracks_fp { continue; }
            ch.reconciled = true;
            scan_flags[c] &= !SCAN_MOVED;
        }
    }
    for idx in from_scene_scratch.drain(..) { scan_flags[idx as usize] &= !FROM_SCENE; }
}

/// Snapshots descendant baselines for every active `RigidTranslate` scope at the end of `build()`,
/// carrying forward frame-1 baselines verbatim for reconciled descendants to prevent drift.
pub(super) fn snapshot_rigid_scopes(rt: &mut RuntimeCore, s: f32) {
    let scope_len = rt.paint.spatial.rigid.scopes.len();
    if scope_len == 0 { return; }
    let (n_nodes, tree, geom, store) = (rt.tree.slot_cap(), &rt.tree, rt.tree.geom(&rt.commit.layout), rt.scene.store());
    let (valid_scale, seen, inh_scratch, sp) = (s.is_finite() && s > 0.0, &rt.paint.seen, &rt.paint.inh_scratch, &mut rt.paint.spatial);
    let cur_node_sid = &sp.cur_node_sid;
    let SpatialRigidState { scopes, prev_scopes, children, prev_children, child_at, .. } = &mut sp.rigid;
    child_at.clear();
    let mut origins = pose::PresentedOriginStack::new();
    for k in 0..scope_len {
        let rs = scopes[k];
        let start = children.len() as u32;
        let raw_want = rs.subtree_len.saturating_sub(1);
        let in_bounds = if rs.dense_preorder {
            rs.node_idx.saturating_add(1).saturating_add(raw_want) <= n_nodes
        } else {
            rs.node_idx < n_nodes && tree.topo_is_synced()
        };
        let want = if in_bounds { raw_want } else { 0 };
        if !valid_scale || want == 0 || children.len().saturating_add(want) > MAX_RIGID_TOTAL_CHILDREN {
            (scopes[k].children_start, scopes[k].children_len) = (start, 0);
            continue;
        }
        let prev_slice = (rs.prev_scope_idx != u16::MAX)
            .then(|| prev_scopes.get(usize::from(rs.prev_scope_idx)).copied()).flatten()
            .filter(|pr| pr.node_id == rs.node_id && pr.node_idx == rs.node_idx && pr.subtree_len == rs.subtree_len && pr.dense_preorder == rs.dense_preorder && pr.children_len as usize == want)
            .and_then(|pr| prev_children.get(pr.children_start as usize..pr.children_start as usize + want));
        let d = rs.delta_pt;
        if !rs.dense_preorder && child_at.len() < n_nodes {
            child_at.resize(n_nodes, 0);
        }
        origins.clear();
        let mut seeded = false;
        let mut below = Below::new(tree, &rs);
        for rel in 0..want {
            let Some(c) = below.next(tree) else { break; };
            if !rs.dense_preorder && let Some(slot) = child_at.get_mut(c) {
                *slot = start + rel as u32 + 1;
            }
            let cn = tree.node(c);
            if inh_scratch.get(c).is_some_and(|h| h.snap_off()) { children.push(SpatialRigidChild::INVALID); continue; }
            if let Some(prev) = prev_slice && prev[rel].reconciled && prev[rel].valid && prev[rel].node_id == cn.id {
                children.push(SpatialRigidChild { reconciled: false, ..prev[rel] });
                continue;
            }
            let was_seen = seen.get(c).copied().unwrap_or(false) && cur_node_sid.get(c).copied().unwrap_or(0) != 0;
            let Some(cp) = (was_seen && !cn.hidden() && !cn.vis_flags.no_pixel_snap()).then(|| {
                if !seeded && tree.get_node(rs.node_idx).is_some_and(|rn| rn.id == rs.node_id) {
                    seeded = true;
                    origins.warm(crate::runtime::motion::scene_access::SceneReadCtx::new(tree, &rt.commit.layout, &rt.scene), rs.node_idx, rs.node_id, None);
                }
                origins.get(crate::runtime::motion::scene_access::SceneReadCtx::new(tree, &rt.commit.layout, &rt.scene), c, cn.id, cn.parent(), crate::runtime::paint::helpers::tree_has_child(tree, c))
            }).flatten() else {
                children.push(SpatialRigidChild::INVALID);
                continue;
            };
            if cp.phase != Phase::Present || !(cp.rect.x.is_finite() && cp.rect.y.is_finite() && cp.rect.w.is_finite() && cp.rect.h.is_finite()) {
                children.push(SpatialRigidChild::INVALID);
                continue;
            }
            let (cnw, cnh) = geom.size(cn);
            children.push(SpatialRigidChild {
                node_id: cn.id, valid: true, reconciled: false, visible: cp.opacity > 0.001,
                base_rect: if rs.offset_owned && (d[0] != 0.0 || d[1] != 0.0) {
                    let zr = unoffset_rect(crate::runtime::motion::scene_access::SceneReadCtx::new(tree, &rt.commit.layout, &rt.scene), c, cn.id, cp.rect, d);
                    [zr.x, zr.y, zr.w, zr.h]
                } else {
                    [(f64::from(cp.rect.x) - d[0]) as f32, (f64::from(cp.rect.y) - d[1]) as f32, cp.rect.w, cp.rect.h]
                },
                base_anchor: [(f64::from(cp.anchor.x) - d[0]) as f32, (f64::from(cp.anchor.y) - d[1]) as f32],
                base_layout_sz_pt: [cnw, cnh],
                visual: live_leaf::visual_bits(&cp),
                transform: live_leaf::transform_bits(cp.transform),
                tracks_fp: store.node_tracks_fingerprint_except(cn.id, prop::FRAME.id),
            });
        }
        (scopes[k].children_start, scopes[k].children_len) = (start, (children.len() as u32) - start);
    }
}
