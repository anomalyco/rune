//! Colorimetric linear algebra, Bradford chromatic adaptation, CIE Lab/XYZ D50 PCS conversion,
//! and canonical sRGB / Display P3 / wide-gamut matrices for Rune's first-party ICC engine.
#![forbid(unsafe_code)]

/// 3×3 row-major matrix in `f64` for one-time transform compilation.
pub(crate) type Mat3 = [[f64; 3]; 3];

/// 3×3 row-major matrix in `f32` for hot per-pixel transforms.
pub(crate) type Mat3f = [[f32; 3]; 3];

/// Standard ICC PCS D50 illuminant (`s15Fixed16`: `0x0000F6D6`, `0x00010000`, `0x0000D32D`).
pub(crate) const D50_XYZ: [f64; 3] = [
    0x0000_F6D6 as f64 / 65536.0,
    1.0,
    0x0000_D32D as f64 / 65536.0,
];

/// CIE D65 chromaticity coordinates (`x = 0.3127, y = 0.3290`).
pub(crate) const D65_XY: (f64, f64) = (0.3127, 0.3290);

/// Bradford cone-response transform `M_BFD` (ICC.1-2022 Annex E.3).
const BRADFORD: Mat3 = [
    [0.8951, 0.2664, -0.1614],
    [-0.7502, 1.7135, 0.0367],
    [0.0389, -0.0685, 1.0296],
];

/// Converts CIE `(x, y)` chromaticity to `XYZ` normalized to `Y = 1.0`.
pub(crate) fn xy_to_xyz(x: f64, y: f64) -> Option<[f64; 3]> {
    if !x.is_finite() || !y.is_finite() || y <= 1e-9 {
        return None;
    }
    Some([x / y, 1.0, (1.0 - x - y) / y])
}

/// Multiplies two 3×3 matrices `a * b`.
pub(crate) fn mat3_mul(a: Mat3, b: Mat3) -> Mat3 {
    let mut out = [[0.0; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            out[r][c] = a[r][0] * b[0][c] + a[r][1] * b[1][c] + a[r][2] * b[2][c];
        }
    }
    out
}

/// Multiplies a 3×3 matrix by a 3-vector.
#[inline]
pub(crate) fn mat3_vec(m: Mat3, v: [f64; 3]) -> [f64; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

/// Multiplies an `f32` 3×3 matrix by an `f32` 3-vector.
#[inline(always)]
pub(crate) fn mat3f_vec(m: Mat3f, v: [f32; 3]) -> [f32; 3] {
    [
        m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2],
        m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2],
        m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2],
    ]
}

/// Computes the determinant of a 3×3 matrix.
pub(crate) fn mat3_det(m: Mat3) -> f64 {
    m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
        - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
        + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
}

/// Inverts a 3×3 matrix, returning `None` if singular or non-finite.
pub(crate) fn mat3_inv(m: Mat3) -> Option<Mat3> {
    let det = mat3_det(m);
    if !det.is_finite() || det.abs() < 1e-12 {
        return None;
    }
    let inv_det = 1.0 / det;
    let out = [
        [
            (m[1][1] * m[2][2] - m[1][2] * m[2][1]) * inv_det,
            (m[0][2] * m[2][1] - m[0][1] * m[2][2]) * inv_det,
            (m[0][1] * m[1][2] - m[0][2] * m[1][1]) * inv_det,
        ],
        [
            (m[1][2] * m[2][0] - m[1][0] * m[2][2]) * inv_det,
            (m[0][0] * m[2][2] - m[0][2] * m[2][0]) * inv_det,
            (m[0][2] * m[1][0] - m[0][0] * m[1][2]) * inv_det,
        ],
        [
            (m[1][0] * m[2][1] - m[1][1] * m[2][0]) * inv_det,
            (m[0][1] * m[2][0] - m[0][0] * m[2][1]) * inv_det,
            (m[0][0] * m[1][1] - m[0][1] * m[1][0]) * inv_det,
        ],
    ];
    if out.iter().flatten().all(|v| v.is_finite()) {
        Some(out)
    } else {
        None
    }
}

/// Casts an `f64` 3×3 matrix to `f32`.
pub(crate) fn mat3_to_f32(m: Mat3) -> Mat3f {
    [
        [m[0][0] as f32, m[0][1] as f32, m[0][2] as f32],
        [m[1][0] as f32, m[1][1] as f32, m[1][2] as f32],
        [m[2][0] as f32, m[2][1] as f32, m[2][2] as f32],
    ]
}

