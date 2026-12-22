//! Composed 2D affine and 3×3 projective subtree transforms (`Turn`), turned/affine/perspective
//! layer openings, and clip bounds.
use crate::el::Visual;
use crate::render::{
    LayerTransform, affine_bounds, homography_bounds_f64, homography_jacobian_2x2,
    invert_affine_2x3, invert_homography_3x3, mul_homography_3x3, perspective_bounds,
    unturn_point_2x3, unturn_point_3x3,
};

use super::*;

#[doc(hidden)] pub mod perspective;
#[doc(hidden)] pub use perspective::is_3d_culled_or_singular;
use perspective::resolve_perspective_turn;

/// Presented `El::rotate_y` / `El::live_rotate_y` angle in radians (`0.0` when unset or
/// non-finite). Reads `P_ROTATE_Y` from `scene` with fallback to the node's cold authored angle.
#[inline]
#[doc(hidden)] pub fn presented_rotate_y(scene: &Scene, n: &Node) -> f32 {
    let v = scene.get(n.id, P_ROTATE_Y).unwrap_or(n.vis.rotate_y);
    if v.is_finite() && v != 0.0 { v } else { 0.0 }
}

/// Presented `El::rotate_x` / `El::live_rotate_x` angle in radians (`0.0` when unset or
/// non-finite). Reads `P_ROTATE_X` from `scene` with fallback to the node's cold authored angle.
#[inline]
#[doc(hidden)] pub fn presented_rotate_x(scene: &Scene, n: &Node) -> f32 {
    let v = scene.get(n.id, P_ROTATE_X).unwrap_or(n.vis.rotate_x);
    if v.is_finite() && v != 0.0 { v } else { 0.0 }
}

/// True when any 3D rotation (`rotate_x`, `rotate_y`, `rotate_3d`) or 4×4 matrix
/// (`transform_4x4`) is active on node `n`.
#[inline]
#[doc(hidden)] pub fn has_presented_3d(scene: &Scene, n: &Node) -> bool {
    presented_rotate_y(scene, n) != 0.0 || presented_rotate_x(scene, n) != 0.0 || n.vis.has_transform_3d()
}

/// True when node `n`'s press scale uses independent X/Y tracks (`sx != sy` or `P_PRESS_SCALE_Y`
/// is still settling back to `1.0`).
#[inline]
#[doc(hidden)] pub fn press_scale_is_non_uniform(scene: &Scene, n: &Node, target: [f32; 4]) -> bool {
    let Some([sx, sy]) = n.press_scale_opt(target) else {
        return false;
    };
    if sx != sy {
        return true;
    }
    let store = scene.store();
    store
        .get(n.id, P_PRESS_SCALE_Y)
        .is_some_and(|y| (y - 1.0).abs() > 1e-5 || store.is_animating(n.id, P_PRESS_SCALE_Y))
}

/// True when node `n` has an active uniform `El::press_scale` eligible for the zero-layer crisp
/// `interaction_scale` fast path (not non-uniform `El::press_scale_xy`).
#[inline]
#[doc(hidden)] pub fn has_uniform_press_scale(scene: &Scene, n: &Node, target: [f32; 4]) -> bool {
    n.has_press_scale()
        && !press_scale_is_non_uniform(scene, n, target)
}

/// Active non-uniform `[px, py]` from `El::press_scale_xy` when away from `[1.0, 1.0]`.
/// Uniform `El::press_scale` stays on the zero-layer `interaction_scale` fast path (`None` here).
#[inline]
#[doc(hidden)] pub fn presented_press_scale_xy(scene: &Scene, n: &Node, target: [f32; 4]) -> Option<[f32; 2]> {
    if !press_scale_is_non_uniform(scene, n, target) {
        return None;
    }
    let px = scene.get(n.id, P_PRESS_SCALE).unwrap_or(1.0);
    let py = scene.get(n.id, P_PRESS_SCALE_Y).unwrap_or(1.0);
    let px = if px.is_finite() && px > 0.0 { px } else { 1.0 };
    let py = if py.is_finite() && py > 0.0 { py } else { 1.0 };
    ((px - 1.0).abs() > 1e-5 || (py - 1.0).abs() > 1e-5).then_some([px, py])
}

