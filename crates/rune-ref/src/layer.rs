//! Bounded layer planning matching `rune::render::layers` and `Instance::layer_bounds`.
use crate::{MAX_LAYER_DEPTH, NO_CLIP, Primitive};
use rune_libm::{ceilf, cosf, floorf, roundf, sinf};

/// Maximum offscreen dimension for a cached subtree (`layers::MAX_CACHE_DIM`).
const MAX_CACHE_DIM: f32 = 4096.0;

#[derive(Clone, Copy)]
pub(crate) struct LayerCtx {
    pub(crate) viewport: (u32, u32),
    pub(crate) limit: [f32; 4],
    pub(crate) free: bool,
    pub(crate) frame: [f32; 4],
}

impl LayerCtx {
    pub(crate) fn root(viewport: (u32, u32)) -> Self {
        Self {
            viewport,
            limit: NO_CLIP,
            free: false,
            frame: [0.0; 4],
        }
    }

    pub(crate) fn inline_child(self, clip: [f32; 4]) -> Self {
        if self.free {
            Self {
                frame: [
                    self.frame[0].max(clip[0]),
                    self.frame[1].max(clip[1]),
                    self.frame[2].min(clip[2]),
                    self.frame[3].min(clip[3]),
                ],
                ..self
            }
        } else {
            Self {
                limit: [
                    clip[0].max(self.limit[0]),
                    clip[1].max(self.limit[1]),
                    clip[2].min(self.limit[2]),
                    clip[3].min(self.limit[3]),
                ],
                ..self
            }
        }
    }
}

pub(crate) struct PlannedScope {
    pub(crate) child_ctx: LayerCtx,
    /// Exact `f32` target edges `[x0, y0, x1, y1]` in device pixels before `i32` clamping.
    pub(crate) target_edges: [f32; 4],
    /// Integer-aligned target edges `[x0, y0, x1, y1]` in device pixels, clamped to `i32`.
    pub(crate) target: [i32; 4],
    /// Edges propagated to an enclosing uncached parent (after any turn).
    pub(crate) outer: [f32; 4],
    pub(crate) visible: bool,
}

pub(crate) fn find_layer_close(primitives: &[Primitive], start: usize, end: usize) -> usize {
    let mut depth = 1usize;
    let mut close = start + 1;
    while close < end && depth > 0 {
        if primitives[close].params[1] == 8.0 {
            depth += 1;
        } else if primitives[close].params[1] == 9.0 {
            depth -= 1;
        }
        if depth > 0 {
            close += 1;
        }
    }
    close
}

/// Whether a layer's clip matches a hardware scissor (`layers/plan.rs` `is_scissor_clip`).
pub(crate) fn is_scissor_clip(clip: [f32; 4], fade: [f32; 4]) -> bool {
    clip == NO_CLIP || (fade == [0.0; 4] && clip.iter().all(|&v| (v - roundf(v)).abs() < 1e-3))
}

/// Whether a layer open (`kind == 8`) can render inline with a scissor clip instead of an
/// offscreen target.
pub(crate) fn is_inline_layer(p: &Primitive, additive: bool) -> bool {
    let clip_radii = if matches!(p.params[3], 3.0 | 5.0) {
        p.clip_radii.unwrap_or([0.0; 4])
    } else {
        p.clip_radii.unwrap_or(p.border)
    };
    !additive
        && p.params[3] == 0.0
        && p.fill[3] == 1.0
        && p.params[0] == 0.0
        && p.params[2] == 0.0
        && crate::shader::pack_clip_radii(p.clip, clip_radii) == 0
        && is_scissor_clip(p.clip, p.fade)
        && p.radii[3] == 0.0
        && p.turn.is_none()
}

/// Upright bounds of edges `r` (`[x0, y0, x1, y1]`) under row-major 2×3 affine `m`.
pub(crate) fn affine_bounds(r: [f32; 4], m: [f32; 6]) -> [f32; 4] {
    let [a, b, c, d, tx, ty] = m;
    let mut out = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    for (x, y) in [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])] {
        let (qx, qy) = (a * x + b * y + tx, c * x + d * y + ty);
        out = [out[0].min(qx), out[1].min(qy), out[2].max(qx), out[3].max(qy)];
    }
    out
}