/// Computes the Bradford chromatic adaptation matrix mapping `src_white` to `dst_white`.
pub(crate) fn bradford_adapt(src_white: [f64; 3], dst_white: [f64; 3]) -> Option<Mat3> {
    let bfd_inv = mat3_inv(BRADFORD)?;
    let src_cone = mat3_vec(BRADFORD, src_white);
    let dst_cone = mat3_vec(BRADFORD, dst_white);
    if src_cone.iter().any(|c| !c.is_finite() || c.abs() < 1e-12)
        || dst_cone.iter().any(|c| !c.is_finite())
    {
        return None;
    }
    let scale = [
        [dst_cone[0] / src_cone[0], 0.0, 0.0],
        [0.0, dst_cone[1] / src_cone[1], 0.0],
        [0.0, 0.0, dst_cone[2] / src_cone[2]],
    ];
    Some(mat3_mul(bfd_inv, mat3_mul(scale, BRADFORD)))
}

/// Computes the D50-adapted RGB-to-XYZ 3×3 matrix for given RGB chromaticities and white point.
pub(crate) fn rgb_to_xyz_d50(
    r_xy: (f64, f64),
    g_xy: (f64, f64),
    b_xy: (f64, f64),
    white_xy: (f64, f64),
) -> Option<Mat3> {
    let r = xy_to_xyz(r_xy.0, r_xy.1)?;
    let g = xy_to_xyz(g_xy.0, g_xy.1)?;
    let b = xy_to_xyz(b_xy.0, b_xy.1)?;
    let w = xy_to_xyz(white_xy.0, white_xy.1)?;
    let primaries = [
        [r[0], g[0], b[0]],
        [r[1], g[1], b[1]],
        [r[2], g[2], b[2]],
    ];
    let inv_p = mat3_inv(primaries)?;
    let s = mat3_vec(inv_p, w);
    let m_native = [
        [r[0] * s[0], g[0] * s[1], b[0] * s[2]],
        [r[1] * s[0], g[1] * s[1], b[1] * s[2]],
        [r[2] * s[0], g[2] * s[1], b[2] * s[2]],
    ];
    let adapt = bradford_adapt(w, D50_XYZ)?;
    Some(mat3_mul(adapt, m_native))
}

/// Canonical sRGB (IEC 61966-2-1 / BT.709) D50-adapted linear RGB -> PCS XYZ matrix.
pub(crate) fn srgb_to_xyz_d50() -> Mat3 {
    rgb_to_xyz_d50((0.64, 0.33), (0.30, 0.60), (0.15, 0.06), D65_XY).expect("valid sRGB primaries")
}

/// Canonical sRGB PCS XYZ D50 -> linear sRGB matrix.
pub(crate) fn xyz_d50_to_srgb() -> Mat3 {
    mat3_inv(srgb_to_xyz_d50()).expect("invertible sRGB matrix")
}

/// Canonical Display P3 (SMPTE EG 432-1, D65) D50-adapted linear RGB -> PCS XYZ matrix.
pub(crate) fn display_p3_to_xyz_d50() -> Mat3 {
    rgb_to_xyz_d50((0.68, 0.32), (0.265, 0.69), (0.15, 0.06), D65_XY)
        .expect("valid Display P3 primaries")
}

/// Canonical Display P3 PCS XYZ D50 -> linear Display P3 matrix.
pub(crate) fn xyz_d50_to_display_p3() -> Mat3 {
    mat3_inv(display_p3_to_xyz_d50()).expect("invertible Display P3 matrix")
}