/// A composed 3×3 row-major projective homography in device pixels,
/// `[h00, h01, h02, h10, h11, h12, h20, h21, h22]`: `(x, y, 1)^T` maps to
/// `((h00·x + h01·y + h02) / w, (h10·x + h11·y + h12) / w)` where `w = h20·x + h21·y + h22 > 0`.
/// Composes all `El::rotate`, `El::rotate_y`, `El::scale_xy`, `El::skew_xy`, and
/// `El::transform_matrix` layers above (and including) a node. Pure affine subtrees keep bottom
/// row `[0.0, 0.0, 1.0]`.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct Turn {
    #[doc(hidden)] pub hom: [f32; 9],
    #[doc(hidden)] pub rect: [f32; 4],
    /// This layer's own local transform (re-used when reopening an ancestor layer for lifted nodes).
    #[doc(hidden)] pub own: LayerTransform,
    #[doc(hidden)] pub outer_clip: [f32; 4],
    /// Composed uniform scale hoisted onto GPU affine layers from transient `Transition::scale`
    /// (`1.0` for all non-presence-scale turns) so `ElementInfo::scale` / `MotionElement::scale`
    /// stay exact while descendants paint at resting `1.0`.
    #[doc(hidden)] pub presence_scale: f32,
    /// True iff every transform in this chain is an upright axis-aligned GPU presence scale
    /// (no rotation, skew, non-uniform scale, or perspective), preserving descendant pixel snapping.
    #[doc(hidden)] pub axis_aligned_scale: bool,
}

/// Resolves a node's own layer transform from its presented `rotate` (radians clockwise),
/// `rotate_y` (radians right-handed about the vertical axis through `origin`), and optional cold
/// [`SubtreeTransform`](crate::el::SubtreeTransform), composed in CSS order about `pivot` (device
/// pixels): `perspective * rotate * rotate_y * skew_xy * scale_xy * transform_matrix`.
///
/// Positive uniform `scale_xy(k, k)` with no `skew_xy`, `transform_matrix`, or active `rotate_y`
/// stays on the crisp vector/text `El::scale` path (`Visual::uniform_scale_xy`). Pure `El::rotate`
/// emits [`LayerTransform::Rotate`] so the precompiled uber shader handles it. Faces turned to or
/// past `±90°` (`cos(rotate_y) <= 1e-6`) collapse to a singular perspective transform so they
/// neither draw nor receive pointer hits.
#[inline]
#[doc(hidden)] pub fn resolve_own_turn(
    rotate: f32,
    rotate_x: f32,
    rotate_y: f32,
    vis: &Visual,
    press_scale_xy: Option<[f32; 2]>,
    pivot: [f32; 2],
    px_per_pt: f32,
) -> Option<LayerTransform> {
    let angle = if rotate.is_finite() && rotate.abs() > 1e-6 { rotate } else { 0.0 };
    let rx = if rotate_x.is_finite() && rotate_x != 0.0 { rotate_x } else { 0.0 };
    let ry = if rotate_y.is_finite() && rotate_y != 0.0 { rotate_y } else { 0.0 };
    if rx != 0.0 || ry != 0.0 || vis.has_transform_3d() {
        return resolve_perspective_turn(angle, rx, ry, vis, press_scale_xy, pivot, px_per_pt);
    }
    let affine = vis.layer_affine();
    if affine.is_none() && press_scale_xy.is_none() {
        return (angle != 0.0).then_some(LayerTransform::Rotate { angle, pivot });
    }
    resolve_affine_turn(angle, affine, press_scale_xy, pivot, px_per_pt)
}

