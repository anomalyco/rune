//! 4×4 3D rotation (`El::rotate_x`, `El::rotate_y`, `El::rotate_3d`) and general column-major
//! 4×4 matrix (`El::transform_4x4`) composition, projected onto the `z = 0` plane as a 3×3
//! homography about the element's `origin`.
use crate::el::Visual;
use crate::render::{LayerTransform, invert_affine_2x3, invert_homography_3x3};

use super::{local_affine_2x3, resolve_affine_turn};

/// Normalized orientation threshold at or below which composed 3D faces are culled as edge-on
/// (`±90°`) or back-facing (`det(H) <= 1e-6 * scale`, reducing to `n'_z <= 1e-6` for pure 3D
/// rotations about the origin).
const BACKFACE_COS_EPS: f64 = 1e-6;

/// Minimum positive homogeneous `w` accepted as strictly in front of the camera plane.
const PERSPECTIVE_W_EPS: f64 = 1e-6;

type Mat4 = [[f64; 4]; 4];

const MAT4_ID: Mat4 = [
    [1.0, 0.0, 0.0, 0.0],
    [0.0, 1.0, 0.0, 0.0],
    [0.0, 0.0, 1.0, 0.0],
    [0.0, 0.0, 0.0, 1.0],
];

#[inline]
fn mul_mat4(a: Mat4, b: Mat4) -> Mat4 {
    let mut out = [[0.0_f64; 4]; 4];
    for (out_row, a_row) in out.iter_mut().zip(a.iter()) {
        for (c, slot) in out_row.iter_mut().enumerate() {
            *slot = a_row[0] * b[0][c]
                + a_row[1] * b[1][c]
                + a_row[2] * b[2][c]
                + a_row[3] * b[3][c];
        }
    }
    out
}

#[inline]
fn clean_sin_cos(rad: f32) -> Option<(f64, f64)> {
    if !rad.is_finite() {
        return None;
    }
    let (s, c) = f64::from(rad).sin_cos();
    if !s.is_finite() || !c.is_finite() {
        return None;
    }
    if s.abs() <= 1e-6 && c > 0.0 {
        Some((0.0, 1.0))
    } else {
        Some((s, c))
    }
}

