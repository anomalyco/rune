//! Composed 2D affine subtree transforms (`Turn`), turned/affine layer openings and clip bounds.
use crate::el::Visual;
use crate::render::{LayerTransform, affine_bounds, invert_affine_2x3, unturn_point_2x3};

use super::*;

/// A composed 2×3 row-major affine in device pixels, `[a, b, c, d, tx, ty]`: `(x, y)` lands at
/// `(a·x + b·y + tx, c·x + d·y + ty)`. Composes all `El::rotate`, `El::scale_xy`, `El::skew_xy`,
/// and `El::transform_matrix` layers above (and including) a node.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Turn {
    pub(super) mat: [f32; 6],
    pub(super) rect: [f32; 4],
    /// This layer's own local transform (re-used when reopening an ancestor layer for lifted nodes).
    pub(super) own: LayerTransform,
    pub(super) outer_clip: [f32; 4],
}

/// Resolves a node's own layer transform from its presented `rotate` angle (radians clockwise)
/// and optional cold [`SubtreeTransform`](crate::el::SubtreeTransform), composed in CSS
/// order about `pivot` (device pixels):
/// `translate * rotate * skew_xy * scale_xy * transform_matrix`.
///
/// Positive uniform `scale_xy(k, k)` with no `skew_xy` or `transform_matrix` stays on the crisp
/// vector/text `El::scale` path (`Visual::uniform_scale_xy`) and emits no affine layer here.
/// Pure `El::rotate` emits [`LayerTransform::Rotate`] so the precompiled uber shader handles it.
#[inline]
pub(super) fn resolve_own_turn(
    rotate: f32,
    vis: &Visual,
    pivot: [f32; 2],
    px_per_pt: f32,
) -> Option<LayerTransform> {
    let angle = if rotate.is_finite() && rotate.abs() > 1e-6 { rotate } else { 0.0 };
    let Some(affine) = vis.layer_affine() else {
        return (angle != 0.0).then_some(LayerTransform::Rotate { angle, pivot });
    };
    resolve_affine_turn(angle, affine, pivot, px_per_pt)
}