#[cold]
#[inline(never)]
fn local_affine_2x3(
    affine: Option<&crate::el::SubtreeTransform>,
    press_scale_xy: Option<[f32; 2]>,
    px_per_pt: f64,
) -> (f64, f64, f64, f64, f64, f64) {
    // 1. General 2×3 matrix (column-major CSS `matrix(a, b, c, d, tx, ty)` -> row-major).
    let (mut m00, mut m01, mut m10, mut m11, mut tx, mut ty) = match affine.and_then(|a| a.matrix) {
        Some([a, b, c, d, mx, my]) => (
            f64::from(a),
            f64::from(c),
            f64::from(b),
            f64::from(d),
            f64::from(mx) * px_per_pt,
            f64::from(my) * px_per_pt,
        ),
        None => (1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
    };

    // 1b. Non-uniform `El::press_scale_xy` right-multiplies local axes (`M_rest * P`), so
    // inverse hit-testing unscales cleanly back to exact resting bounds under any composed turn.
    if let Some([psx, psy]) = press_scale_xy {
        let (psx, psy) = (f64::from(psx), f64::from(psy));
        m00 *= psx;
        m10 *= psx;
        m01 *= psy;
        m11 *= psy;
    }

    if let Some(affine) = affine {
        // 2. scale_xy(sx, sy)
        let (sx, sy) = (f64::from(affine.scale_xy[0]), f64::from(affine.scale_xy[1]));
        m00 *= sx;
        m01 *= sx;
        tx *= sx;
        m10 *= sy;
        m11 *= sy;
        ty *= sy;

        // 3. skew_xy(ax, ay) stored as [tan(ax), tan(ay)]: [[1, kx], [ky, 1]]
        let (kx, ky) = (f64::from(affine.skew_xy[0]), f64::from(affine.skew_xy[1]));
        if kx != 0.0 || ky != 0.0 {
            let (n00, n01, ntx) = (m00 + kx * m10, m01 + kx * m11, tx + kx * ty);
            let (n10, n11, nty) = (ky * m00 + m10, ky * m01 + m11, ky * tx + ty);
            (m00, m01, tx, m10, m11, ty) = (n00, n01, ntx, n10, n11, nty);
        }
    }
    (m00, m01, m10, m11, tx, ty)
}

#[cold]
#[inline(never)]
fn resolve_affine_turn(
    angle: f32,
    affine: Option<&crate::el::SubtreeTransform>,
    press_scale_xy: Option<[f32; 2]>,
    pivot: [f32; 2],
    px_per_pt: f32,
) -> Option<LayerTransform> {
    let px = f64::from(pivot[0]);
    let py = f64::from(pivot[1]);
    let k = f64::from(if px_per_pt.is_finite() { px_per_pt } else { 1.0 });
    let (mut m00, mut m01, mut m10, mut m11, mut tx, mut ty) =
        local_affine_2x3(affine, press_scale_xy, k);

    // 4. rotate(angle) clockwise in y-down screen coordinates
    if angle != 0.0 {
        let (sn, cs) = f64::from(angle).sin_cos();
        let (n00, n01, ntx) = (cs * m00 - sn * m10, cs * m01 - sn * m11, cs * tx - sn * ty);
        let (n10, n11, nty) = (sn * m00 + cs * m10, sn * m01 + cs * m11, sn * tx + cs * ty);
        (m00, m01, tx, m10, m11, ty) = (n00, n01, ntx, n10, n11, nty);
    }

    // 5. Conjugate about `pivot`: p' = M * (p - pivot) + pivot + t
    let out_tx = px + tx - (m00 * px + m01 * py);
    let out_ty = py + ty - (m10 * px + m11 * py);
    let mat = [m00 as f32, m01 as f32, m10 as f32, m11 as f32, out_tx as f32, out_ty as f32];
    if !mat.iter().all(|v| v.is_finite()) {
        // Overflow collapses safely to a singular empty transform instead of popping to identity.
        return Some(LayerTransform::Affine([0.0; 6]));
    }
    let is_identity = (mat[0] - 1.0).abs() <= 1e-6
        && mat[1].abs() <= 1e-6
        && mat[2].abs() <= 1e-6
        && (mat[3] - 1.0).abs() <= 1e-6
        && mat[4].abs() <= 1e-5
        && mat[5].abs() <= 1e-5;
    if is_identity {
        return None;
    }
    Some(LayerTransform::Affine(mat))
}


#[inline]
fn node_blocks_gpu_presence_scale(m: &Node) -> bool {
    m.native_view.is_some()
        || m.vis.has_surface()
        || m.material.is_some()
        || m.vis.backdrop_blur != 0.0
        || m.vis.effect.is_some()
        || m.vis.cold.get().is_some_and(|c| {
            c.shader.is_some() || c.screen_units.resolve(crate::el::ScreenScale::NONE).any() || c.screen_box
        })
}

#[inline]
fn is_descendant_of(nodes: &[Node], mut idx: usize, root: usize) -> bool {
    while let Some(p) = nodes[idx].parent() {
        if p == root {
            return true;
        }
        if p < root || p >= idx {
            return false;
        }
        idx = p;
    }
    false
}

/// True if `root` or any descendant (live in `0..present_len` or retained exiting in
/// `nodes[present_len..]`) uses screen-unit sizing (`screen_text` / `non_scaling_strokes`), an
/// OS-hosted view/material (`NativeView`, `SystemMaterial`), a `NativeSurface`, or a
/// backdrop/shader effect that cannot be hoisted unchanged into a GPU-scaled offscreen layer.
// EG2-PR7A: kept on `&[Node]` because `gpu_presence_scale` is called cross-crate by `rune-runtime-paint`.
fn subtree_blocks_gpu_presence_scale(nodes: &[Node], present_len: usize, root: usize) -> bool {
    let live_end = present_len.min(nodes.len());
    if node_blocks_gpu_presence_scale(&nodes[root]) {
        return true;
    }
    if root < live_end {
        let mut j = root + 1;
        while j < live_end && nodes[j].parent().is_some_and(|p| p >= root) {
            if node_blocks_gpu_presence_scale(&nodes[j]) {
                return true;
            }
            j += 1;
        }
    }
    if live_end == nodes.len() {
        return false;
    }
    let tail_start = live_end.max(root + 1);
    for (offset, m) in nodes[tail_start..].iter().enumerate() {
        if node_blocks_gpu_presence_scale(m) && is_descendant_of(nodes, tail_start + offset, root) {
            return true;
        }
    }
    false
}

fn subtree_blocks_gpu_presence_scale_tree(tree: &types::TreeState, root: usize) -> bool {
    if node_blocks_gpu_presence_scale(tree.node(root)) {
        return true;
    }
    if tree.is_present(root) {
        if tree.topo_is_synced() {
            if tree.walk_preorder(root).skip(1).any(|j| tree.is_present(j) && node_blocks_gpu_presence_scale(tree.node(j))) {
                return true;
            }
        } else {
            let live_end = tree.present_count();
            for j in (root + 1)..live_end {
                if !tree.contains_descendant(root, j) { break; }
                if node_blocks_gpu_presence_scale(tree.node(j)) { return true; }
            }
        }
    }
    tree.exiting_slots().any(|j| j != root && node_blocks_gpu_presence_scale(tree.node(j)) && tree.contains_descendant(root, j))
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn node_gpu_presence_scale(
    n: &Node, p: &rune_motion::Presented, pinh: &Inh, pcold: &InhCold,
    is_cpu: bool, is_snapshot: bool, isolate: bool, has_children: bool,
    presence_scales: bool, other_scale_active: bool, dissolve: bool,
    additive_parent: bool, is_flight: bool, has_3d_turn: bool,
) -> Option<f32> {
    let k = p.transform.scale.x;
    if is_cpu || is_snapshot || !isolate || !has_children || !presence_scales || other_scale_active
        || !k.is_finite() || k <= 0.0 || (k - 1.0).abs() <= 1e-5 || dissolve || additive_parent
        || n.vis_flags.cache() || is_flight || pinh.in_cache() || pinh.skip_paint()
        || !p.mask.is_none() || p.transform.rotate != 0.0 || has_3d_turn || n.vis.has_layer_affine()
        || !n.vis.cutouts.is_empty() || !n.vis.blend_mode().is_normal()
        || !n.vis.layer_filter().is_linear() || n.vis.layer_mips()
        || n.vis.cold.get().is_some_and(|c| c.mask.is_some() || c.motion_blur.is_some())
        || n.vis.resolve_screen_units(pcold.screen_units).any()
    {
        return None;
    }
    Some(k)
}

/// `TreeState` counterpart of [`gpu_presence_scale`], using `SlotTopo` when synced.
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn gpu_presence_scale_tree(
    tree: &types::TreeState, i: usize, p: &rune_motion::Presented, pinh: &Inh, pcold: &InhCold,
    is_cpu: bool, is_snapshot: bool, isolate: bool, has_children: bool,
    presence_scales: bool, other_scale_active: bool, dissolve: bool,
    additive_parent: bool, is_flight: bool, has_3d_turn: bool,
) -> Option<f32> {
    let k = node_gpu_presence_scale(tree.node(i), p, pinh, pcold, is_cpu, is_snapshot, isolate, has_children, presence_scales, other_scale_active, dissolve, additive_parent, is_flight, has_3d_turn)?;
    (!subtree_blocks_gpu_presence_scale_tree(tree, i)).then_some(k)
}

/// Returns the transient presence uniform scale to hoist onto a GPU `LayerTransform::Affine`
/// composite when a multi-node isolating GPU subtree is animating `Transition::scale` without
/// other transforms/filters. Inner instances then stay invariant at resting `1.0` (keeping crisp
/// atlas text without `Emit::Outline`) so `LayerRenderSig` reuses the encoded offscreen texture.
#[inline]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn gpu_presence_scale(
    nodes: &[Node], present_len: usize, i: usize, p: &rune_motion::Presented, pinh: &Inh, pcold: &InhCold,
    is_cpu: bool, is_snapshot: bool, isolate: bool, has_children: bool,
    presence_scales: bool, other_scale_active: bool, dissolve: bool,
    additive_parent: bool, is_flight: bool, has_3d_turn: bool,
) -> Option<f32> {
    let k = node_gpu_presence_scale(&nodes[i], p, pinh, pcold, is_cpu, is_snapshot, isolate, has_children, presence_scales, other_scale_active, dissolve, additive_parent, is_flight, has_3d_turn)?;
    (!subtree_blocks_gpu_presence_scale(nodes, present_len, i)).then_some(k)
}

/// Builds a pure uniform-scale `LayerTransform::Affine` about device-pixel `pivot`.
#[inline]
#[doc(hidden)] pub fn resolve_presence_scale_turn(scale: f32, pivot: [f32; 2]) -> Option<LayerTransform> {
    if !scale.is_finite() || scale <= 0.0 || (scale - 1.0).abs() <= 1e-5 {
        return None;
    }
    let k = f64::from(scale);
    let px = f64::from(pivot[0]);
    let py = f64::from(pivot[1]);
    let tx = (px - k * px) as f32;
    let ty = (py - k * py) as f32;
    let mat = [scale, 0.0, 0.0, scale, tx, ty];
    mat.iter().all(|v| v.is_finite()).then_some(LayerTransform::Affine(mat))
}

