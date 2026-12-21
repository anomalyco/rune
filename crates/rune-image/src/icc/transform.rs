//! Compiled ICC v2/v4 colour transforms for RGBA8, RGB8, Gray8, and planar `f32` images.
#![forbid(unsafe_code)]

use super::math::{
    D50_XYZ, Mat3, Mat3f, colorants_to_xyz_d50, eval_clut_1d, eval_clut_3d, eval_clut_4d,
    lab_to_xyz_d50, mat3_inv, mat3_mul, mat3_to_f32, mat3f_vec, xyz_d50_to_display_p3,
    xyz_d50_to_srgb,
};
use super::parse::{
    DataColorSpace, Intent, LabEncoding, LutAToB, Pcs, Profile, ToneCurve, cicp_to_rgb_matrix_trc,
    eval_lut_1d,
};

/// Scale factor converting ICC normalized `[0.0, 1.0]` `u1Fixed15` PCS XYZ to CIE XYZ.
const PCS_XYZ_SCALE: f32 = 65535.0 / 32768.0;

/// Built-in sRGB-transfer destination colour spaces.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TargetSpace {
    Srgb,
    DisplayP3,
}

impl TargetSpace {
    fn xyz_d50_to_linear(self) -> Mat3 {
        match self {
            Self::Srgb => xyz_d50_to_srgb(),
            Self::DisplayP3 => xyz_d50_to_display_p3(),
        }
    }
}

/// Evaluates a parsed `LutAToB` pipeline from normalized input channels to PCS `XYZ` (D50).
fn eval_a2b_to_xyz_d50(lut: &LutAToB, pcs: Pcs, input: &[f32]) -> [f32; 3] {
    let mut a_out = [0.0f32; 4];
    if let Some(ref a_curves) = lut.a_curves {
        for (i, curve) in a_curves.iter().take(4).enumerate() {
            a_out[i] = curve.eval_f32(input[i]);
        }
    } else {
        for (i, &v) in input.iter().take(lut.in_channels.min(4)).enumerate() {
            a_out[i] = v.clamp(0.0, 1.0);
        }
    }
    eval_a2b_from_a_out(lut, pcs, a_out)
}

/// Evaluates a 3-channel `LutAToB` from pre-evaluated `a_curves` outputs to PCS `XYZ` (D50).
#[inline]
fn eval_a2b_pre_a_to_xyz_d50(lut: &LutAToB, pcs: Pcs, a_in: [f32; 3]) -> [f32; 3] {
    eval_a2b_from_a_out(lut, pcs, [a_in[0], a_in[1], a_in[2], 0.0])
}

/// Evaluates CLUT, `m_curves`, matrix, `b_curves`, and PCS conversion from `a_out` channels.
#[inline]
fn eval_a2b_from_a_out(lut: &LutAToB, pcs: Pcs, a_out: [f32; 4]) -> [f32; 3] {
    let mut c = if let Some(ref clut) = lut.clut {
        match lut.in_channels {
            1 => eval_clut_1d(&clut.data, clut.grid[0], a_out[0]),
            4 => eval_clut_4d(&clut.data, clut.grid, a_out),
            _ => eval_clut_3d(&clut.data, [clut.grid[0], clut.grid[1], clut.grid[2]], [a_out[0], a_out[1], a_out[2]]),
        }
    } else if lut.in_channels == 1 {
        [a_out[0], a_out[0], a_out[0]]
    } else {
        [a_out[0], a_out[1], a_out[2]]
    };

    if let Some(ref m_curves) = lut.m_curves {
        for (i, curve) in m_curves.iter().enumerate() {
            c[i] = curve.eval_f32(c[i]);
        }
    }

    if let Some((mat, off)) = lut.matrix {
        let v = mat3f_vec(mat, c);
        c = [
            (v[0] + off[0]).clamp(0.0, 1.0),
            (v[1] + off[1]).clamp(0.0, 1.0),
            (v[2] + off[2]).clamp(0.0, 1.0),
        ];
    }

    if let Some(ref b_curves) = lut.b_curves {
        for (i, curve) in b_curves.iter().enumerate() {
            c[i] = curve.eval_f32(c[i]);
        }
    }

    match pcs {
        Pcs::Xyz => [c[0] * PCS_XYZ_SCALE, c[1] * PCS_XYZ_SCALE, c[2] * PCS_XYZ_SCALE],
        Pcs::Lab => {
            let lab = match lut.lab_encoding {
                LabEncoding::V4 => [c[0] * 100.0, c[1] * 255.0 - 128.0, c[2] * 255.0 - 128.0],
                LabEncoding::V2Legacy16 => [
                    c[0] * (65535.0 * 100.0 / 65280.0),
                    c[1] * (65535.0 / 256.0) - 128.0,
                    c[2] * (65535.0 / 256.0) - 128.0,
                ],
            };
            lab_to_xyz_d50(lab)
        }
    }
}

