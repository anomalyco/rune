//! Pure `f64` 3×3 projective homography math for perspective-rotated isolated layers
//! (`Instance::perspective`, `El::rotate_y`, `El::perspective`).
//!
//! Matrices are stored row-major as `[h00, h01, h02, h10, h11, h12, h20, h21, h22]` in device
//! pixels: `(x, y, 1)^T -> (h00*x + h01*y + h02, h10*x + h11*y + h12, h20*x + h21*y + h22)^T`,
//! projecting to `(x_h / w, y_h / w)` for `w > 0`.

#![forbid(unsafe_code)]

/// Sentinel placed in `Instance::params[3]` on a `Kind::Layer` marker carrying a 3×3 projective
/// homography (distinct from `0.0` plain layers, `1.0` `El::cache`, `2.0` `El::shader`,
/// `3.0` `El::affine`, and `4.0` `El::mask_linear`).
///
/// Inside the 128-byte `Instance` ABI:
/// - `border = [h00, h01, h10, h11]`
/// - `uv[0..2] = [h02, h12]` (preserving `uv[2..4]` for cached content-size scaling)
/// - `fill[0..3] = [h20, h21, h22]` (preserving `fill[3]` for layer opacity)
pub const LAYER_PERSPECTIVE_PARAM: f32 = 5.0;

/// Minimum positive homogeneous `w` (or inverse `inv_w = 1 / w_forward`) accepted as strictly in
/// front of the camera plane (`w > 0`).
pub const PERSPECTIVE_W_EPS: f64 = 1e-6;

/// Relative determinant tolerance below which a 3×3 homography is treated as singular.
const SINGULAR_DET_REL: f64 = 1e-12;

/// Conservative finite coordinate clamp (`10×` beyond `NO_CLIP = 1e6`, well inside `i32` range)
/// for polygons clipped close to the camera plane `w == PERSPECTIVE_W_EPS`.
const MAX_PROJECTED_COORD: f64 = 1e7;

/// Inverts a row-major 3×3 homography in `f64`, returning `None` when any component is non-finite,
/// the matrix is singular / near-singular, or any entry of the inverse is non-finite.
///
/// Uses the exact scaled inverse `adj(H) / det(H)` (not the unscaled adjugate) so for any point
/// `p` with `H * [p, 1]^T = w * [q, 1]^T`, `inv * [q, 1]^T = (1 / w) * [p, 1]^T`, preserving the
/// sign of `w` even under negative-determinant mirroring (`scale_xy(-1, 1)`).
pub fn invert_homography_3x3(h: [f32; 9]) -> Option<[f64; 9]> {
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
    let t0 = h00 * c00;
    let t1 = h01 * c01;
    let t2 = h02 * c02;
    let det = t0 + t1 + t2;
    let scale = (t0.abs() + t1.abs() + t2.abs()).max(1.0);
    if !det.is_finite() || !scale.is_finite() || det.abs() <= SINGULAR_DET_REL * scale {
        return None;
    }
    let inv_det = 1.0 / det;
    let out = [
        c00 * inv_det, c10 * inv_det, c20 * inv_det,
        c01 * inv_det, c11 * inv_det, c21 * inv_det,
        c02 * inv_det, c12 * inv_det, c22 * inv_det,
    ];
    out.iter().all(|v| v.is_finite()).then_some(out)
}

/// Maps a screen-space device-pixel point `q` back through the exact `f64` inverse of row-major
/// 3×3 homography `h`. Returns `None` when `h` is singular, any value is non-finite, or the
/// preimage lies at/behind the camera plane (`inv_w = 1 / w_forward <= PERSPECTIVE_W_EPS`).
pub fn unturn_point_3x3(h: [f32; 9], [qx, qy]: [f32; 2]) -> Option<[f32; 2]> {
    if !qx.is_finite() || !qy.is_finite() {
        return None;
    }
    let inv = invert_homography_3x3(h)?;
    let (x, y) = (f64::from(qx), f64::from(qy));
    let inv_w = inv[6] * x + inv[7] * y + inv[8];
    if !inv_w.is_finite() || inv_w <= PERSPECTIVE_W_EPS {
        return None;
    }
    let ux = ((inv[0] * x + inv[1] * y + inv[2]) / inv_w) as f32;
    let uy = ((inv[3] * x + inv[4] * y + inv[5]) / inv_w) as f32;
    (ux.is_finite() && uy.is_finite()).then_some([ux, uy])
}