/// The composed turn for a node under `Inh::turn` index `inherited` with optional `own` layer
/// transform: pushed onto `turns` when it transforms itself. Off the paint loop's common path.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn compose_turn(
    turns: &mut Vec<Turn>,
    inherited: u32,
    own: Option<LayerTransform>,
    bounds: ([f32; 4], [f32; 4]),
) -> (Option<Turn>, u32) {
    compose_turn_scaled(turns, inherited, own, bounds, 1.0)
}

/// Like [`compose_turn`], recording an optional hoisted uniform GPU `presence_scale`.
#[cold]
#[inline(never)]
#[doc(hidden)] pub fn compose_turn_scaled(
    turns: &mut Vec<Turn>,
    inherited: u32,
    own: Option<LayerTransform>,
    (rect, outer_clip): ([f32; 4], [f32; 4]),
    presence_scale: f32,
) -> (Option<Turn>, u32) {
    let above = inherited.checked_sub(1).map(|k| turns[k as usize]);
    match own {
        None => (above, inherited),
        Some(lt) => {
            let own = if (presence_scale - 1.0).abs() > 1e-5 {
                Turn::from_presence_scale(lt, rect, outer_clip, presence_scale)
            } else {
                Turn::from_layer(lt, rect, outer_clip)
            };
            let t = above.map_or(own, |t| t.after(own));
            turns.push(t);
            (Some(t), turns.len() as u32)
        }
    }
}