/// Selects the appropriate `A2B*` LUT for `intent`, returning `None` when none is present.
fn select_a2b(profile: &Profile, intent: Intent) -> Option<&LutAToB> {
    match intent {
        Intent::Perceptual => profile.a2b0.as_ref().or(profile.a2b1.as_ref()),
        Intent::RelativeColorimetric | Intent::AbsoluteColorimetric => {
            profile.a2b1.as_ref().or(profile.a2b0.as_ref())
        }
        Intent::Saturation => profile.a2b2.as_ref().or(profile.a2b0.as_ref()),
    }
}

/// Extracts an RGB Matrix+TRC from `profile`, falling back to `cicp` only when explicit matrix
/// tags are absent.
fn profile_rgb_matrix_trc(profile: &Profile) -> Option<(Mat3, [ToneCurve; 3])> {
    if let Some(ref m) = profile.rgb_matrix {
        let mat = colorants_to_xyz_d50(m.r_xyz, m.g_xyz, m.b_xyz, profile.wtpt, profile.chad)?;
        return Some((mat, [m.r_trc.clone(), m.g_trc.clone(), m.b_trc.clone()]));
    }
    if let Some(cicp) = profile.cicp {
        let m = cicp_to_rgb_matrix_trc(cicp)?;
        let mat = colorants_to_xyz_d50(m.r_xyz, m.g_xyz, m.b_xyz, None, None)?;
        return Some((mat, [m.r_trc, m.g_trc, m.b_trc]));
    }
    None
}

/// Extracts only the D50 RGB-to-XYZ matrix from `profile` without cloning its tone curves.
fn profile_rgb_to_xyz_d50(profile: &Profile) -> Option<Mat3> {
    if let Some(m) = &profile.rgb_matrix {
        return colorants_to_xyz_d50(m.r_xyz, m.g_xyz, m.b_xyz, profile.wtpt, profile.chad);
    }
    if let Some(cicp) = profile.cicp {
        let m = cicp_to_rgb_matrix_trc(cicp)?;
        return colorants_to_xyz_d50(m.r_xyz, m.g_xyz, m.b_xyz, None, None);
    }
    None
}

/// Precomputes the 3×256 8-bit `a_curves` LUT for an RGB `LutAToB` using the exact
/// `f32::from(byte) * (1.0 / 255.0)` expression used by [`eval_a2b_to_xyz_d50`].
fn build_rgb_a_lut(lut: &LutAToB) -> Box<[[f32; 256]; 3]> {
    let mut a_lut = Box::new([[0.0f32; 256]; 3]);
    if let Some(a_curves) = &lut.a_curves {
        for (ch, curve) in a_curves.iter().take(3).enumerate() {
            for byte in 0..=u8::MAX {
                a_lut[ch][usize::from(byte)] = curve.eval_f32(f32::from(byte) * (1.0 / 255.0));
            }
        }
    } else {
        for ch in 0..lut.in_channels.min(3) {
            for byte in 0..=u8::MAX {
                a_lut[ch][usize::from(byte)] = (f32::from(byte) * (1.0 / 255.0)).clamp(0.0, 1.0);
            }
        }
    }
    a_lut
}