/// Inverts a row-major 2×3 affine `[a, b, c, d, tx, ty]`, or returns `None` if singular.
pub(crate) fn invert_affine(m: [f32; 6]) -> Option<[f32; 6]> {
    let [a, b, c, d, tx, ty] = m.map(f64::from);
    let det = a * d - b * c;
    let norm_sq = a * a + b * b + c * c + d * d;
    if !det.is_finite() || det.abs() <= 1e-12 * norm_sq.max(1.0) {
        return None;
    }
    let inv = 1.0 / det;
    let (ia, ib, ic, id) = (d * inv, -b * inv, -c * inv, a * inv);
    let out = [ia as f32, ib as f32, ic as f32, id as f32, (-(ia * tx + ib * ty)) as f32, (-(ic * tx + id * ty)) as f32];
    out.iter().all(|v| v.is_finite()).then_some(out)
}

const PERSPECTIVE_W_EPS: f64 = 1e-6;
const MAX_PROJECTED_COORD: f64 = 1e7;

/// Extracts the row-major 3×3 projective homography from a perspective layer primitive (`params[3] == 5.0`).
pub(crate) fn layer_perspective(p: &Primitive) -> Option<[f32; 9]> {
    (p.params[3] == 5.0).then_some([
        p.border[0], p.border[1], p.uv[0],
        p.border[2], p.border[3], p.uv[1],
        p.fill[0], p.fill[1], p.fill[2],
    ])
}

/// Inverts a row-major 3×3 homography in `f64`, or returns `None` if singular or non-finite.
pub(crate) fn invert_homography(h: [f32; 9]) -> Option<[f64; 9]> {
    if !h.iter().all(|v| v.is_finite()) {
        return None;
    }
    let [h00, h01, h02, h10, h11, h12, h20, h21, h22] = h.map(f64::from);
    let c00 = h11 * h22 - h12 * h21;
    let c01 = h12 * h20 - h10 * h22;
    let c02 = h10 * h21 - h11 * h20;
    let c10 = h02 * h21 - h01 * h22;
    let c11 = h00 * h22 - h02 * h20;
    let c12 = h01 * h20 - h00 * h21;
    let c20 = h01 * h12 - h02 * h11;
    let c21 = h02 * h10 - h00 * h12;
    let c22 = h00 * h11 - h01 * h10;
    let (t0, t1, t2) = (h00 * c00, h01 * c01, h02 * c02);
    let det = t0 + t1 + t2;
    let scale = (t0.abs() + t1.abs() + t2.abs()).max(1.0);
    if !det.is_finite() || !scale.is_finite() || det.abs() <= 1e-12 * scale {
        return None;
    }
    let inv = 1.0 / det;
    let out = [
        c00 * inv, c10 * inv, c20 * inv,
        c01 * inv, c11 * inv, c21 * inv,
        c02 * inv, c12 * inv, c22 * inv,
    ];
    out.iter().all(|v| v.is_finite()).then_some(out)
}

/// Maps screen-space point `q` through the inverse of row-major 3×3 homography `h`, returning
/// `None` when singular, non-finite, or behind the camera plane (`inv_w <= PERSPECTIVE_W_EPS`).
pub(crate) fn unturn_perspective(inv: [f64; 9], [qx, qy]: [f32; 2]) -> Option<[f32; 2]> {
    let (x, y) = (f64::from(qx), f64::from(qy));
    let inv_w = inv[6] * x + inv[7] * y + inv[8];
    if !inv_w.is_finite() || inv_w <= PERSPECTIVE_W_EPS {
        return None;
    }
    let ux = ((inv[0] * x + inv[1] * y + inv[2]) / inv_w) as f32;
    let uy = ((inv[3] * x + inv[4] * y + inv[5]) / inv_w) as f32;
    (ux.is_finite() && uy.is_finite()).then_some([ux, uy])
}

