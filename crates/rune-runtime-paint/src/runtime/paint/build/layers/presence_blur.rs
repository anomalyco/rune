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
use crate::runtime::Node;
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
/// waiting at `p.opacity == 0.0`) and its resting padded bounds intersect the viewport.
///
/// Takes disjoint field references so callers holding `&Node` (`&self.tree.nodes[i]`) incur zero
/// borrow conflict.
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn record_presence_blur_cohort_node(
    cohort: &mut Vec<BlurCohortSlot>,
    nodes: &[Node],
    scene: &rune_motion::Scene,
    present_len: usize,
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
    let max_blur_pt = scene.active_presence_blur(nodes[i].id);
    if !(max_blur_pt > 0.0 && max_blur_pt.is_finite()) {
        return;
    }
    record_presence_blur_cohort_cold(
        cohort,
        nodes,
        None,
        present_len,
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

/// [`crate::runtime::types::TreeState`]-backed variant of [`record_presence_blur_cohort_node`]
/// walking present descendants via `SlotTopo` when synchronized (skipping retained exiting tails).
#[inline]
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime::paint) fn record_presence_blur_cohort_tree(
    cohort: &mut Vec<BlurCohortSlot>,
    tree: &crate::runtime::types::TreeState,
    scene: &rune_motion::Scene,
    present_len: usize,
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
        &tree.nodes,
        tree.topo_is_synced().then_some(tree),
        present_len,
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
    nodes: &[Node],
    topo_tree: Option<&crate::runtime::types::TreeState>,
    present_len: usize,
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
        let m = &nodes[node_idx];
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
    if let Some(tree) = topo_tree {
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
    } else {
        let live_end = present_len.min(nodes.len());
        if i < live_end {
            let mut j = i + 1;
            while j < live_end && nodes[j].parent().is_some_and(|p| p >= i) {
                add_shadows(j);
                j += 1;
            }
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
        node_id: nodes[i].id.0,
        rect: [e[0] as i32, e[1] as i32, w, h],
        needs_direct_scratch: cur_sigma_px > 1.33,
    });
}