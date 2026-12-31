//! Folded presence-blur turn hoisting and Frame-1 presence-blur cohort reservation.
//!
//! When a node animates `Transition::scale` alongside `Transition::opacity` and `Transition::blur`,
//! `gpu_presence_scale` keeps its descendants at resting `sc = 1.0` (`ScaleMotion::Still`) while
//! this module folds `opacity` and `blur` onto the single hoisted `turned_layer_idx` marker so
//! `PaintKeep` holds, text stays on the glyph atlas, `drop_shadow` children hit `drop_shadow.cache`,
//! and `BlurAtlas` caches the sharp capture across pure scale / opacity / σ frames.
//!
//! During `RuntimeCore::build()`, `record_presence_blur_cohort_node` also records every
//! viewport-visible `Entering`/`Exiting` node whose transition carries `blur > 0.0` — including
//! staggered nodes still delayed at `p.opacity == 0.0` — so Frame 1 packs the entire cohort into a
//! single atlas allocation with zero mid-entrance reallocations.

use crate::render::{BlurCohortSlot, Instance, NO_CLIP};
use crate::runtime::types::TreeState;
use crate::runtime::paint::intersect;

/// Folds `opacity` (and presence `blur` when `gpu_presence_k.is_some()`) onto the already-opened
/// `turned_layer_idx` marker when no incompatible layer feature requires a separate inner layer.
/// Returns `true` when folded (suppressing emission of a second nested layer scope).
#[allow(clippy::too_many_arguments)]
#[inline]
#[doc(hidden)] pub fn try_fold_turn_layer(
    instances: &mut [Instance],
    layers: &[(usize, usize, usize)],
    i: usize,
    skip_paint: bool,
    isolate: bool,
    gpu_presence_k: Option<f32>,
    p_blur: f32,
    blur_px: f32,
    opacity: f32,
    non_opacity_except_blur: bool,
    effect_emitted: bool,
    blur_hole: Option<f32>,
    has_rounded: bool,
    has_fade: bool,
    turned_layer_idx: Option<usize>,
) -> bool {
    if skip_paint
        || !isolate
        || non_opacity_except_blur
        || effect_emitted
        || blur_hole.is_some()
        || has_fade
    {
        return false;
    }
    let Some(t_idx) = turned_layer_idx else {
        return false;
    };
    if p_blur > 0.0 {
        if gpu_presence_k.is_none() {
            return false;
        }
        // Presence-blur folding accepts a drop-shadow layer opened directly inside `turned_layer_idx`
        // (and leaves `own_round` active for inner content) so the hoisted `BlurAtlas` marker
        // wraps the entire resting card at `sc = 1.0`.
        if !layers.iter().any(|&(owner, idx, _)| owner == i && idx == t_idx) {
            return false;
        }
        instances[t_idx].fill[3] = opacity.clamp(0.0, 1.0);
        instances[t_idx].params[2] = blur_px;
        return true;
    }
    if has_rounded {
        return false;
    }
    if layers.last().is_some_and(|&(owner, idx, _)| owner == i && idx == t_idx) {
        instances[t_idx].fill[3] = opacity.clamp(0.0, 1.0);
        return true;
    }
    false
}