#[cold]
#[inline(never)]
fn resolve_affine_turn(
    angle: f32,
    affine: &crate::el::SubtreeTransform,
    pivot: [f32; 2],
    px_per_pt: f32,
) -> Option<LayerTransform> {
    let px = f64::from(pivot[0]);
    let py = f64::from(pivot[1]);
    let k = f64::from(if px_per_pt.is_finite() { px_per_pt } else { 1.0 });

    // 1. General 2×3 matrix (column-major CSS `matrix(a, b, c, d, tx, ty)` -> row-major).
    let (mut m00, mut m01, mut m10, mut m11, mut tx, mut ty) = match affine.matrix {
        Some([a, b, c, d, mx, my]) => (
            f64::from(a),
            f64::from(c),
            f64::from(b),
            f64::from(d),
            f64::from(mx) * k,
            f64::from(my) * k,
        ),
        None => (1.0, 0.0, 0.0, 1.0, 0.0, 0.0),
    };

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

/// The composed turn for a node under `Inh::turn` index `inherited` with optional `own` layer
/// transform: pushed onto `turns` when it transforms itself. Off the paint loop's common path.
#[cold]
#[inline(never)]
pub(super) fn compose_turn(
    turns: &mut Vec<Turn>,
    inherited: u32,
    own: Option<LayerTransform>,
    (rect, outer_clip): ([f32; 4], [f32; 4]),
) -> (Option<Turn>, u32) {
    let above = inherited.checked_sub(1).map(|k| turns[k as usize]);
    match own {
        None => (above, inherited),
        Some(lt) => {
            let own = Turn::from_layer(lt, rect, outer_clip);
            let t = above.map_or(own, |t| t.after(own));
            turns.push(t);
            (Some(t), turns.len() as u32)
        }
    }
}

/// Open the layer a turned or affine-transformed node draws into, upright, at `rect` (x, y, w, h
/// in device pixels). The layer takes the clips from above, so the node's own clips start fresh
/// inside it; a rectangular cut through the inherited rounded mask gets an outer scope of its own.
#[cold]
#[inline(never)]
#[allow(clippy::type_complexity)]
pub(super) fn open_turned_layer(
    instances: &mut Vec<Instance>,
    layers: &mut Vec<(usize, usize, usize)>,
    (i, surfaces): (usize, usize),
    rect: [f32; 4],
    own: LayerTransform,
    (clip, fade, fade_origin, rounded): (&mut [f32; 4], &mut [f32; 4], &mut [f32; 4], &mut Option<([f32; 4], [f32; 4])>),
) {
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
    layers.push((i, instances.len(), surfaces));
    instances.push(marker);
    (*clip, *fade, *fade_origin, *rounded) = (NO_CLIP, [0.0; 4], NO_CLIP, None);
}

pub(super) fn screen_clip_of(parent: Option<usize>, inh: &[Inh], turns: &[Turn]) -> [f32; 4] {
    let Some(pi) = parent else { return NO_CLIP };
    let Some(h) = inh.get(pi) else { return NO_CLIP };
    if let Some(&t) = h.turn.checked_sub(1).and_then(|k| turns.get(k as usize)) {
        if t.is_singular() {
            return [0.0; 4];
        }
        let ic = if h.clip == NO_CLIP { NO_CLIP } else { t.bbox(h.clip) };
        let oc = t.outer_clip;
        intersect(oc, ic)
    } else {
        h.clip
    }
}

impl Turn {
    /// Constructs a `Turn` from a single [`LayerTransform`].
    pub(super) fn from_layer(own: LayerTransform, rect: [f32; 4], outer_clip: [f32; 4]) -> Turn {
        Turn { mat: own.to_matrix(), rect, own, outer_clip }
    }

    /// `inner`, then `self` (computed in `f64` for stability across deeply nested affine subtrees).
    pub(super) fn after(self, inner: Turn) -> Turn {
        let [a, b, c, d, x, y] = self.mat.map(f64::from);
        let [e, f, g, h, u, v] = inner.mat.map(f64::from);
        let mat = [
            (a * e + b * g) as f32,
            (a * f + b * h) as f32,
            (c * e + d * g) as f32,
            (c * f + d * h) as f32,
            (a * u + b * v + x) as f32,
            (c * u + d * v + y) as f32,
        ];
        let ic = if self.is_singular() {
            [0.0; 4]
        } else if inner.outer_clip == NO_CLIP {
            NO_CLIP
        } else {
            self.bbox(inner.outer_clip)
        };
        let oc = self.outer_clip;
        Turn {
            mat: if mat.iter().all(|v| v.is_finite()) { mat } else { [0.0; 6] },
            outer_clip: intersect(oc, ic),
            ..inner
        }
    }

    /// True when this transform's 2×2 linear part is singular, near-singular, or non-finite.
    #[inline]
    pub(super) fn is_singular(self) -> bool {
        invert_affine_2x3(self.mat).is_none()
    }

    /// The upright bounding box of edges `r` once transformed. Singular transforms collapse to a
    /// zero-area rect at the mapped centre so rank-1 projections report empty bounds.
    pub(super) fn bbox(self, r: [f32; 4]) -> [f32; 4] {
        if self.is_singular() {
            let cx = (r[0] + r[2]) * 0.5;
            let cy = (r[1] + r[3]) * 0.5;
            let [a, b, c, d, tx, ty] = self.mat;
            let (qx, qy) = (a * cx + b * cy + tx, c * cx + d * cy + ty);
            return if qx.is_finite() && qy.is_finite() { [qx, qy, qx, qy] } else { [0.0; 4] };
        }
        affine_bounds(r, self.mat)
    }

    /// Maps a screen-space point `q` (device pixels) back into the layer's upright device pixels
    /// using the exact 2×2 inverse. Returns `None` when the matrix is singular or non-finite.
    #[inline]
    pub(super) fn unturn(self, q: [f32; 2]) -> Option<[f32; 2]> {
        unturn_point_2x3(self.mat, q)
    }
}

#[cfg(test)]
#[path = "paint/build/affine_tests.rs"]
mod affine_tests;