/// Builds a D50-adapted RGB-to-XYZ matrix from ICC colorant tags (`rXYZ`, `gXYZ`, `bXYZ`) plus
/// optional `wtpt` and `chad` tags.
///
/// Per ICC.1-2022, compliant profiles already store D50-adapted colorants (`r + g + b ≈ D50`).
/// Legacy v2 profiles that omit `chad` and store unadapted colorants summing to `wtpt` are
/// adapted to D50 via Bradford so white maps cleanly to D50.
pub(crate) fn colorants_to_xyz_d50(
    r: [f64; 3],
    g: [f64; 3],
    b: [f64; 3],
    wtpt: Option<[f64; 3]>,
    chad: Option<Mat3>,
) -> Option<Mat3> {
    let m_raw: Mat3 = [
        [r[0], g[0], b[0]],
        [r[1], g[1], b[1]],
        [r[2], g[2], b[2]],
    ];
    if !m_raw.iter().flatten().all(|v| v.is_finite() && v.abs() < 100.0) {
        return None;
    }
    let det = mat3_det(m_raw);
    if !det.is_finite() || det.abs() < 1e-9 {
        return None;
    }
    let m_d50 = if chad.is_none() {
        if let Some(wp) = wtpt {
            let sum = [r[0] + g[0] + b[0], r[1] + g[1] + b[1], r[2] + g[2] + b[2]];
            let dist_d50 = (sum[0] - D50_XYZ[0])
                .abs()
                .max((sum[1] - D50_XYZ[1]).abs())
                .max((sum[2] - D50_XYZ[2]).abs());
            let dist_wp = (sum[0] - wp[0])
                .abs()
                .max((sum[1] - wp[1]).abs())
                .max((sum[2] - wp[2]).abs());
            if dist_d50 > 0.02 && dist_wp < 0.02 {
                if let Some(adapt) = bradford_adapt(wp, D50_XYZ) {
                    mat3_mul(adapt, m_raw)
                } else {
                    m_raw
                }
            } else {
                m_raw
            }
        } else {
            m_raw
        }
    } else {
        m_raw
    };
    if mat3_det(m_d50).abs() < 1e-9 || !m_d50.iter().flatten().all(|v| v.is_finite()) {
        return None;
    }
    Some(m_d50)
}

/// Converts CIE `L*a*b*` (relative to ICC D50 illuminant) into CIE `XYZ` (D50).
#[inline]
pub(crate) fn lab_to_xyz_d50(lab: [f32; 3]) -> [f32; 3] {
    const DELTA: f32 = 6.0 / 29.0;
    const INV_3_DELTA2: f32 = 108.0 / 841.0; // 3 * (6/29)^2
    const OFFSET: f32 = 4.0 / 29.0;

    let fy = (lab[0] + 16.0) * (1.0 / 116.0);
    let fx = lab[1] * (1.0 / 500.0) + fy;
    let fz = fy - lab[2] * (1.0 / 200.0);

    let inv_f = |t: f32| -> f32 {
        if t > DELTA {
            t * t * t
        } else {
            INV_3_DELTA2 * (t - OFFSET)
        }
    };

    [
        (D50_XYZ[0] as f32) * inv_f(fx),
        (D50_XYZ[1] as f32) * inv_f(fy),
        (D50_XYZ[2] as f32) * inv_f(fz),
    ]
}

/// Converts CIE `XYZ` (D50) into CIE `L*a*b*` (D50).
#[inline]
#[allow(dead_code)]
pub(crate) fn xyz_d50_to_lab(xyz: [f32; 3]) -> [f32; 3] {
    const EPSILON: f32 = 216.0 / 24389.0; // (6/29)^3
    const KAPPA_DIV_116: f32 = 841.0 / 108.0; // 1 / (3 * (6/29)^2)
    const OFFSET: f32 = 4.0 / 29.0;

    let f = |t: f32| -> f32 {
        let t = t.max(0.0);
        if t > EPSILON {
            t.cbrt()
        } else {
            KAPPA_DIV_116 * t + OFFSET
        }
    };

    let fx = f(xyz[0] / (D50_XYZ[0] as f32));
    let fy = f(xyz[1] / (D50_XYZ[1] as f32));
    let fz = f(xyz[2] / (D50_XYZ[2] as f32));

    [116.0 * fy - 16.0, 500.0 * (fx - fy), 200.0 * (fy - fz)]
}