/// Records a [`BlurCohortSlot`] reservation for node `i` when it is currently in an active
/// `Entering`/`Exiting` presence transition carrying `blur > 0.0` (including delayed nodes
/// waiting at `p.opacity == 0.0`) and its resting padded bounds intersect the viewport,
/// walking present descendants via `SlotTopo` when synchronized (skipping retained exiting tails).
#[inline]
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime::paint) fn record_presence_blur_cohort_tree(
    cohort: &mut Vec<BlurCohortSlot>,
    tree: &TreeState,
    scene: &rune_motion::Scene,
    enabled: bool,
    i: usize,
    raw_edges: [f32; 4],
    pinh_scale: f32,
    anchor: [f32; 2],
    anchor_to: [f32; 2],
    clip: [f32; 4],
    vp: [f32; 4],
    s: f32,
    cur_blur_pt: f32,
) {
    if !enabled {
        return;
    }
    let max_blur_pt = scene.active_presence_blur(tree.node(i).id);
    if !(max_blur_pt > 0.0 && max_blur_pt.is_finite()) {
        return;
    }
    record_presence_blur_cohort_cold(
        cohort,
        tree,
        i,
        raw_edges,
        pinh_scale,
        anchor,
        anchor_to,
        clip,
        vp,
        s,
        max_blur_pt,
        cur_blur_pt,
    );
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn record_presence_blur_cohort_cold(
    cohort: &mut Vec<BlurCohortSlot>,
    tree: &TreeState,
    i: usize,
    raw_edges: [f32; 4],
    pinh_scale: f32,
    anchor: [f32; 2],
    anchor_to: [f32; 2],
    clip: [f32; 4],
    vp: [f32; 4],
    s: f32,
    max_blur_pt: f32,
    cur_blur_pt: f32,
) {
    let rest_pt = if (pinh_scale - 1.0).abs() > 1e-5 || anchor != anchor_to {
        [
            anchor_to[0] + (raw_edges[0] - anchor[0]) * pinh_scale,
            anchor_to[1] + (raw_edges[1] - anchor[1]) * pinh_scale,
            anchor_to[0] + (raw_edges[2] - anchor[0]) * pinh_scale,
            anchor_to[1] + (raw_edges[3] - anchor[1]) * pinh_scale,
        ]
    } else {
        raw_edges
    };
    let eff_scale = pinh_scale * s;
    let halo = (3.0 * max_blur_pt * eff_scale).ceil();
    let [mut bl, mut bt, mut br, mut bb] = [0.0f32; 4];
    let mut add_shadows = |node_idx: usize| {
        let m = tree.node(node_idx);
        for (k, sh) in m.vis.shadows.iter().enumerate() {
            if sh.inset {
                continue;
            }
            let ox = sh.x * eff_scale;
            let oy = sh.y * eff_scale;
            if m.vis.shadow_is_alpha_cast(k) {
                let pad = (3.0 * sh.blur.max(0.0) * eff_scale * 0.5).ceil();
                bl = bl.max((-ox).max(0.0) + pad);
                bt = bt.max((-oy).max(0.0) + pad);
                br = br.max(ox.max(0.0) + pad);
                bb = bb.max(oy.max(0.0) + pad);
            } else {
                let reach = (sh.blur.max(0.0) * 1.5 + sh.spread.max(0.0)) * eff_scale;
                bl = bl.max((reach - ox).max(0.0));
                bt = bt.max((reach - oy).max(0.0));
                br = br.max((reach + ox).max(0.0));
                bb = bb.max((reach + oy).max(0.0));
            }
        }
    };
    add_shadows(i);
    if tree.topo_is_synced() {
        if tree.is_present(i) {
            let mut cur = tree.walk_preorder_skip(i);
            while let Some(j) = cur.next() {
                if tree.is_exiting(j) {
                    cur.skip_subtree(j);
                    continue;
                }
                if j != i {
                    add_shadows(j);
                }
            }
        }
    } else if tree.is_present(i) {
        let cap = tree.slot_cap();
        let mut j = i + 1;
        while j < cap {
            if tree.is_alive(j) {
                if !tree.contains_descendant(i, j) { break; }
                if tree.is_present(j) { add_shadows(j); }
            }
            j += 1;
        }
    }
    // Include the 1 px AA quad expansion (`GROW_RECT_PAD` / `GROW_FLAT`) added by
    // `Instance::layer_bounds_non_scope` so Frame-1 resting tiles match their cohort slot
    // without overflowing by 1 px on each side.
    const QUAD_AA_PAD: f32 = 1.0;
    let mut e = [
        (rest_pt[0] * s - bl - QUAD_AA_PAD - halo).floor(),
        (rest_pt[1] * s - bt - QUAD_AA_PAD - halo).floor(),
        (rest_pt[2] * s + br + QUAD_AA_PAD + halo).ceil(),
        (rest_pt[3] * s + bb + QUAD_AA_PAD + halo).ceil(),
    ];
    let c = if clip == NO_CLIP { vp } else { intersect(clip, vp) };
    if !(c[2] > c[0] && c[3] > c[1]) {
        return;
    }
    if e[2] <= c[0] || e[0] >= c[2] || e[3] <= c[1] || e[1] >= c[3] {
        return;
    }
    e = [
        e[0].max((c[0] - halo).floor()).max((-halo).floor()),
        e[1].max((c[1] - halo).floor()).max((-halo).floor()),
        e[2].min((c[2] + halo).ceil()).min((vp[2] + halo).ceil()),
        e[3].min((c[3] + halo).ceil()).min((vp[3] + halo).ceil()),
    ];
    let w = (e[2] - e[0]) as i32;
    let h = (e[3] - e[1]) as i32;
    if w <= 0 || h <= 0 {
        return;
    }
    let cur_sigma_px = if cur_blur_pt.is_finite() { cur_blur_pt.max(0.0) * eff_scale } else { 0.0 };
    cohort.push(BlurCohortSlot {
        node_id: tree.node(i).id.0,
        rect: [e[0] as i32, e[1] as i32, w, h],
        needs_direct_scratch: cur_sigma_px > 1.33,
    });
}

/// Records a top-level animating `Kind::Layer` marker for off-thread stall replay when driven
/// solely by `PRESENCE`, `PRESENCE_OPACITY`, `OPACITY`, or `OFFSET` (plus hoisted uniform
/// presence scale when `is_presence_scale` is set).
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime::paint) fn maybe_record_motion_layer(
    rt: &mut crate::runtime::RuntimeCore,
    i: usize,
    inst_idx: usize,
    p: &rune_motion::Presented,
    painted_opacity: f32,
    bounds_px: [f32; 4],
    is_presence_scale: bool,
    own_turn: Option<crate::render::LayerTransform>,
) {
    use rune_motion::{Vec2, prop};
    use rune_runtime::runtime::paint::spatial::MotionQuadRecord;

    if rt.paint.is_snapshot()
        || rt.paint.spatial.cur_sid() != 0
        || (p.flags & rune_motion::flags::ANCESTOR_ANIMATED) != 0
        || !(p.opacity > 1e-4 && p.opacity.is_finite() && painted_opacity.is_finite())
        || !bounds_px.iter().all(|v| v.is_finite())
    {
        return;
    }
    let Ok(inst_idx) = u32::try_from(inst_idx) else { return };
    let n = rt.tree.node(i);
    if n.looping.is_some() {
        return;
    }
    let id = n.id;
    let store = rt.scene.store();
    let has_motion = store.is_animating(id, prop::PRESENCE)
        || store.is_animating(id, prop::PRESENCE_OPACITY)
        || store.is_animating(id, prop::OPACITY)
        || store.is_animating(id, prop::OFFSET);
    if !has_motion
        || store.is_animating(id, prop::FRAME)
        || store.is_animating(id, prop::SCALE)
        || store.is_animating(id, prop::ROTATION)
        || store.is_animating(id, prop::BLUR)
        || store.is_animating(id, prop::MASK)
    {
        return;
    }
    let pivot_px = if is_presence_scale {
        let Some(crate::render::LayerTransform::Affine(m)) = own_turn else { return };
        let denom = 1.0 - f64::from(m[0]);
        if denom.abs() <= 1e-3 {
            return;
        }
        let px = (f64::from(m[4]) / denom) as f32;
        let py = (f64::from(m[5]) / denom) as f32;
        if !(px.is_finite() && py.is_finite()) {
            return;
        }
        [px, py]
    } else {
        if rt.scene.presence_scales(id) {
            return;
        }
        [0.0; 2]
    };
    let own_off = store.get(id, prop::OFFSET).unwrap_or(Vec2::ZERO);
    let pres_off = rt.scene.current_presence_offset(id);
    let committed_offset_pt = [own_off.x + pres_off.x, own_off.y + pres_off.y];
    if !(committed_offset_pt[0].is_finite() && committed_offset_pt[1].is_finite()) {
        return;
    }
    let opacity_scale = (painted_opacity / p.opacity).clamp(0.0, 1.0);
    rt.paint.spatial.rigid.motion_quads.push(MotionQuadRecord {
        node_id: id,
        inst_idx,
        is_layer: true,
        is_presence_scale,
        pivot_px,
        opacity_scale,
        unscaled_fill: [0.0; 4],
        bounds_px,
        committed_offset_pt,
    });
}