fn mat4_rotate_3d([ux, uy, uz, rad]: [f32; 4]) -> Option<(Mat4, bool)> {
    let (s, c) = clean_sin_cos(rad)?;
    if s == 0.0 && c == 1.0 {
        return Some((MAT4_ID, true));
    }
    let (ux, uy, uz) = (f64::from(ux), f64::from(uy), f64::from(uz));
    let len = (ux * ux + uy * uy + uz * uz).sqrt();
    if !len.is_finite() || len <= 1e-12 {
        return Some((MAT4_ID, true));
    }
    let (ux, uy, uz) = (ux / len, uy / len, uz / len);
    let t = 1.0 - c;
    let m = [
        [c + ux * ux * t, ux * uy * t - uz * s, ux * uz * t + uy * s, 0.0],
        [uy * ux * t + uz * s, c + uy * uy * t, uy * uz * t - ux * s, 0.0],
        [uz * ux * t - uy * s, uz * uy * t + ux * s, c + uz * uz * t, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    Some((m, false))
}

fn compose_3d_rotations(
    angle: f32,
    rotate_x: f32,
    rotate_y: f32,
    rotate_3d: Option<[f32; 4]>,
) -> Option<(Mat4, bool)> {
    let mut r = MAT4_ID;
    let mut has_3d = false;
    if angle != 0.0 {
        let (sz, cz) = f64::from(angle).sin_cos();
        if !sz.is_finite() || !cz.is_finite() {
            return None;
        }
        r = [
            [cz, -sz, 0.0, 0.0],
            [sz, cz, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ];
    }
    if rotate_y != 0.0 {
        let (sy, cy) = clean_sin_cos(rotate_y)?;
        if sy != 0.0 || cy != 1.0 {
            has_3d = true;
            r = mul_mat4(r, [
                [cy, 0.0, sy, 0.0],
                [0.0, 1.0, 0.0, 0.0],
                [-sy, 0.0, cy, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ]);
        }
    }
    if rotate_x != 0.0 {
        let (sx, cx) = clean_sin_cos(rotate_x)?;
        if sx != 0.0 || cx != 1.0 {
            has_3d = true;
            r = mul_mat4(r, [
                [1.0, 0.0, 0.0, 0.0],
                [0.0, cx, -sx, 0.0],
                [0.0, sx, cx, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ]);
        }
    }
    if let Some(r3) = rotate_3d {
        let (m3, is_id) = mat4_rotate_3d(r3)?;
        if !is_id {
            has_3d = true;
            r = mul_mat4(r, m3);
        }
    }
    Some((r, !has_3d))
}

/// True when the composed 3D + perspective projection of the `z = 0` plane is edge-on, back-facing,
/// singular, or non-finite.
///
/// The projected 2D homography of `(u, v, 0, 1)^T` is `H = [[m00, m01, m03], [m10, m11, m13],
/// [m30, m31, m33]]`. At every in-front-of-camera point (`w > 0`), the screen-space Jacobian
/// satisfies `det(J(u, v)) = det(H) / w^3`, so `det(H) > 0` iff the front face points toward the
/// viewer. For pure 3D rotations about the origin (`p_0 = 0`, `m33 = 1`), `det(H) == m[2][2]` and
/// `scale == 1.0`, matching `r[2][2] <= BACKFACE_COS_EPS`. Both `det` and `scale` are invariant to
/// `k_scale` (HiDPI) and in-plane `rotate_z`.
#[inline]
fn is_backface_or_edge_on(m: &Mat4) -> bool {
    let [m00, m01, _, m03] = m[0];
    let [m10, m11, _, m13] = m[1];
    let [m20, m21, _, _] = m[2];
    let [m30, m31, _, m33] = m[3];

    let det = m00 * (m11 * m33 - m13 * m31)
        - m01 * (m10 * m33 - m13 * m30)
        + m03 * (m10 * m31 - m11 * m30);

    let ex = (m00 * m00 + m10 * m10 + m20 * m20).sqrt();
    let ey = (m01 * m01 + m11 * m11 + m21 * m21).sqrt();
    let w_norm = m33.abs().max((m03.hypot(m13) * m30.hypot(m31)).sqrt());
    let scale = ex * ey * w_norm;

    !det.is_finite() || !scale.is_finite() || det <= BACKFACE_COS_EPS * scale
}

/// Composes `perspective * rotate_z * rotate_y * rotate_x * rotate_3d * matrix4x4 * affine` in
/// device pixels about the element's origin and projects the `z = 0` plane to a 3×3 local
/// homography `[l00..l22]`. Returns `None` when non-finite or backface/edge-on culled.
#[cold]
#[inline(never)]
fn build_local_homography_4x4(
    angle: f32,
    rotate_x: f32,
    rotate_y: f32,
    vis: &Visual,
    press_scale_xy: Option<[f32; 2]>,
    size_px: [f32; 2],
    k_scale: f64,
) -> Option<([f64; 9], bool)> {
    let t3d = vis.transform_3d();
    let r3d = t3d.and_then(|t| t.rotate_3d);
    let m4_opt = t3d.and_then(|t| t.matrix_4x4);
    let (mut m, rot_3d_is_id) = compose_3d_rotations(angle, rotate_x, rotate_y, r3d)?;
    if rot_3d_is_id && m4_opt.is_none() {
        return Some(([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0], true));
    }

    let m_has_perspective = m4_opt.is_some_and(|mat| mat[3] != 0.0 || mat[7] != 0.0 || mat[11] != 0.0);
    if let Some(mat) = m4_opt {
        if !mat.iter().all(|v| v.is_finite()) {
            return None;
        }
        let inv_k = 1.0 / k_scale;
        let m4: Mat4 = [
            [f64::from(mat[0]), f64::from(mat[4]), f64::from(mat[8]), f64::from(mat[12]) * k_scale],
            [f64::from(mat[1]), f64::from(mat[5]), f64::from(mat[9]), f64::from(mat[13]) * k_scale],
            [f64::from(mat[2]), f64::from(mat[6]), f64::from(mat[10]), f64::from(mat[14]) * k_scale],
            [f64::from(mat[3]) * inv_k, f64::from(mat[7]) * inv_k, f64::from(mat[11]) * inv_k, f64::from(mat[15])],
        ];
        m = mul_mat4(m, m4);
    }

    // Apply perspective `T(e) * P(d) * T(-e)` before local 2D affine (`P * (M * A) == (P * M) * A`)
    // so backface culling evaluates the full composed 3D + `transform_4x4` + perspective
    // orientation without falsely culling 2D mirroring (`scale_xy(-1, 1)`).
    let apply_perspective = !m_has_perspective || vis.perspective != 0.0 || !rot_3d_is_id;
    if apply_perspective {
        let d_px = f64::from(vis.perspective_pt()) * k_scale;
        let inv_d = if d_px.is_finite() && d_px > 0.0 { 1.0 / d_px } else { 0.0 };
        if !inv_d.is_finite() {
            return None;
        }
        if inv_d != 0.0 {
            let [ex, ey] = match vis.perspective_origin() {
                Some([pox, poy]) => {
                    let [ox, oy] = vis.origin.unwrap_or([0.5, 0.5]);
                    let w = if size_px[0].is_finite() && size_px[0] > 0.0 { f64::from(size_px[0]) } else { 0.0 };
                    let h = if size_px[1].is_finite() && size_px[1] > 0.0 { f64::from(size_px[1]) } else { 0.0 };
                    [(f64::from(pox) - f64::from(ox)) * w, (f64::from(poy) - f64::from(oy)) * h]
                }
                None => [0.0, 0.0],
            };
            let ex_d = ex * inv_d;
            let ey_d = ey * inv_d;
            if !ex_d.is_finite() || !ey_d.is_finite() {
                return None;
            }
            let [row0, row1, row2, row3] = &mut m;
            for c in 0..4 {
                let z = row2[c];
                if ex_d != 0.0 {
                    row0[c] -= ex_d * z;
                }
                if ey_d != 0.0 {
                    row1[c] -= ey_d * z;
                }
                row3[c] -= inv_d * z;
            }
        }
    }

    if is_backface_or_edge_on(&m) {
        return None;
    }

    let (a00, a01, a10, a11, tx, ty) = local_affine_2x3(vis.layer_affine(), press_scale_xy, k_scale);
    if a00 != 1.0 || a01 != 0.0 || a10 != 0.0 || a11 != 1.0 || tx != 0.0 || ty != 0.0 {
        m = mul_mat4(m, [
            [a00, a01, 0.0, tx],
            [a10, a11, 0.0, ty],
            [0.0, 0.0, 1.0, 0.0],
            [0.0, 0.0, 0.0, 1.0],
        ]);
    }

    let l = [
        m[0][0], m[0][1], m[0][3],
        m[1][0], m[1][1], m[1][3],
        m[3][0], m[3][1], m[3][3],
    ];
    l.iter().all(|v| v.is_finite()).then_some((l, false))
}

/// True when the composed 3D/4×4 projection onto `z = 0` is edge-on, back-facing, singular, or
/// behind the camera.
#[inline]
#[doc(hidden)] pub fn is_3d_culled_or_singular(
    rotate_x: f32,
    rotate_y: f32,
    vis: &Visual,
    size_pt: [f32; 2],
) -> bool {
    if rotate_x == 0.0 && rotate_y == 0.0 && !vis.has_transform_3d() {
        return false;
    }
    let Some((l, is_2d_fallback)) = build_local_homography_4x4(0.0, rotate_x, rotate_y, vis, None, size_pt, 1.0) else {
        return true;
    };
    if is_2d_fallback {
        return false;
    }
    let [l00, l01, l02, l10, l11, l12, l20, l21, l22] = l;
    if l20.abs() <= 1e-12 && l21.abs() <= 1e-12 {
        if !l22.is_finite() || l22 <= PERSPECTIVE_W_EPS {
            return true;
        }
        let inv_w = 1.0 / l22;
        let mat = [
            (l00 * inv_w) as f32, (l01 * inv_w) as f32,
            (l10 * inv_w) as f32, (l11 * inv_w) as f32,
            (l02 * inv_w) as f32, (l12 * inv_w) as f32,
        ];
        return invert_affine_2x3(mat).is_none();
    }
    invert_homography_3x3(l.map(|v| v as f32)).is_none()
}

#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolve_perspective_turn(
    angle: f32,
    rotate_x: f32,
    rotate_y: f32,
    vis: &Visual,
    press_scale_xy: Option<[f32; 2]>,
    pivot: [f32; 2],
    size_px: [f32; 2],
    px_per_pt: f32,
) -> Option<LayerTransform> {
    let k_scale = f64::from(if px_per_pt.is_finite() && px_per_pt > 0.0 { px_per_pt } else { 1.0 });
    let Some((l, is_2d_fallback)) = build_local_homography_4x4(angle, rotate_x, rotate_y, vis, press_scale_xy, size_px, k_scale) else {
        return Some(LayerTransform::Perspective([0.0; 9]));
    };
    if is_2d_fallback {
        let affine = vis.layer_affine();
        if affine.is_none() && press_scale_xy.is_none() {
            return (angle != 0.0).then_some(LayerTransform::Rotate { angle, pivot });
        }
        return resolve_affine_turn(angle, affine, press_scale_xy, pivot, px_per_pt);
    }

    let px = f64::from(pivot[0]);
    let py = f64::from(pivot[1]);
    let [l00, l01, l02, l10, l11, l12, l20, l21, l22] = l;

    if l20.abs() <= 1e-12 && l21.abs() <= 1e-12 {
        if !l22.is_finite() || l22 <= PERSPECTIVE_W_EPS {
            return Some(LayerTransform::Perspective([0.0; 9]));
        }
        let inv_w = 1.0 / l22;
        let (a00, a01, atx) = (l00 * inv_w, l01 * inv_w, l02 * inv_w);
        let (a10, a11, aty) = (l10 * inv_w, l11 * inv_w, l12 * inv_w);
        let out_tx = px + atx - (a00 * px + a01 * py);
        let out_ty = py + aty - (a10 * px + a11 * py);
        let mat = [a00 as f32, a01 as f32, a10 as f32, a11 as f32, out_tx as f32, out_ty as f32];
        if !mat.iter().all(|v| v.is_finite()) {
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
        return Some(LayerTransform::Affine(mat));
    }

    // Conjugate about `pivot`: u = x - px, v = y - py; sx = px * w + x2, sy = py * w + y2.
    let h20 = l20;
    let h21 = l21;
    let h22 = l22 - l20 * px - l21 * py;
    let h00 = l00 + px * h20;
    let h01 = l01 + px * h21;
    let h02 = l02 - l00 * px - l01 * py + px * h22;
    let h10 = l10 + py * h20;
    let h11 = l11 + py * h21;
    let h12 = l12 - l10 * px - l11 * py + py * h22;

    let hom = [
        h00 as f32, h01 as f32, h02 as f32,
        h10 as f32, h11 as f32, h12 as f32,
        h20 as f32, h21 as f32, h22 as f32,
    ];
    if !hom.iter().all(|v| v.is_finite()) || invert_homography_3x3(hom).is_none() {
        return Some(LayerTransform::Perspective([0.0; 9]));
    }
    Some(LayerTransform::Perspective(hom))
}