/// Computes the upright axis-aligned bounding box `[x0, y0, x1, y1]` of rectangle edges `r` under
/// `f64` row-major 3×3 homography `h`, clipping the quad against `w(x, y) >= PERSPECTIVE_W_EPS`
/// via Sutherland–Hodgman half-space clipping so corners behind the camera never wrap or emit
/// `NaN`/`Inf`. Returns `None` if `r` is strictly inverted, all corners lie behind the camera,
/// or inputs or homogeneous `w` values are non-finite.
#[cold]
#[inline(never)]
pub fn homography_bounds_f64(r: [f32; 4], h: [f64; 9]) -> Option<[f32; 4]> {
    if !r.iter().all(|v| v.is_finite()) || !h.iter().all(|v| v.is_finite()) || r[2] < r[0] || r[3] < r[1] {
        return None;
    }
    let poly = [
        [f64::from(r[0]), f64::from(r[1])],
        [f64::from(r[2]), f64::from(r[1])],
        [f64::from(r[2]), f64::from(r[3])],
        [f64::from(r[0]), f64::from(r[3])],
    ];
    let verts = poly.map(|[x, y]| [x, y, h[6] * x + h[7] * y + h[8]]);
    if !verts.iter().all(|v| v[2].is_finite()) {
        return None;
    }
    let mut clipped = [[0.0f64; 3]; 5];
    let mut count = 0usize;

    if verts.iter().all(|v| v[2] >= PERSPECTIVE_W_EPS) {
        clipped[..4].copy_from_slice(&verts);
        count = 4;
    } else if verts.iter().any(|v| v[2] >= PERSPECTIVE_W_EPS) {
        let mut prev = verts[3];
        let mut prev_in = prev[2] >= PERSPECTIVE_W_EPS;
        for cur in verts {
            let cur_in = cur[2] >= PERSPECTIVE_W_EPS;
            if cur_in != prev_in {
                let (prev_w, cur_w) = (prev[2], cur[2]);
                let raw_num = PERSPECTIVE_W_EPS - prev_w;
                let raw_denom = cur_w - prev_w;
                let (num, denom) = if raw_num.is_finite() && raw_denom.is_finite() {
                    (raw_num, raw_denom)
                } else {
                    (0.5 * PERSPECTIVE_W_EPS - 0.5 * prev_w, 0.5 * cur_w - 0.5 * prev_w)
                };
                if denom.abs() > 0.0 {
                    let t = (num / denom).clamp(0.0, 1.0);
                    clipped[count] = [
                        prev[0] + (cur[0] - prev[0]) * t,
                        prev[1] + (cur[1] - prev[1]) * t,
                        PERSPECTIVE_W_EPS,
                    ];
                    count += 1;
                }
            }
            if cur_in {
                clipped[count] = cur;
                count += 1;
            }
            prev = cur;
            prev_in = cur_in;
        }
    }

    if count == 0 {
        return None;
    }
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for &[x, y, w] in &clipped[..count] {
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

/// Upright bounds of edges `r` (`[x0, y0, x1, y1]`) under row-major 3×3 homography `h`, returning
/// empty `[0.0; 4]` if singular, non-finite, or entirely behind the camera (`w <= 0`).
#[cold]
#[inline(never)]
pub fn perspective_bounds(r: [f32; 4], h: [f32; 9]) -> [f32; 4] {
    if invert_homography_3x3(h).is_none() {
        return [0.0; 4];
    }
    homography_bounds_f64(r, h.map(f64::from)).unwrap_or([0.0; 4])
}

/// Multiplies two row-major 3×3 homographies `a * b` in `f64`, collapsing overflow/non-finite
/// results to the singular zero matrix `[0.0; 9]`.
pub fn mul_homography_3x3(a: [f32; 9], b: [f32; 9]) -> [f32; 9] {
    let a = a.map(f64::from);
    let b = b.map(f64::from);
    let mut out = [0.0f32; 9];
    for row in 0..3 {
        let r = row * 3;
        for col in 0..3 {
            let v = (a[r] * b[col] + a[r + 1] * b[3 + col] + a[r + 2] * b[6 + col]) as f32;
            if !v.is_finite() {
                return [0.0; 9];
            }
            out[r + col] = v;
        }
    }
    out
}

/// Conjugates row-major 3×3 homography `h` by a device-pixel translation `(dx, dy)`:
/// `T(dx, dy) * H * T(-dx, -dy)` in `f64`, with no division by `h22`.
pub fn translate_homography_3x3(h: [f32; 9], dx: f32, dy: f32) -> [f32; 9] {
    let [h00, h01, h02, h10, h11, h12, h20, h21, h22] = h.map(f64::from);
    let (dx, dy) = (f64::from(dx), f64::from(dy));
    let n22 = h22 - h20 * dx - h21 * dy;
    let out = [
        (h00 + dx * h20) as f32,
        (h01 + dx * h21) as f32,
        (h02 - h00 * dx - h01 * dy + dx * n22) as f32,
        (h10 + dy * h20) as f32,
        (h11 + dy * h21) as f32,
        (h12 - h10 * dx - h11 * dy + dy * n22) as f32,
        h20 as f32,
        h21 as f32,
        n22 as f32,
    ];
    if out.iter().all(|v| v.is_finite()) { out } else { [0.0; 9] }
}

/// Local 2×2 Jacobian `[j00, j01, j10, j11]` of `h` evaluated at device-pixel point `p`, for
/// mapping differential displacement vectors (such as scroll offsets) into window space.
/// Reduces identically to `[h00, h01, h10, h11]` when `h` is affine (`h20 = h21 = 0, h22 = 1`).
pub fn homography_jacobian_2x2(h: [f32; 9], [px, py]: [f32; 2]) -> [f64; 4] {
    if !h.iter().all(|v| v.is_finite()) || !px.is_finite() || !py.is_finite() {
        return [0.0; 4];
    }
    let [h00, h01, h02, h10, h11, h12, h20, h21, h22] = h.map(f64::from);
    if h20 == 0.0 && h21 == 0.0 && h22 == 1.0 {
        return [h00, h01, h10, h11];
    }
    let (x, y) = (f64::from(px), f64::from(py));
    let w = h20 * x + h21 * y + h22;
    if !w.is_finite() || w <= PERSPECTIVE_W_EPS {
        return [0.0; 4];
    }
    let sx = (h00 * x + h01 * y + h02) / w;
    let sy = (h10 * x + h11 * y + h12) / w;
    let inv_w = 1.0 / w;
    let out = [
        (h00 - sx * h20) * inv_w,
        (h01 - sx * h21) * inv_w,
        (h10 - sy * h20) * inv_w,
        (h11 - sy * h21) * inv_w,
    ];
    if out.iter().all(|v| v.is_finite()) { out } else { [0.0; 4] }
}

/// First-order 2×3 affine approximation of row-major 3×3 homography `h` at its normalized origin,
/// used only as a fallback diagnostic payload in semantic snapshots.
pub fn perspective_approx_affine(h: [f32; 9]) -> [f32; 6] {
    let h22 = f64::from(h[8]);
    if !h22.is_finite() || h22.abs() <= PERSPECTIVE_W_EPS {
        return [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
    }
    let inv = 1.0 / h22;
    let out = [
        (f64::from(h[0]) * inv) as f32,
        (f64::from(h[1]) * inv) as f32,
        (f64::from(h[3]) * inv) as f32,
        (f64::from(h[4]) * inv) as f32,
        (f64::from(h[2]) * inv) as f32,
        (f64::from(h[5]) * inv) as f32,
    ];
    if out.iter().all(|v| v.is_finite()) { out } else { [1.0, 0.0, 0.0, 1.0, 0.0, 0.0] }
}