/// Records a top-level plain fading `Kind::Rect` leaf (such as a dialog, sheet, or drawer scrim)
/// for off-thread stall replay.
#[cold]
#[inline(never)]
pub(in crate::runtime::paint) fn maybe_record_motion_rect(
    rt: &mut crate::runtime::RuntimeCore,
    i: usize,
    inst_idx: usize,
    o: f32,
    unscaled_fill: [f32; 4],
    bounds_px: [f32; 4],
) {
    use rune_motion::prop;
    use rune_runtime::runtime::paint::spatial::MotionQuadRecord;

    if rt.paint.is_snapshot()
        || rt.paint.spatial.cur_sid() != 0
        || !(o > 1e-4 && o.is_finite())
        || !unscaled_fill.iter().all(|v| v.is_finite())
    {
        return;
    }
    let Ok(inst_idx) = u32::try_from(inst_idx) else { return };
    if crate::runtime::paint::helpers::tree_has_child(&rt.tree, i) {
        return;
    }
    let n = rt.tree.node(i);
    if n.looping.is_some()
        || n.text().is_some()
        || n.vis.icon.is_some()
        || n.vis.grid.is_some()
        || n.vis.outline.is_some()
        || n.input.is_some()
        || n.vis.has_shape()
        || n.vis.pixels.is_some()
        || n.vis.web_image.is_some()
        || n.vis.effect.is_some()
        || n.vis.backdrop_blur > 0.0
        || n.material.is_some()
        || n.native_view.is_some()
    {
        return;
    }
    let id = n.id;
    let store = rt.scene.store();
    let pres_anim =
        store.is_animating(id, prop::PRESENCE) || store.is_animating(id, prop::PRESENCE_OPACITY);
    let op_anim = store.is_animating(id, prop::OPACITY);
    if (!pres_anim && !op_anim)
        || store.is_animating(id, prop::OFFSET)
        || store.is_animating(id, prop::FRAME)
        || store.is_animating(id, prop::SCALE)
        || store.is_animating(id, prop::ROTATION)
        || store.is_animating(id, prop::BLUR)
        || store.is_animating(id, prop::MASK)
        || store.is_animating(id, prop::FILL)
        || store.is_animating(id, prop::RADIUS)
    {
        return;
    }
    if pres_anim
        && !rt
            .scene
            .snapshot_presence_motion(id)
            .is_some_and(|pm| pm.is_pure_opacity())
    {
        return;
    }
    let Some(p) = rt.scene_presented_at(i, id) else { return };
    if (p.flags & rune_motion::flags::ANCESTOR_ANIMATED) != 0 || !(p.opacity > 1e-4 && p.opacity.is_finite()) {
        return;
    }
    let opacity_scale = (o / p.opacity).clamp(0.0, 1.0);
    rt.paint.spatial.rigid.motion_quads.push(MotionQuadRecord {
        node_id: id,
        inst_idx,
        is_layer: false,
        is_presence_scale: false,
        pivot_px: [0.0; 2],
        opacity_scale,
        unscaled_fill,
        bounds_px,
        committed_offset_pt: [0.0; 2],
    });
}