/// Returns `true` when `curve` is a `Lut` or `Parametric` curve that is provably finite and
/// monotonically non-decreasing on `[0.0, 1.0]`.
fn is_monotonic_ascending(curve: &ToneCurve) -> bool {
    match curve {
        ToneCurve::Identity | ToneCurve::Gamma(_) => false,
        ToneCurve::Lut(table) => {
            table.windows(2).all(|w| w[0] <= w[1])
                && table.first().is_none_or(|&v| v >= 0.0)
                && table.last().is_none_or(|&v| v <= 1.0)
        }
        ToneCurve::Parametric { kind, params } => {
            if !params.iter().all(|v| v.is_finite()) {
                return false;
            }
            let [g, a, b, c, d, e, f] = *params;
            match *kind {
                0 => g >= 0.0,
                1 => g >= 0.0 && a >= 0.0 && (a + b).max(0.0).powf(g).is_finite(),
                2 => g >= 0.0 && a >= 0.0 && ((a + b).max(0.0).powf(g) + c).is_finite(),
                3 | 4 => {
                    let (e_off, f_off) = if *kind == 3 { (0.0, 0.0) } else { (e, f) };
                    if g < 0.0 || a < 0.0 || c < 0.0 {
                        return false;
                    }
                    if d <= 0.0 {
                        return ((a + b).max(0.0).powf(g) + e_off).is_finite()
                            && (b.max(0.0).powf(g) + e_off).is_finite();
                    }
                    if d > 1.0 {
                        return (c + f_off).is_finite();
                    }
                    let left = c * d + f_off;
                    let right = (a * d + b).max(0.0).powf(g) + e_off;
                    let end = (a + b).max(0.0).powf(g) + e_off;
                    left.is_finite()
                        && right.is_finite()
                        && end.is_finite()
                        && left.clamp(0.0, 1.0) <= right.clamp(0.0, 1.0)
                }
                _ => true,
            }
        }
    }
}