/// Open the layer a turned, affine, or perspective-transformed node draws into, upright, at `rect`
/// (x, y, w, h in device pixels), returning the opened layer marker's index in `instances`.
/// The layer takes the clips from above, so the node's own clips start fresh inside it; a
/// rectangular cut through the inherited rounded mask gets an outer scope of its own.
#[cold]
#[inline(never)]
#[allow(clippy::type_complexity)]
#[doc(hidden)] pub fn open_turned_layer(
    instances: &mut Vec<Instance>,
    layers: &mut Vec<(usize, usize, usize)>,
    (i, surfaces): (usize, usize),
    rect: [f32; 4],
    own: LayerTransform,
    (clip, fade, fade_origin, rounded): (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4], &mut Option<([f32; 4], [f32; 4])>),
) -> usize {
    if let Some((mask, _)) = *rounded && intersect(*clip, mask) != mask {
        let mut marker = Instance::begin_layer(rect, *clip, Default::default());
        marker.fade = crate::render::pack_fade(*fade, *fade_origin, *clip);
        layers.push((i, instances.len(), surfaces));
        instances.push(marker);
        (*clip, *fade, *fade_origin) = (NO_CLIP, [0.0; 4], NO_CLIP);
    }
    if let Some((mask, _)) = *rounded { *clip = intersect(*clip, mask); }
    let mut marker = Instance::begin_layer(rect, *clip, Default::default()).with_layer_transform(own);
    marker.fade = crate::render::pack_fade(*fade, *fade_origin, *clip);
    if let Some((_, radii)) = *rounded { marker.round_clip_corners(radii); }
    let idx = instances.len();
    layers.push((i, idx, surfaces));
    instances.push(marker);
    (*clip, *fade, *fade_origin, *rounded) = (NO_CLIP, [0.0; 4], NO_CLIP, None);
    idx
}