/// Upright bounds of edges `r` under `f64` row-major 3×3 homography `h`, clipping against
/// `w >= PERSPECTIVE_W_EPS`.
pub(crate) fn homography_bounds_f64(r: [f32; 4], h: [f64; 9]) -> Option<[f32; 4]> {
    if !r.iter().all(|v| v.is_finite()) || !h.iter().all(|v| v.is_finite()) {
        return None;
    }
    let poly = [
        [f64::from(r[0]), f64::from(r[1])],
        [f64::from(r[2]), f64::from(r[1])],
        [f64::from(r[2]), f64::from(r[3])],
        [f64::from(r[0]), f64::from(r[3])],
    ];
    let ws = poly.map(|[x, y]| h[6] * x + h[7] * y + h[8]);
    let mut clipped = [[0.0f64; 2]; 5];
    let mut count = 0usize;
    if ws.iter().all(|&w| w >= PERSPECTIVE_W_EPS) {
        clipped[..4].copy_from_slice(&poly);
        count = 4;
    } else if ws.iter().any(|&w| w >= PERSPECTIVE_W_EPS) {
        let mut prev = poly[3];
        let mut prev_w = ws[3];
        let mut prev_in = prev_w >= PERSPECTIVE_W_EPS;
        for (cur, cur_w) in poly.into_iter().zip(ws) {
            let cur_in = cur_w >= PERSPECTIVE_W_EPS;
            if cur_in != prev_in {
                let denom = cur_w - prev_w;
                if denom.abs() > 0.0 {
                    let t = ((PERSPECTIVE_W_EPS - prev_w) / denom).clamp(0.0, 1.0);
                    clipped[count] = [prev[0] + (cur[0] - prev[0]) * t, prev[1] + (cur[1] - prev[1]) * t];
                    count += 1;
                }
            }
            if cur_in {
                clipped[count] = cur;
                count += 1;
            }
            prev = cur;
            prev_w = cur_w;
            prev_in = cur_in;
        }
    }
    if count == 0 {
        return None;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for &[x, y] in &clipped[..count] {
        let w = (h[6] * x + h[7] * y + h[8]).max(PERSPECTIVE_W_EPS);
        let qx = ((h[0] * x + h[1] * y + h[2]) / w).clamp(-MAX_PROJECTED_COORD, MAX_PROJECTED_COORD);
        let qy = ((h[3] * x + h[4] * y + h[5]) / w).clamp(-MAX_PROJECTED_COORD, MAX_PROJECTED_COORD);
        if !qx.is_finite() || !qy.is_finite() {
            return None;
        }
        x0 = x0.min(qx);
        y0 = y0.min(qy);
        x1 = x1.max(qx);
        y1 = y1.max(qy);
    }
    Some([x0 as f32, y0 as f32, x1 as f32, y1 as f32])
}

/// Upright bounds of edges `r` under row-major 3×3 homography `h`, or `[0.0; 4]` if singular or
/// entirely behind the camera.
pub(crate) fn perspective_bounds(r: [f32; 4], h: [f32; 9]) -> [f32; 4] {
    if invert_homography(h).is_none() {
        return [0.0; 4];
    }
    homography_bounds_f64(r, h.map(f64::from)).unwrap_or([0.0; 4])
}

/// Upright bounds of edges `r` (`[x0, y0, x1, y1]`) turned `angle` radians clockwise about `p`.
pub(crate) fn turned_bounds(r: [f32; 4], angle: f32, p: [f32; 2]) -> [f32; 4] {
    let (sn, c) = (sinf(angle), cosf(angle));
    let mut out = [f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY];
    for (x, y) in [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])] {
        let (dx, dy) = (x - p[0], y - p[1]);
        let (qx, qy) = (p[0] + c * dx - sn * dy, p[1] + sn * dx + c * dy);
        out = [out[0].min(qx), out[1].min(qy), out[2].max(qx), out[3].max(qy)];
    }
    out
}

fn union(a: &mut [f32; 4], b: [f32; 4]) {
    if b[2] <= b[0] || b[3] <= b[1] {
        return;
    }
    if a[2] <= a[0] || a[3] <= a[1] {
        *a = b;
        return;
    }
    a[0] = a[0].min(b[0]);
    a[1] = a[1].min(b[1]);
    a[2] = a[2].max(b[2]);
    a[3] = a[3].max(b[3]);
}

fn clamp_band(rect: [f32; 4], uv: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let x0 = b[0].max(rect[0] + uv[0]);
    let y0 = b[1].max(rect[1] + uv[1]);
    let x1 = b[2].min(rect[0] - uv[2]).max(x0);
    let y1 = b[3].min(rect[1] + uv[3]).max(y0);
    [x0, y0, x1, y1]
}

