//! Pre-inverted layer transforms and spatial-node helpers for `rune-cpu-boot`.

#![forbid(unsafe_code)]

use rune_paint::{
    LayerTransform, MAX_SPATIAL_NODES, PERSPECTIVE_W_EPS, SpatialNode, invert_affine_2x3,
    invert_homography_3x3,
};

use super::mix_hash;

/// Pre-inverted [`LayerTransform`] for fast per-pixel inverse mapping in `raster::turn`.
#[derive(Clone, Copy)]
pub(crate) enum InverseTransform {
    Rotate { cos: f32, sin: f32, pivot: [f32; 2] },
    Affine([f32; 6]),
    Perspective([f64; 9]),
}

impl InverseTransform {
    pub(crate) fn from_layer(xf: LayerTransform) -> Option<Self> {
        match xf {
            LayerTransform::Rotate { angle, pivot } => {
                if !angle.is_finite() || !pivot[0].is_finite() || !pivot[1].is_finite() {
                    return None;
                }
                let (sin, cos) = angle.sin_cos();
                Some(Self::Rotate { cos, sin, pivot })
            }
            LayerTransform::Affine(m) => invert_affine_2x3(m).map(Self::Affine),
            LayerTransform::Perspective(h) => invert_homography_3x3(h).map(Self::Perspective),
        }
    }

    #[inline]
    pub(crate) fn map(self, [qx, qy]: [f32; 2]) -> Option<[f32; 2]> {
        match self {
            Self::Rotate { cos, sin, pivot } => {
                let dx = qx - pivot[0];
                let dy = qy - pivot[1];
                let x = pivot[0] + cos * dx + sin * dy;
                let y = pivot[1] + cos * dy - sin * dx;
                (x.is_finite() && y.is_finite()).then_some([x, y])
            }
            Self::Affine([a, b, c, d, tx, ty]) => {
                let x = a * qx + b * qy + tx;
                let y = c * qx + d * qy + ty;
                (x.is_finite() && y.is_finite()).then_some([x, y])
            }
            Self::Perspective(inv) => {
                let (x, y) = (f64::from(qx), f64::from(qy));
                let inv_w = inv[6] * x + inv[7] * y + inv[8];
                if !inv_w.is_finite() || inv_w <= PERSPECTIVE_W_EPS {
                    return None;
                }
                let ux = ((inv[0] * x + inv[1] * y + inv[2]) / inv_w) as f32;
                let uy = ((inv[3] * x + inv[4] * y + inv[5]) / inv_w) as f32;
                (ux.is_finite() && uy.is_finite()).then_some([ux, uy])
            }
        }
    }

    /// Screen-space derivatives `(du/dx, du/dy)` of the inverse mapping at `q` (where `u = map(q)`).
    #[inline]
    pub(crate) fn jacobian(self, q: [f32; 2], u: [f32; 2]) -> ([f32; 2], [f32; 2]) {
        match self {
            Self::Rotate { cos, sin, .. } => ([cos, -sin], [sin, cos]),
            Self::Affine([a, b, c, d, ..]) => ([a, c], [b, d]),
            Self::Perspective(inv) => {
                let (x, y) = (f64::from(q[0]), f64::from(q[1]));
                let w = inv[6] * x + inv[7] * y + inv[8];
                if !w.is_finite() || w <= PERSPECTIVE_W_EPS {
                    return ([1.0, 0.0], [0.0, 1.0]);
                }
                let (ux, uy) = (f64::from(u[0]), f64::from(u[1]));
                let dpx = [((inv[0] - ux * inv[6]) / w) as f32, ((inv[3] - uy * inv[6]) / w) as f32];
                let dpy = [((inv[1] - ux * inv[7]) / w) as f32, ((inv[4] - uy * inv[7]) / w) as f32];
                (dpx, dpy)
            }
        }
    }
}

#[inline]
pub(crate) fn spatial_node_at(nodes: &[SpatialNode], sid: u16) -> SpatialNode {
    let idx = usize::from(sid);
    if idx == 0 || idx >= MAX_SPATIAL_NODES {
        SpatialNode::IDENTITY
    } else {
        nodes.get(idx).copied().unwrap_or(SpatialNode::IDENTITY)
    }
}

/// Clones `nodes` (up to [`MAX_SPATIAL_NODES`]) with each finite closed `clip` edge
/// (`|edge| < 1e6`, matching `Instance::translate`) shifted by `d` for target-local prerenders
/// (`Scene::part_at`). Slot `0` stays unchanged (`NO_CLIP`).
pub(crate) fn shift_spatial_nodes_clips(nodes: &[SpatialNode], d: [f32; 2]) -> Vec<SpatialNode> {
    const OPEN_EDGE: f32 = 1e6;
    let len = nodes.len().min(MAX_SPATIAL_NODES);
    let mut out = nodes[..len].to_vec();
    for node in out.iter_mut().skip(1) {
        for (k, edge) in node.clip.iter_mut().enumerate() {
            let delta = d[k & 1];
            if delta != 0.0 && edge.is_finite() && edge.abs() < OPEN_EDGE {
                *edge += delta;
            }
        }
    }
    out
}

#[inline]
pub(crate) fn hash_spatial_nodes(nodes: &[SpatialNode]) -> u64 {
    let len = nodes.len().min(MAX_SPATIAL_NODES);
    if len <= 1 {
        return 0;
    }
    let mut h = 0xcbf2_9ce4_8422_2325_u64 ^ (len as u64);
    for node in &nodes[1..len] {
        mix_hash(&mut h, u64::from(node.offset[0].to_bits()));
        mix_hash(&mut h, u64::from(node.offset[1].to_bits()));
        mix_hash(&mut h, u64::from(node.opacity.to_bits()));
        mix_hash(&mut h, u64::from(node.meta));
        for c in node.clip {
            mix_hash(&mut h, u64::from(c.to_bits()));
        }
        for f in node.fade {
            mix_hash(&mut h, u64::from(f));
        }
    }
    if h == 0 { 1 } else { h }
}