#[doc(hidden)] pub fn screen_clip_of(
    parent: Option<usize>,
    inh: &[Inh],
    mods: &[paint::inh::InhMod],
    clips: &[([f32; 4], [f32; 4])],
    cold: &[InhCold],
    turns: &[Turn],
) -> [f32; 4] {
    let Some(pi) = parent else { return NO_CLIP };
    let Some(h) = inh.get(pi) else { return NO_CLIP };
    let clip = paint::inh::resolve_inh_clips(h, clips, cold).0;
    if let Some(&t) = paint::inh::resolve_inh_mod(h, mods).turn.checked_sub(1).and_then(|k| turns.get(k as usize)) {
        if t.is_singular() {
            return [0.0; 4];
        }
        let ic = if clip == NO_CLIP { NO_CLIP } else { t.bbox(clip) };
        let oc = t.outer_clip;
        intersect(oc, ic)
    } else {
        clip
    }
}

impl RuntimeCore {
    /// Effective uniform scale reported by `ElementInfo::scale` and `MotionElement::scale`,
    /// folding any hoisted GPU presence-scale affine turn back onto `Inh::scale`.
    #[inline]
    #[doc(hidden)] pub fn effective_element_scale(&self, i: usize, fallback: f32) -> f32 {
        self.paint.inh_scratch.get(i).map_or(fallback, |h| {
            let m = self.paint.inh_mod_of(h);
            let turn_scale = m
                .turn
                .checked_sub(1)
                .and_then(|k| self.paint.turn_scratch.get(k as usize))
                .map_or(1.0, |t| t.presence_scale);
            m.scale * turn_scale
        })
    }
}