/// Device-pixel bounds `[x0, y0, x1, y1]` a non-scope primitive contributes to an enclosing
/// uncached layer (`render/instance/bounds.rs` `layer_bounds_non_scope`).
pub(crate) fn primitive_layer_bounds(p: &Primitive) -> [f32; 4] {
    let kind = (p.params[1].is_finite()
        && p.params[1] >= 0.0
        && p.params[1] <= 13.0
        && p.params[1].fract() == 0.0)
        .then_some(p.params[1] as u8);
    let b = if kind == Some(2) {
        if p.params[0] != 0.0 {
            let (sn, cs) = (sinf(p.params[0]), cosf(p.params[0]));
            let w = cs.abs() * p.rect[2] + sn.abs() * p.rect[3];
            let h = sn.abs() * p.rect[2] + cs.abs() * p.rect[3];
            let x0 = p.rect[0] + (p.rect[2] - w) * 0.5;
            let y0 = p.rect[1] + (p.rect[3] - h) * 0.5;
            [x0, y0, x0 + w, y0 + h]
        } else {
            [p.rect[0], p.rect[1], p.rect[0] + p.rect[2], p.rect[1] + p.rect[3]]
        }
    } else {
        let grow = match kind {
            Some(0 | 4 | 10 | 11) => 1.0 + p.params[2] * 2.0,
            Some(1) => 1.0 + p.params[2] * 3.0,
            Some(12) => 1.0 + p.params[2],
            // Inset (3), Segment (5), Triangle (6), Image (7, whose `params[2]` is a flags
            // bitmask), BackdropBlur (13), and unknown kinds all grow by a flat 1 px.
            Some(3 | 5 | 6 | 7 | 8 | 9 | 13) | None => 1.0,
            Some(2 | 14..) => unreachable!(),
        };
        let grown = [
            p.rect[0] - grow,
            p.rect[1] - grow,
            p.rect[0] + p.rect[2] + grow,
            p.rect[1] + p.rect[3] + grow,
        ];
        if matches!(kind, Some(0 | 1)) && p.uv[2] < 0.0 {
            clamp_band(p.rect, p.uv, grown)
        } else {
            grown
        }
    };
    [
        b[0].max(p.clip[0]),
        b[1].max(p.clip[1]),
        b[2].min(p.clip[2]),
        b[3].min(p.clip[3]),
    ]
}