/// Evaluates 3D tetrahedral interpolation (Sakamoto 6-tetrahedra decomposition) on a 3-input,
/// 3-output CLUT stored in `[r][g][b][ch]` row-major order (`b` varies fastest).
#[inline]
pub(crate) fn eval_clut_3d(
    clut: &[f32],
    grid: [usize; 3],
    input: [f32; 3],
) -> [f32; 3] {
    let [nr, ng, nb] = grid;
    let fx = input[0].clamp(0.0, 1.0) * (nr - 1) as f32;
    let fy = input[1].clamp(0.0, 1.0) * (ng - 1) as f32;
    let fz = input[2].clamp(0.0, 1.0) * (nb - 1) as f32;

    let x0 = (fx as usize).min(nr - 2);
    let y0 = (fy as usize).min(ng - 2);
    let z0 = (fz as usize).min(nb - 2);

    let rx = fx - x0 as f32;
    let ry = fy - y0 as f32;
    let rz = fz - z0 as f32;

    let stride_z = 3usize;
    let stride_y = nb * stride_z;
    let stride_x = ng * stride_y;
    let base = x0 * stride_x + y0 * stride_y + z0 * stride_z;

    let at = |off: usize| -> [f32; 3] {
        let i = base + off;
        [clut[i], clut[i + 1], clut[i + 2]]
    };

    let c000 = at(0);
    let c111 = at(stride_x + stride_y + stride_z);

    let (ca, cb, wa, wb, wc) = if rx >= ry {
        if ry >= rz {
            // rx >= ry >= rz
            (at(stride_x), at(stride_x + stride_y), rx, ry, rz)
        } else if rx >= rz {
            // rx >= rz >= ry
            (at(stride_x), at(stride_x + stride_z), rx, rz, ry)
        } else {
            // rz >= rx >= ry
            (at(stride_z), at(stride_x + stride_z), rz, rx, ry)
        }
    } else if rz >= ry {
        // rz >= ry >= rx
        (at(stride_z), at(stride_y + stride_z), rz, ry, rx)
    } else if rz >= rx {
        // ry >= rz >= rx
        (at(stride_y), at(stride_y + stride_z), ry, rz, rx)
    } else {
        // ry >= rx >= rz
        (at(stride_y), at(stride_x + stride_y), ry, rx, rz)
    };

    [
        c000[0] + (ca[0] - c000[0]) * wa + (cb[0] - ca[0]) * wb + (c111[0] - cb[0]) * wc,
        c000[1] + (ca[1] - c000[1]) * wa + (cb[1] - ca[1]) * wb + (c111[1] - cb[1]) * wc,
        c000[2] + (ca[2] - c000[2]) * wa + (cb[2] - ca[2]) * wb + (c111[2] - cb[2]) * wc,
    ]
}

/// Evaluates 4D quadrilinear interpolation across 16 hypercube corners on a 4-input (CMYK),
/// 3-output CLUT stored in `[c][m][y][k][ch]` row-major order (`k` varies fastest).
#[inline]
pub(crate) fn eval_clut_4d(clut: &[f32], grid: [usize; 4], input: [f32; 4]) -> [f32; 3] {
    let [nc, nm, ny, nk] = grid;
    let fc = input[0].clamp(0.0, 1.0) * (nc - 1) as f32;
    let fm = input[1].clamp(0.0, 1.0) * (nm - 1) as f32;
    let fy = input[2].clamp(0.0, 1.0) * (ny - 1) as f32;
    let fk = input[3].clamp(0.0, 1.0) * (nk - 1) as f32;

    let c0 = (fc as usize).min(nc - 2);
    let m0 = (fm as usize).min(nm - 2);
    let y0 = (fy as usize).min(ny - 2);
    let k0 = (fk as usize).min(nk - 2);

    let rc = fc - c0 as f32;
    let rm = fm - m0 as f32;
    let ry = fy - y0 as f32;
    let rk = fk - k0 as f32;

    let sk = 3usize;
    let sy = nk * sk;
    let sm = ny * sy;
    let sc = nm * sm;
    let base = c0 * sc + m0 * sm + y0 * sy + k0 * sk;

    let lerp3 = |a: [f32; 3], b: [f32; 3], t: f32| -> [f32; 3] {
        [
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
        ]
    };
    let at = |off: usize| -> [f32; 3] {
        let i = base + off;
        [clut[i], clut[i + 1], clut[i + 2]]
    };

    let interp_y_k = |off: usize| -> [f32; 3] {
        let k_y0 = lerp3(at(off), at(off + sk), rk);
        let k_y1 = lerp3(at(off + sy), at(off + sy + sk), rk);
        lerp3(k_y0, k_y1, ry)
    };
    let c0_m0 = interp_y_k(0);
    let c0_m1 = interp_y_k(sm);
    let c1_m0 = interp_y_k(sc);
    let c1_m1 = interp_y_k(sc + sm);
    lerp3(lerp3(c0_m0, c0_m1, rm), lerp3(c1_m0, c1_m1, rm), rc)
}

/// Evaluates 1D linear interpolation on a 1-input, 3-output CLUT.
#[inline]
pub(crate) fn eval_clut_1d(clut: &[f32], n: usize, input: f32) -> [f32; 3] {
    let fx = input.clamp(0.0, 1.0) * (n - 1) as f32;
    let i0 = (fx as usize).min(n - 2);
    let frac = fx - i0 as f32;
    let b0 = i0 * 3;
    let b1 = (i0 + 1) * 3;
    [
        clut[b0] + (clut[b1] - clut[b0]) * frac,
        clut[b0 + 1] + (clut[b1 + 1] - clut[b0 + 1]) * frac,
        clut[b0 + 2] + (clut[b1 + 2] - clut[b0 + 2]) * frac,
    ]
}