impl Turn {
    /// Constructs a `Turn` from a single [`LayerTransform`].
    #[doc(hidden)] pub fn from_layer(own: LayerTransform, rect: [f32; 4], outer_clip: [f32; 4]) -> Turn {
        Turn { hom: own.to_homography(), rect, own, outer_clip, presence_scale: 1.0, axis_aligned_scale: false }
    }

    /// Constructs a `Turn` for a hoisted upright GPU presence-scale affine layer.
    #[doc(hidden)] pub fn from_presence_scale(
        own: LayerTransform,
        rect: [f32; 4],
        outer_clip: [f32; 4],
        presence_scale: f32,
    ) -> Turn {
        Turn { hom: own.to_homography(), rect, own, outer_clip, presence_scale, axis_aligned_scale: true }
    }

    /// Returns the row-major 2×3 affine `[a, b, c, d, tx, ty]` when this transform has no
    /// perspective row (`h20 == 0, h21 == 0, h22 == 1`).
    #[inline]
    #[doc(hidden)] pub fn as_affine(self) -> Option<[f32; 6]> {
        (self.hom[6] == 0.0 && self.hom[7] == 0.0 && self.hom[8] == 1.0)
            .then_some([self.hom[0], self.hom[1], self.hom[3], self.hom[4], self.hom[2], self.hom[5]])
    }

    /// `inner`, then `self` (computed in `f64` for stability across deeply nested transformed subtrees).
    #[doc(hidden)] pub fn after(self, inner: Turn) -> Turn {
        let hom = mul_homography_3x3(self.hom, inner.hom);
        let ic = if self.is_singular() {
            [0.0; 4]
        } else if inner.outer_clip == NO_CLIP {
            NO_CLIP
        } else {
            self.bbox(inner.outer_clip)
        };
        let oc = self.outer_clip;
        Turn {
            hom,
            outer_clip: intersect(oc, ic),
            presence_scale: self.presence_scale * inner.presence_scale,
            axis_aligned_scale: self.axis_aligned_scale && inner.axis_aligned_scale,
            ..inner
        }
    }

    /// True when this transform is singular, near-singular, backface-culled, or non-finite.
    #[inline]
    #[doc(hidden)] pub fn is_singular(self) -> bool {
        match self.as_affine() {
            Some(m) => invert_affine_2x3(m).is_none(),
            None => invert_homography_3x3(self.hom).is_none(),
        }
    }

    /// The upright bounding box of edges `r` once transformed. Singular affine transforms collapse
    /// to a zero-area rect at the mapped centre; singular/backface-culled or wholly behind-camera
    /// perspective transforms return `[0.0; 4]`.
    #[doc(hidden)] pub fn bbox(self, r: [f32; 4]) -> [f32; 4] {
        if let Some(m) = self.as_affine() {
            if invert_affine_2x3(m).is_none() {
                let cx = (r[0] + r[2]) * 0.5;
                let cy = (r[1] + r[3]) * 0.5;
                let [a, b, c, d, tx, ty] = m;
                let (qx, qy) = (a * cx + b * cy + tx, c * cx + d * cy + ty);
                return if qx.is_finite() && qy.is_finite() { [qx, qy, qx, qy] } else { [0.0; 4] };
            }
            return affine_bounds(r, m);
        }
        perspective_bounds(r, self.hom)
    }

    /// Swept local bounding box and `(pivot, radius)` for an element rotating a full turn about
    /// its normalized `origin` (defaulting to centre `[0.5, 0.5]`) inside `r`.
    #[inline]
    #[doc(hidden)] pub fn swept_rotation(r: [f32; 4], origin: Option<[f32; 2]>) -> ([f32; 4], ([f32; 2], f32)) {
        let [ox, oy] = origin.unwrap_or([0.5, 0.5]);
        let (px, py) = (r[0] + (r[2] - r[0]) * ox, r[1] + (r[3] - r[1]) * oy);
        let rad = (px - r[0]).abs().max((r[2] - px).abs()).hypot((py - r[1]).abs().max((r[3] - py).abs()));
        ([px - rad, py - rad, px + rad, py + rad], ([px, py], rad))
    }

    /// The upright bounding box of a disk centred at `c` with radius `rad` once transformed.
    /// Exact for affine transforms (rotation-invariant, avoiding corner-box `sqrt(2)` bloat);
    /// falls back to [`Self::bbox`] of the circumscribed square under perspective.
    #[doc(hidden)] pub fn disk_bbox(self, c: [f32; 2], rad: f32) -> [f32; 4] {
        if let Some([a, b, c0, d, tx, ty]) = self.as_affine() {
            let (qx, qy) = (a * c[0] + b * c[1] + tx, c0 * c[0] + d * c[1] + ty);
            let (rx, ry) = (rad * a.hypot(b), rad * c0.hypot(d));
            if qx.is_finite() && qy.is_finite() && rx.is_finite() && ry.is_finite() {
                return [qx - rx, qy - ry, qx + rx, qy + ry];
            }
            return [0.0; 4];
        }
        self.bbox([c[0] - rad, c[1] - rad, c[0] + rad, c[1] + rad])
    }

    /// Maps screen-space edges `r` back into this layer's upright device-pixel bounds.
    #[cfg_attr(not(any(feature = "headless", feature = "devtools", feature = "tooling", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn inverse_bounds(self, r: [f32; 4]) -> Option<[f32; 4]> {
        if let Some(m) = self.as_affine() {
            invert_affine_2x3(m).map(|inv| affine_bounds(r, inv))
        } else {
            invert_homography_3x3(self.hom).and_then(|inv| homography_bounds_f64(r, inv))
        }
    }

    /// Maps a screen-space point `q` (device pixels) back into the layer's upright device pixels
    /// using the exact inverse matrix / homography. Returns `None` when singular, backface-culled,
    /// non-finite, or behind the camera (`w <= 0`).
    #[inline]
    #[doc(hidden)] pub fn unturn(self, q: [f32; 2]) -> Option<[f32; 2]> {
        match self.as_affine() {
            Some(m) => unturn_point_2x3(m, q),
            None => unturn_point_3x3(self.hom, q),
        }
    }

    /// Maps a local differential displacement vector `[x, y]` into window space using the exact
    /// linear matrix (for affine layers) or local Jacobian at `self.rect`'s centre (for
    /// perspective layers).
    #[inline]
    #[doc(hidden)] pub fn map_vector_f64(self, [x, y]: [f64; 2]) -> [f64; 2] {
        let centre = [self.rect[0] + self.rect[2] * 0.5, self.rect[1] + self.rect[3] * 0.5];
        let [j00, j01, j10, j11] = homography_jacobian_2x2(self.hom, centre);
        [j00 * x + j01 * y, j10 * x + j11 * y]
    }
}