/// Plans a layer scope at `start` (`close` is its matching kind 9) matching `layers.rs`.
/// Returns `None` once nesting reaches [`MAX_LAYER_DEPTH`] so unvalidated scenes cannot
/// recurse unboundedly or spend `O(D^2)` time scanning nested layer closes.
pub(crate) fn plan_scope(
    primitives: &[Primitive],
    start: usize,
    close: usize,
    parent: LayerCtx,
    depth: usize,
) -> Option<PlannedScope> {
    if depth >= MAX_LAYER_DEPTH {
        return None;
    }
    let p = &primitives[start];
    let affine = (p.params[3] == 3.0)
        .then_some([p.border[0], p.border[1], p.border[2], p.border[3], p.uv[0], p.uv[1]]);
    let perspective = layer_perspective(p);
    let persp_inv = perspective.and_then(invert_homography);
    let turn = if affine.is_some() || perspective.is_some() {
        None
    } else {
        p.turn.filter(|t| t[0] != 0.0).map(|[a, px, py]| (a, [px, py]))
    };
    let singular = affine.is_some_and(|m| invert_affine(m).is_none())
        || (perspective.is_some() && persp_inv.is_none());
    let free = affine.is_some() || perspective.is_some() || turn.is_some() || parent.free;
    let frame = if singular {
        [0.0; 4]
    } else if free {
        let outer = if parent.free {
            parent.frame
        } else {
            [0.0, 0.0, parent.viewport.0 as f32, parent.viewport.1 as f32]
        };
        let shown = [
            outer[0].max(p.clip[0]),
            outer[1].max(p.clip[1]),
            outer[2].min(p.clip[2]),
            outer[3].min(p.clip[3]),
        ];
        match (perspective, affine, turn) {
            (Some(_), _, _) if shown[2] > shown[0] && shown[3] > shown[1] => {
                persp_inv.and_then(|inv| homography_bounds_f64(shown, inv)).unwrap_or([0.0; 4])
            }
            (None, Some(m), _) if shown[2] > shown[0] && shown[3] > shown[1] => {
                invert_affine(m).map_or([0.0; 4], |inv| affine_bounds(shown, inv))
            }
            (None, None, Some((angle, pivot))) if shown[2] > shown[0] && shown[3] > shown[1] => {
                turned_bounds(shown, -angle, pivot)
            }
            _ => shown,
        }
    } else {
        [0.0; 4]
    };
    let limit = if parent.free { NO_CLIP } else { parent.limit };
    let child_limit = if free {
        NO_CLIP
    } else {
        [
            p.clip[0].max(limit[0]),
            p.clip[1].max(limit[1]),
            p.clip[2].min(limit[2]),
            p.clip[3].min(limit[3]),
        ]
    };
    let child_ctx = LayerCtx {
        viewport: parent.viewport,
        limit: child_limit,
        free,
        frame,
    };

    let cached = p.params[3] == 1.0;
    let mut edges = [p.rect[0], p.rect[1], p.rect[0] + p.rect[2], p.rect[1] + p.rect[3]];
    if !cached {
        let mut cursor = start + 1;
        while cursor < close {
            let child = &primitives[cursor];
            if child.params[1] == 8.0 {
                if depth + 1 >= MAX_LAYER_DEPTH {
                    return None;
                }
                let sub_close = find_layer_close(primitives, cursor, close);
                let sub = plan_scope(primitives, cursor, sub_close, child_ctx, depth + 1)?;
                union(&mut edges, sub.outer);
                cursor = sub_close + 1;
            } else if child.params[1] == 9.0 {
                cursor += 1;
            } else {
                union(&mut edges, primitive_layer_bounds(child));
                cursor += 1;
            }
        }
    }

    let vis = if free {
        [
            floorf(edges[0].max(frame[0])),
            floorf(edges[1].max(frame[1])),
            ceilf(edges[2].min(frame[2])),
            ceilf(edges[3].min(frame[3])),
        ]
    } else {
        [
            floorf(edges[0].max(p.clip[0].max(limit[0])).max(0.0)),
            floorf(edges[1].max(p.clip[1].max(limit[1])).max(0.0)),
            ceilf(edges[2].min(p.clip[2].min(limit[2])).min(parent.viewport.0 as f32)),
            ceilf(edges[3].min(p.clip[3].min(limit[3])).min(parent.viewport.1 as f32)),
        ]
    };

    let mut visible = true;
    let target_edges = if cached {
        if vis[2] <= vis[0] || vis[3] <= vis[1] {
            visible = false;
        }
        let full = [floorf(edges[0]), floorf(edges[1]), ceilf(edges[2]), ceilf(edges[3])];
        if full[2] - full[0] <= MAX_CACHE_DIM && full[3] - full[1] <= MAX_CACHE_DIM {
            full
        } else {
            vis
        }
    } else {
        vis
    };
    if singular || target_edges[2] <= target_edges[0] || target_edges[3] <= target_edges[1] {
        visible = false;
    }

    let outer = match (perspective, affine, turn) {
        (Some(h), _, _) if !singular && target_edges[2] > target_edges[0] && target_edges[3] > target_edges[1] => {
            perspective_bounds(target_edges, h)
        }
        (None, Some(m), _) if !singular && target_edges[2] > target_edges[0] && target_edges[3] > target_edges[1] => {
            affine_bounds(target_edges, m)
        }
        (None, None, Some((angle, pivot))) if target_edges[2] > target_edges[0] && target_edges[3] > target_edges[1] => {
            turned_bounds(target_edges, angle, pivot)
        }
        _ => target_edges,
    };

    let clamp_i32 = |v: f32| {
        if v.is_nan() {
            0
        } else {
            v.clamp(i32::MIN as f32, i32::MAX as f32) as i32
        }
    };
    Some(PlannedScope {
        child_ctx,
        target_edges,
        target: target_edges.map(clamp_i32),
        outer,
        visible,
    })
}

#[cfg(test)]
#[path = "layer_tests.rs"]
mod tests;