/// Builds a 4096-entry inverse tone curve LUT for a forward `ToneCurve`.
///
/// Uses closed-form evaluation for `Identity` and well-conditioned positive `Gamma`, warm-started
/// bracketed bisection (`<= 2^-24` interval width) for provably monotonic ascending `Lut` and
/// `Parametric` curves, and full-range 24-step bisection otherwise (flat, descending,
/// non-monotonic, or `NaN` curves, plus under-resolved `Gamma`).
pub(crate) fn build_inverse_trc_lut(curve: &ToneCurve) -> Vec<f32> {
    const N: usize = 4096;
    const DENOM: f64 = (N - 1) as f64;
    const STEP_EPS: f64 = 1.0 / 16_777_216.0;

    if matches!(curve, ToneCurve::Identity) || matches!(curve, ToneCurve::Gamma(g) if *g == 1.0) {
        return (0..N).map(|i| (i as f64 / DENOM) as f32).collect();
    }
    if let ToneCurve::Gamma(g) = curve {
        let inv_g = 1.0 / *g;
        if g.is_finite()
            && *g > 0.0
            && inv_g.is_finite()
            && (1.0 - STEP_EPS).powf(*g) < 1.0
        {
            let mut inv = Vec::with_capacity(N);
            inv.push(0.0);
            for i in 1..N - 1 {
                inv.push((i as f64 / DENOM).powf(inv_g).clamp(0.0, 1.0) as f32);
            }
            inv.push(1.0);
            return inv;
        }
    }

    let mut inv = Vec::with_capacity(N);
    let y0 = curve.eval(0.0);
    let y1 = curve.eval(1.0);
    if matches!(curve, ToneCurve::Lut(_) | ToneCurve::Parametric { .. })
        && y0.is_finite()
        && y1.is_finite()
        && y1 > y0
        && is_monotonic_ascending(curve)
    {
        let mut prev_lo = 0.0f64;
        let mut prev_x = 0.0f64;
        let mut prev_dx = 4.0 / DENOM;
        for i in 0..N {
            let target = i as f64 / DENOM;
            let mut lo = prev_lo;
            let mut hi = 1.0f64;
            let mut step = (prev_dx * 1.25).max(STEP_EPS * 4.0);
            for _ in 0..16 {
                let cand = lo + step;
                if cand >= 1.0 {
                    break;
                }
                if curve.eval(cand) >= target {
                    hi = cand;
                    break;
                }
                lo = cand;
                step *= 4.0;
            }
            for _ in 0..24 {
                if hi - lo <= STEP_EPS {
                    break;
                }
                let mid = 0.5 * (lo + hi);
                if curve.eval(mid) < target {
                    lo = mid;
                } else {
                    hi = mid;
                }
            }
            let x = 0.5 * (lo + hi);
            if i > 0 {
                prev_dx = (x - prev_x).max(STEP_EPS);
            }
            prev_x = x;
            prev_lo = lo;
            inv.push(x as f32);
        }
        return inv;
    }

    let ascending = y1 >= y0;
    for i in 0..N {
        let target = i as f64 / DENOM;
        let mut lo = 0.0f64;
        let mut hi = 1.0f64;
        for _ in 0..24 {
            let mid = 0.5 * (lo + hi);
            let ym = curve.eval(mid);
            if (ym < target) == ascending {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        inv.push((0.5 * (lo + hi)) as f32);
    }
    inv
}

#[inline]
fn map_lut_rgb(lut: &LutAToB, a_lut: &[[f32; 256]; 3], pcs: Pcs, m: Mat3f, rgb: [u8; 3]) -> [u8; 3] {
    let a = [a_lut[0][rgb[0] as usize], a_lut[1][rgb[1] as usize], a_lut[2][rgb[2] as usize]];
    let lin = mat3f_vec(m, eval_a2b_pre_a_to_xyz_d50(lut, pcs, a));
    [
        crate::mips::srgb_encode_linear(lin[0]),
        crate::mips::srgb_encode_linear(lin[1]),
        crate::mips::srgb_encode_linear(lin[2]),
    ]
}

/// Precomputed 8-bit TRC tables (`3 KiB`) and matrix-scaled column LUTs (`3 × 256 × 3 × 4 = 9 KiB`),
/// boxed so [`CompiledTransform`] stays compact on the stack.
pub(crate) struct MatrixShaperLuts {
    /// Unscaled source TRC values retained for [`CompiledTransform::apply_rgb_retargeted`].
    trc: [[f32; 256]; 3],
    /// `cols[ch][v][row] = matrix[row][ch] * trc[ch][v]`.
    cols: [[[f32; 3]; 256]; 3],
}

fn build_matrix_shaper_luts(trcs: &[ToneCurve; 3], m: Mat3f) -> Box<MatrixShaperLuts> {
    let mut luts = Box::new(MatrixShaperLuts {
        trc: [[0.0; 256]; 3],
        cols: [[[0.0; 3]; 256]; 3],
    });
    for (ch, curve) in trcs.iter().enumerate() {
        for i in 0..256 {
            let v = curve.eval(i as f64 / 255.0) as f32;
            luts.trc[ch][i] = v;
            luts.cols[ch][i] = [m[0][ch] * v, m[1][ch] * v, m[2][ch] * v];
        }
    }
    luts
}

#[inline]
fn apply_matrix_shaper_rgb(trc: &[[f32; 256]; 3], m: Mat3f, rgb: &mut [u8]) {
    let [lut_r, lut_g, lut_b] = trc;
    let srgb = crate::mips::srgb_table();
    for px in rgb.as_chunks_mut::<3>().0 {
        let (lr, lg, lb) = (lut_r[px[0] as usize], lut_g[px[1] as usize], lut_b[px[2] as usize]);
        px[0] = srgb.encode_linear_clamped(m[0][0] * lr + m[0][1] * lg + m[0][2] * lb);
        px[1] = srgb.encode_linear_clamped(m[1][0] * lr + m[1][1] * lg + m[1][2] * lb);
        px[2] = srgb.encode_linear_clamped(m[2][0] * lr + m[2][1] * lg + m[2][2] * lb);
    }
}

/// Compiled RGB or Gray 8-bit transform into an sRGB-transfer destination (`TargetSpace::Srgb` or
/// `TargetSpace::DisplayP3`).
pub(crate) enum CompiledTransform {
    MatrixShaper(Box<MatrixShaperLuts>),
    LutPipeline {
        lut: LutAToB,
        a_lut: Box<[[f32; 256]; 3]>,
        pcs: Pcs,
        xyz_to_dst: Mat3f,
    },
    Gray(GrayTransform),
}

impl CompiledTransform {
    /// Compiles an RGB or Gray `profile` into a relative-colorimetric transform targeting `target`.
    pub(crate) fn compile(profile: &Profile, target: TargetSpace) -> Option<Self> {
        match profile.color_space {
            DataColorSpace::Rgb => Self::compile_rgb(profile, target),
            DataColorSpace::Gray => GrayTransform::compile(profile, target).map(Self::Gray),
            DataColorSpace::Cmyk => None,
        }
    }

    /// Compiles an RGB `profile` into a relative-colorimetric transform targeting `target`.
    pub(crate) fn compile_rgb(profile: &Profile, target: TargetSpace) -> Option<Self> {
        if profile.color_space != DataColorSpace::Rgb {
            return None;
        }
        let xyz_to_dst = target.xyz_d50_to_linear();

        // Relative colorimetric priority (ICC.1-2022 §8.3): explicit A2B1 > Matrix+TRC > A2B0.
        if let Some(a2b1) = profile.a2b1.as_ref() {
            return Some(Self::LutPipeline {
                lut: a2b1.clone(),
                a_lut: build_rgb_a_lut(a2b1),
                pcs: profile.pcs,
                xyz_to_dst: mat3_to_f32(xyz_to_dst),
            });
        }
        if let Some((src_to_xyz, trcs)) = profile_rgb_matrix_trc(profile) {
            let fused = mat3_to_f32(mat3_mul(xyz_to_dst, src_to_xyz));
            return Some(Self::MatrixShaper(build_matrix_shaper_luts(&trcs, fused)));
        }
        if let Some(a2b0) = profile.a2b0.as_ref() {
            return Some(Self::LutPipeline {
                lut: a2b0.clone(),
                a_lut: build_rgb_a_lut(a2b0),
                pcs: profile.pcs,
                xyz_to_dst: mat3_to_f32(xyz_to_dst),
            });
        }
        None
    }

    /// Transforms straight-alpha RGBA8 pixels in place, preserving alpha.
    pub(crate) fn apply_rgba_in_place(&self, rgba: &mut [u8]) {
        let valid_len = rgba.len() - (rgba.len() % 4);
        match self {
            Self::MatrixShaper(luts) => {
                let [cr, cg, cb] = &luts.cols;
                let srgb = crate::mips::srgb_table();
                for px in rgba[..valid_len].as_chunks_mut::<4>().0 {
                    let r = cr[px[0] as usize];
                    let g = cg[px[1] as usize];
                    let b = cb[px[2] as usize];
                    px[0] = srgb.encode_linear_clamped(r[0] + g[0] + b[0]);
                    px[1] = srgb.encode_linear_clamped(r[1] + g[1] + b[1]);
                    px[2] = srgb.encode_linear_clamped(r[2] + g[2] + b[2]);
                }
            }
            Self::Gray(GrayTransform::Shaper { lut }) => {
                for px in rgba[..valid_len].as_chunks_mut::<4>().0 {
                    let y = lut[px[0] as usize];
                    px[0] = y;
                    px[1] = y;
                    px[2] = y;
                }
            }
            Self::LutPipeline { lut, a_lut, pcs, xyz_to_dst } => {
                let m = *xyz_to_dst;
                let pcs = *pcs;
                for px in rgba[..valid_len].as_chunks_mut::<4>().0 {
                    let out = map_lut_rgb(lut, a_lut, pcs, m, [px[0], px[1], px[2]]);
                    px[0] = out[0];
                    px[1] = out[1];
                    px[2] = out[2];
                }
            }
            Self::Gray(gt @ GrayTransform::Lut { .. }) => {
                for px in rgba[..valid_len].as_chunks_mut::<4>().0 {
                    let out = gt.map_luma(px[0]);
                    px[0] = out[0];
                    px[1] = out[1];
                    px[2] = out[2];
                }
            }
        }
    }

    /// Transforms packed RGB8 pixels in place.
    pub(crate) fn apply_rgb_in_place(&self, rgb: &mut [u8]) {
        match self {
            Self::MatrixShaper(luts) => {
                let [cr, cg, cb] = &luts.cols;
                let srgb = crate::mips::srgb_table();
                for px in rgb.as_chunks_mut::<3>().0 {
                    let r = cr[px[0] as usize];
                    let g = cg[px[1] as usize];
                    let b = cb[px[2] as usize];
                    *px = [
                        srgb.encode_linear_clamped(r[0] + g[0] + b[0]),
                        srgb.encode_linear_clamped(r[1] + g[1] + b[1]),
                        srgb.encode_linear_clamped(r[2] + g[2] + b[2]),
                    ];
                }
            }
            Self::Gray(GrayTransform::Shaper { lut }) => {
                for px in rgb.as_chunks_mut::<3>().0 {
                    let y = lut[px[0] as usize];
                    *px = [y, y, y];
                }
            }
            Self::LutPipeline { lut, a_lut, pcs, xyz_to_dst } => {
                let (m, pcs) = (*xyz_to_dst, *pcs);
                for px in rgb.as_chunks_mut::<3>().0 {
                    *px = map_lut_rgb(lut, a_lut, pcs, m, *px);
                }
            }
            Self::Gray(gt @ GrayTransform::Lut { .. }) => {
                for px in rgb.as_chunks_mut::<3>().0 {
                    *px = gt.map_luma(px[0]);
                }
            }
        }
    }

    /// Applies an RGB transform compiled from `profile` toward `target` in place, reusing
    /// precomputed TRC / `a_curves` LUTs and avoiding `LutAToB` clones.
    pub(crate) fn apply_rgb_retargeted(&self, profile: &Profile, target: TargetSpace, rgb: &mut [u8]) -> bool {
        if profile.color_space != DataColorSpace::Rgb {
            return false;
        }
        let xyz_to_dst = target.xyz_d50_to_linear();
        match self {
            Self::MatrixShaper(luts) => {
                let Some(src_to_xyz) = profile_rgb_to_xyz_d50(profile) else {
                    return false;
                };
                let m = mat3_to_f32(mat3_mul(xyz_to_dst, src_to_xyz));
                apply_matrix_shaper_rgb(&luts.trc, m, rgb);
                true
            }
            Self::LutPipeline { lut, a_lut, pcs, .. } => {
                let (m, pcs) = (mat3_to_f32(xyz_to_dst), *pcs);
                for px in rgb.as_chunks_mut::<3>().0 {
                    *px = map_lut_rgb(lut, a_lut, pcs, m, *px);
                }
                true
            }
            Self::Gray(_) => false,
        }
    }
}

/// Precomputes the 256-entry RGB8 lookup table for a Grayscale `LutAToB` pipeline using the exact
/// `f32::from(byte) * (1.0 / 255.0)` expression, preserving tinted/non-neutral RGB output.
fn build_gray_a2b_lut(lut: &LutAToB, pcs: Pcs, xyz_to_dst: Mat3f) -> Box<[[u8; 3]; 256]> {
    let mut table = Box::new([[0u8; 3]; 256]);
    for byte in 0..=u8::MAX {
        let inp = [f32::from(byte) * (1.0 / 255.0)];
        let xyz = eval_a2b_to_xyz_d50(lut, pcs, &inp);
        let lin = mat3f_vec(xyz_to_dst, xyz);
        table[usize::from(byte)] = [
            crate::mips::srgb_encode_linear(lin[0]),
            crate::mips::srgb_encode_linear(lin[1]),
            crate::mips::srgb_encode_linear(lin[2]),
        ];
    }
    table
}

/// Compiled Gray ICC profile transform targeting sRGB or Display P3 RGBA8/RGB8.
pub(crate) enum GrayTransform {
    Shaper {
        lut: [u8; 256],
    },
    Lut {
        lut: Box<[[u8; 3]; 256]>,
    },
}

impl GrayTransform {
    /// Compiles a Grayscale ICC profile targeting `target`.
    pub(crate) fn compile(profile: &Profile, target: TargetSpace) -> Option<Self> {
        if profile.color_space != DataColorSpace::Gray {
            return None;
        }
        let xyz_to_dst = target.xyz_d50_to_linear();
        if let Some(a2b1) = profile.a2b1.as_ref() {
            return Some(Self::Lut { lut: build_gray_a2b_lut(a2b1, profile.pcs, mat3_to_f32(xyz_to_dst)) });
        }
        if let Some(ref k_trc) = profile.gray_trc {
            // In D50 PCS, neutral linear luminance `y` maps to `y * D50`, which maps identically
            // to `[y, y, y]` in any D50-adapted RGB space (`M_dst^-1 * D50 == [1, 1, 1]`).
            let lut = std::array::from_fn(|i| {
                let y = k_trc.eval(i as f64 / 255.0) as f32;
                crate::mips::srgb_encode_linear(y)
            });
            return Some(Self::Shaper { lut });
        }
        if let Some(a2b0) = profile.a2b0.as_ref() {
            return Some(Self::Lut { lut: build_gray_a2b_lut(a2b0, profile.pcs, mat3_to_f32(xyz_to_dst)) });
        }
        None
    }

    /// Maps one 8-bit luminance channel to encoded RGB bytes in the target space.
    #[inline]
    pub(crate) fn map_luma(&self, g: u8) -> [u8; 3] {
        match self {
            Self::Shaper { lut } => {
                let y = lut[g as usize];
                [y, y, y]
            }
            Self::Lut { lut } => lut[g as usize],
        }
    }

    /// Converts packed 8-bit grayscale pixels into opaque sRGB/Display P3 RGBA8 bytes.
    #[allow(dead_code)]
    pub(crate) fn apply_gray_to_rgba(&self, gray: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(gray.len() * 4);
        match self {
            Self::Shaper { lut } => {
                for &g in gray {
                    let s = lut[g as usize];
                    out.extend_from_slice(&[s, s, s, 255]);
                }
            }
            Self::Lut { lut } => {
                for &g in gray {
                    let rgb = lut[g as usize];
                    out.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
                }
            }
        }
        out
    }
}

/// Source stage of a general profile-to-profile `f32` transform (maps source channels -> PCS XYZ D50).
enum F32Source {
    RgbMatrix { trc: [ToneCurve; 3], to_xyz: Mat3f },
    GrayCurve(ToneCurve),
    Lut { lut: LutAToB, pcs: Pcs },
}

/// Destination stage of a general profile-to-profile `f32` transform (maps PCS XYZ D50 -> dest channels).
enum F32Dest {
    RgbMatrix { from_xyz: Mat3f, inv_trc: [Vec<f32>; 3] },
    GrayCurve { inv_trc: Vec<f32> },
}

/// General ICC-to-ICC `f32` transform supporting RGB and Gray profiles (used by `jxl-oxide`'s
/// `ColorManagementSystem` and float colour-conversion tests).
#[allow(dead_code)]
pub(crate) struct F32Transform {
    in_channels: usize,
    out_channels: usize,
    src: F32Source,
    dst: F32Dest,
}

#[allow(dead_code)]
impl F32Transform {
    /// Compiles a transform from `src` profile to `dst` profile for the requested `intent`.
    pub(crate) fn compile(src: &Profile, dst: &Profile, intent: Intent) -> Option<Self> {
        let (in_channels, src_stage) = match src.color_space {
            DataColorSpace::Rgb => {
                let prefer_lut = match intent {
                    Intent::RelativeColorimetric | Intent::AbsoluteColorimetric => src.a2b1.as_ref(),
                    Intent::Perceptual | Intent::Saturation => select_a2b(src, intent),
                };
                if let Some(lut) = prefer_lut {
                    (3, F32Source::Lut { lut: lut.clone(), pcs: src.pcs })
                } else if let Some((mat, trc)) = profile_rgb_matrix_trc(src) {
                    (3, F32Source::RgbMatrix { trc, to_xyz: mat3_to_f32(mat) })
                } else {
                    let lut = select_a2b(src, intent)?;
                    (3, F32Source::Lut { lut: lut.clone(), pcs: src.pcs })
                }
            }
            DataColorSpace::Gray => {
                if let Some(ref k_trc) = src.gray_trc {
                    (1, F32Source::GrayCurve(k_trc.clone()))
                } else {
                    let lut = select_a2b(src, intent)?;
                    (1, F32Source::Lut { lut: lut.clone(), pcs: src.pcs })
                }
            }
            DataColorSpace::Cmyk => {
                let lut = select_a2b(src, intent)?;
                (4, F32Source::Lut { lut: lut.clone(), pcs: src.pcs })
            }
        };

        let (out_channels, dst_stage) = match dst.color_space {
            DataColorSpace::Rgb => {
                let (dst_to_xyz, [r_trc, g_trc, b_trc]) = profile_rgb_matrix_trc(dst)?;
                let from_xyz = mat3_to_f32(mat3_inv(dst_to_xyz)?);
                let r_inv = build_inverse_trc_lut(&r_trc);
                let g_same = g_trc.same_curve(&r_trc);
                let g_inv = if g_same { r_inv.clone() } else { build_inverse_trc_lut(&g_trc) };
                let b_inv = if b_trc.same_curve(&r_trc) {
                    r_inv.clone()
                } else if !g_same && b_trc.same_curve(&g_trc) {
                    g_inv.clone()
                } else {
                    build_inverse_trc_lut(&b_trc)
                };
                (3, F32Dest::RgbMatrix { from_xyz, inv_trc: [r_inv, g_inv, b_inv] })
            }
            DataColorSpace::Gray => {
                let k_trc = dst.gray_trc.as_ref()?;
                (1, F32Dest::GrayCurve { inv_trc: build_inverse_trc_lut(k_trc) })
            }
            DataColorSpace::Cmyk => return None,
        };

        Some(Self { in_channels, out_channels, src: src_stage, dst: dst_stage })
    }

    pub(crate) fn num_input_channels(&self) -> usize {
        self.in_channels
    }

    pub(crate) fn num_output_channels(&self) -> usize {
        self.out_channels
    }

    /// Evaluates one pixel in `f32` (input slice length `>= in_channels`, output slice length
    /// `>= out_channels`).
    #[inline]
    pub(crate) fn eval_pixel(&self, inp: &[f32], out: &mut [f32]) {
        let xyz = match &self.src {
            F32Source::RgbMatrix { trc, to_xyz } => {
                let lin = [
                    trc[0].eval_f32(inp[0]),
                    trc[1].eval_f32(inp[1]),
                    trc[2].eval_f32(inp[2]),
                ];
                mat3f_vec(*to_xyz, lin)
            }
            F32Source::GrayCurve(k_trc) => {
                let y = k_trc.eval_f32(inp[0]);
                [y * (D50_XYZ[0] as f32), y * (D50_XYZ[1] as f32), y * (D50_XYZ[2] as f32)]
            }
            F32Source::Lut { lut, pcs } => eval_a2b_to_xyz_d50(lut, *pcs, inp),
        };

        match &self.dst {
            F32Dest::RgbMatrix { from_xyz, inv_trc } => {
                let lin = mat3f_vec(*from_xyz, xyz);
                out[0] = eval_lut_1d(&inv_trc[0], lin[0]);
                out[1] = eval_lut_1d(&inv_trc[1], lin[1]);
                out[2] = eval_lut_1d(&inv_trc[2], lin[2]);
            }
            F32Dest::GrayCurve { inv_trc } => {
                out[0] = eval_lut_1d(inv_trc, xyz[1]);
            }
        }
    }

    /// Transforms planar `f32` channel slices in place (matching `jxl-oxide`'s `PreparedTransform`).
    pub(crate) fn transform_planar(&self, channels: &mut [&mut [f32]]) {
        let need = self.in_channels.max(self.out_channels);
        if channels.len() < need {
            return;
        }
        let len = channels[..need].iter().map(|c| c.len()).min().unwrap_or(0);
        let mut inp = [0.0f32; 4];
        let mut out = [0.0f32; 3];
        for i in 0..len {
            for (ch, slot) in inp.iter_mut().take(self.in_channels).enumerate() {
                *slot = channels[ch][i];
            }
            self.eval_pixel(&inp[..self.in_channels], &mut out[..self.out_channels]);
            for (ch, &val) in out.iter().take(self.out_channels).enumerate() {
                channels[ch][i] = val;
            }
        }
    }
}