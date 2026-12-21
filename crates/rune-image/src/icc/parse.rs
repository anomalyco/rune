//! Bounds-checked ICC v2/v4 binary profile parser (`#![forbid(unsafe_code)]`).
//!
//! Validates profile headers and tag tables against untrusted image inputs without panicking
//! or allocating unbounded buffers. Supports RGB and Gray profiles, `XYZ `, `sf32` (`chad`),
//! `curv` (identity, gamma, 1D LUT), `para` (types 0–4), `cicp`, `mft1`, `mft2`, and `mAB `.
#![forbid(unsafe_code)]

use super::MAX_PROFILE_BYTES;
use super::math::{Mat3, Mat3f, mat3_to_f32, rgb_to_xyz_d50, D65_XY};

/// Maximum number of tags accepted in an ICC profile directory.
const MAX_TAGS: usize = 1024;
/// Maximum number of entries in a 1D `curv` or `mft2` LUT table.
const MAX_CURVE_ENTRIES: usize = 65_536;
/// Maximum grid points per dimension in an `mft1`/`mft2`/`mAB ` CLUT (supports standard 65³ RGB
/// CLUTs while `MAX_CLUT_SAMPLES` bounds total table size via checked multiplication).
const MAX_CLUT_GRID: usize = 129;
/// Maximum total f32 samples stored in a parsed CLUT (`~8 MiB` ceiling).
const MAX_CLUT_SAMPLES: usize = 2_000_000;

/// Device colour space declared in the ICC header (bytes `16..20`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DataColorSpace {
    Rgb,
    Gray,
    Cmyk,
}

/// Profile Connection Space declared in the ICC header (bytes `20..24`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pcs {
    Xyz,
    Lab,
}

/// ICC rendering intent used when selecting `A2B*` LUT tags.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(dead_code)]
pub(crate) enum Intent {
    Perceptual,
    RelativeColorimetric,
    Saturation,
    AbsoluteColorimetric,
}

/// 1D Tone Reproduction Curve (`curv` or `para` tag).
#[derive(Clone, Debug)]
pub(crate) enum ToneCurve {
    Identity,
    Gamma(f64),
    Lut(Vec<f32>),
    Parametric { kind: u16, params: [f64; 7] },
}

impl ToneCurve {
    /// Evaluates the forward transfer function at `x` (clamped to `[0.0, 1.0]`).
    #[inline]
    pub(crate) fn eval(&self, x: f64) -> f64 {
        let x = x.clamp(0.0, 1.0);
        match self {
            Self::Identity => x,
            Self::Gamma(g) => x.powf(*g),
            Self::Lut(table) => eval_lut_1d(table, x as f32) as f64,
            Self::Parametric { kind, params } => {
                let [g, a, b, c, d, e, f] = *params;
                let y = match *kind {
                    0 => x.powf(g),
                    1 => {
                        let t = a * x + b;
                        if t > 0.0 { t.powf(g) } else { 0.0 }
                    }
                    2 => {
                        let t = a * x + b;
                        (if t > 0.0 { t.powf(g) } else { 0.0 }) + c
                    }
                    3 => {
                        if x >= d {
                            (a * x + b).max(0.0).powf(g)
                        } else {
                            c * x
                        }
                    }
                    4 => {
                        if x >= d {
                            (a * x + b).max(0.0).powf(g) + e
                        } else {
                            c * x + f
                        }
                    }
                    _ => x,
                };
                if y.is_finite() { y.clamp(0.0, 1.0) } else { 0.0 }
            }
        }
    }

    /// Evaluates the forward transfer function in `f32`.
    #[inline]
    pub(crate) fn eval_f32(&self, x: f32) -> f32 {
        match self {
            Self::Identity => x.clamp(0.0, 1.0),
            Self::Lut(table) => eval_lut_1d(table, x),
            _ => self.eval(f64::from(x)) as f32,
        }
    }

    /// Returns `true` when `self` and `other` have the same variant and bitwise-identical
    /// parameters (`f32::to_bits` / `f64::to_bits`).
    pub(crate) fn same_curve(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Identity, Self::Identity) => true,
            (Self::Gamma(a), Self::Gamma(b)) => a.to_bits() == b.to_bits(),
            (Self::Lut(a), Self::Lut(b)) => {
                a.len() == b.len()
                    && a.iter().zip(b.iter()).all(|(x, y)| x.to_bits() == y.to_bits())
            }
            (
                Self::Parametric { kind: ka, params: pa },
                Self::Parametric { kind: kb, params: pb },
            ) => ka == kb && pa.iter().zip(pb.iter()).all(|(x, y)| x.to_bits() == y.to_bits()),
            (Self::Identity, Self::Gamma(_) | Self::Lut(_) | Self::Parametric { .. })
            | (Self::Gamma(_), Self::Identity | Self::Lut(_) | Self::Parametric { .. })
            | (Self::Lut(_), Self::Identity | Self::Gamma(_) | Self::Parametric { .. })
            | (Self::Parametric { .. }, Self::Identity | Self::Gamma(_) | Self::Lut(_)) => false,
        }
    }
}

/// Evaluates a 1D lookup table with linear interpolation.
#[inline]
pub(crate) fn eval_lut_1d(table: &[f32], x: f32) -> f32 {
    let n = table.len();
    if n == 0 {
        return x.clamp(0.0, 1.0);
    }
    if n == 1 {
        return table[0];
    }
    let t = x.clamp(0.0, 1.0) * (n - 1) as f32;
    let i = (t as usize).min(n - 2);
    let frac = t - i as f32;
    table[i] + frac * (table[i + 1] - table[i])
}

/// PCS Lab encoding flavor: legacy ICC v2 `mft2` (`65280` L* scale) vs v4 `mAB `/8-bit `mft1`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LabEncoding {
    V4,
    V2Legacy16,
}

/// Parsed multi-dimensional LUT (`mft1`, `mft2`, or `mAB `).
#[derive(Clone, Debug)]
pub(crate) struct LutAToB {
    pub(crate) in_channels: usize,
    pub(crate) a_curves: Option<Vec<ToneCurve>>,
    pub(crate) clut: Option<ClutTable>,
    pub(crate) m_curves: Option<Vec<ToneCurve>>,
    pub(crate) matrix: Option<(Mat3f, [f32; 3])>,
    pub(crate) b_curves: Option<Vec<ToneCurve>>,
    pub(crate) lab_encoding: LabEncoding,
}

/// Multi-dimensional CLUT grid storing 3-channel output samples normalized to `[0.0, 1.0]`.
#[derive(Clone, Debug)]
pub(crate) struct ClutTable {
    /// Grid points per input axis: `[n, 1, 1, 1]` for Gray, `[nr, ng, nb, 1]` for RGB,
    /// `[nc, nm, ny, nk]` for 4-channel CMYK.
    pub(crate) grid: [usize; 4],
    pub(crate) data: Vec<f32>,
}

/// Parsed RGB Matrix + TRC tags.
#[derive(Clone, Debug)]
pub(crate) struct RgbMatrixTrc {
    pub(crate) r_xyz: [f64; 3],
    pub(crate) g_xyz: [f64; 3],
    pub(crate) b_xyz: [f64; 3],
    pub(crate) r_trc: ToneCurve,
    pub(crate) g_trc: ToneCurve,
    pub(crate) b_trc: ToneCurve,
}

/// Parsed ICC v4.4 `cicp` tag.
#[derive(Clone, Copy, Debug)]
pub(crate) struct CicpTag {
    pub(crate) primaries: u8,
    pub(crate) transfer: u8,
    pub(crate) matrix: u8,
}

/// Validated ICC v2/v4 profile representation.
#[derive(Clone, Debug)]
pub(crate) struct Profile {
    pub(crate) color_space: DataColorSpace,
    pub(crate) pcs: Pcs,
    pub(crate) wtpt: Option<[f64; 3]>,
    pub(crate) chad: Option<Mat3>,
    pub(crate) rgb_matrix: Option<RgbMatrixTrc>,
    pub(crate) gray_trc: Option<ToneCurve>,
    pub(crate) a2b0: Option<LutAToB>,
    pub(crate) a2b1: Option<LutAToB>,
    pub(crate) a2b2: Option<LutAToB>,
    pub(crate) cicp: Option<CicpTag>,
}

#[inline]
fn be_u16(bytes: &[u8], off: usize) -> Option<u16> {
    let s: [u8; 2] = bytes.get(off..off.checked_add(2)?)?.try_into().ok()?;
    Some(u16::from_be_bytes(s))
}

#[inline]
fn be_u32(bytes: &[u8], off: usize) -> Option<u32> {
    let s: [u8; 4] = bytes.get(off..off.checked_add(4)?)?.try_into().ok()?;
    Some(u32::from_be_bytes(s))
}

#[inline]
fn be_i32(bytes: &[u8], off: usize) -> Option<i32> {
    let s: [u8; 4] = bytes.get(off..off.checked_add(4)?)?.try_into().ok()?;
    Some(i32::from_be_bytes(s))
}

#[inline]
fn s15_fixed_16(bytes: &[u8], off: usize) -> Option<f64> {
    Some(f64::from(be_i32(bytes, off)?) / 65536.0)
}

fn parse_xyz(tag: &[u8]) -> Option<[f64; 3]> {
    if tag.len() < 20 || &tag[0..4] != b"XYZ " {
        return None;
    }
    let xyz = [s15_fixed_16(tag, 8)?, s15_fixed_16(tag, 12)?, s15_fixed_16(tag, 16)?];
    if xyz.iter().all(|v| v.is_finite()) { Some(xyz) } else { None }
}

fn parse_chad(tag: &[u8]) -> Option<Mat3> {
    if tag.len() < 44 || &tag[0..4] != b"sf32" {
        return None;
    }
    let mut m = [[0.0; 3]; 3];
    for r in 0..3 {
        for c in 0..3 {
            let v = s15_fixed_16(tag, 8 + (r * 3 + c) * 4)?;
            if !v.is_finite() {
                return None;
            }
            m[r][c] = v;
        }
    }
    Some(m)
}

fn parse_cicp(tag: &[u8]) -> Option<CicpTag> {
    if tag.len() < 12 || &tag[0..4] != b"cicp" {
        return None;
    }
    Some(CicpTag {
        primaries: tag[8],
        transfer: tag[9],
        matrix: tag[10],
    })
}

/// Parses a `curv` or `para` tag and returns `(curve, consumed_unpadded_bytes)`.
fn parse_curve_with_len(tag: &[u8]) -> Option<(ToneCurve, usize)> {
    let sig = tag.get(0..4)?;
    match sig {
        b"curv" => {
            let count = be_u32(tag, 8)? as usize;
            if count > MAX_CURVE_ENTRIES {
                return None;
            }
            let byte_len = 12usize.checked_add(count.checked_mul(2)?)?;
            if byte_len > tag.len() {
                return None;
            }
            let curve = match count {
                0 => ToneCurve::Identity,
                1 => {
                    let g = f64::from(be_u16(tag, 12)?) / 256.0;
                    if !g.is_finite() || g <= 0.0 {
                        return None;
                    }
                    ToneCurve::Gamma(g)
                }
                _ => {
                    let mut lut = Vec::new();
                    lut.try_reserve_exact(count).ok()?;
                    for i in 0..count {
                        let v = be_u16(tag, 12 + i * 2)?;
                        lut.push(f32::from(v) * (1.0 / 65535.0));
                    }
                    ToneCurve::Lut(lut)
                }
            };
            Some((curve, byte_len))
        }
        b"para" => {
            let kind = be_u16(tag, 8)?;
            let param_count: usize = match kind {
                0 => 1,
                1 => 3,
                2 => 4,
                3 => 5,
                4 => 7,
                _ => return None,
            };
            let byte_len = 12 + param_count * 4;
            if byte_len > tag.len() {
                return None;
            }
            let mut params = [0.0; 7];
            for (i, slot) in params.iter_mut().take(param_count).enumerate() {
                let v = s15_fixed_16(tag, 12 + i * 4)?;
                if !v.is_finite() {
                    return None;
                }
                *slot = v;
            }
            if params[0] <= 0.0 {
                return None;
            }
            Some((ToneCurve::Parametric { kind, params }, byte_len))
        }
        _ => None,
    }
}

fn parse_curve(tag: &[u8]) -> Option<ToneCurve> {
    parse_curve_with_len(tag).map(|(c, _)| c)
}

fn parse_curve_sequence(tag: &[u8], start: usize, count: usize) -> Option<Vec<ToneCurve>> {
    let mut off = start;
    let mut curves = Vec::with_capacity(count);
    for _ in 0..count {
        let slice = tag.get(off..)?;
        let (curve, len) = parse_curve_with_len(slice)?;
        curves.push(curve);
        let padded = (len.checked_add(3)?) & !3;
        off = off.checked_add(padded)?;
    }
    Some(curves)
}

fn parse_mft1(tag: &[u8], expected_in: usize) -> Option<LutAToB> {
    if tag.len() < 48 || &tag[0..4] != b"mft1" {
        return None;
    }
    let in_ch = usize::from(tag[8]);
    let out_ch = usize::from(tag[9]);
    let grid = usize::from(tag[10]);
    if in_ch != expected_in || out_ch != 3 || grid < 2 || grid > MAX_CLUT_GRID {
        return None;
    }

    let in_bytes = in_ch.checked_mul(256)?;
    let clut_nodes = checked_pow(grid, in_ch)?;
    let clut_samples = clut_nodes.checked_mul(out_ch)?;
    if clut_samples > MAX_CLUT_SAMPLES {
        return None;
    }
    let out_bytes = out_ch.checked_mul(256)?;
    let total = 48usize.checked_add(in_bytes)?.checked_add(clut_samples)?.checked_add(out_bytes)?;
    if total > tag.len() {
        return None;
    }

    let mut pos = 48usize;
    let mut a_curves = Vec::with_capacity(in_ch);
    for _ in 0..in_ch {
        let lut = tag[pos..pos + 256].iter().map(|&b| f32::from(b) * (1.0 / 255.0)).collect();
        a_curves.push(ToneCurve::Lut(lut));
        pos += 256;
    }

    let mut clut_data = Vec::new();
    clut_data.try_reserve_exact(clut_samples).ok()?;
    clut_data.extend(tag[pos..pos + clut_samples].iter().map(|&b| f32::from(b) * (1.0 / 255.0)));
    pos += clut_samples;

    let mut b_curves = Vec::with_capacity(out_ch);
    for _ in 0..out_ch {
        let lut = tag[pos..pos + 256].iter().map(|&b| f32::from(b) * (1.0 / 255.0)).collect();
        b_curves.push(ToneCurve::Lut(lut));
        pos += 256;
    }

    let grid_arr = match in_ch {
        4 => [grid, grid, grid, grid],
        3 => [grid, grid, grid, 1],
        _ => [grid, 1, 1, 1],
    };
    Some(LutAToB {
        in_channels: in_ch,
        a_curves: Some(a_curves),
        clut: Some(ClutTable { grid: grid_arr, data: clut_data }),
        m_curves: None,
        matrix: None,
        b_curves: Some(b_curves),
        lab_encoding: LabEncoding::V4,
    })
}

fn parse_mft2(tag: &[u8], expected_in: usize) -> Option<LutAToB> {
    if tag.len() < 52 || &tag[0..4] != b"mft2" {
        return None;
    }
    let in_ch = usize::from(tag[8]);
    let out_ch = usize::from(tag[9]);
    let grid = usize::from(tag[10]);
    let in_entries = usize::from(be_u16(tag, 48)?);
    let out_entries = usize::from(be_u16(tag, 50)?);
    if in_ch != expected_in
        || out_ch != 3
        || grid < 2
        || grid > MAX_CLUT_GRID
        || !(2..=4096).contains(&in_entries)
        || !(2..=4096).contains(&out_entries)
    {
        return None;
    }

    let in_curve_bytes = in_entries.checked_mul(2)?;
    let in_bytes = in_ch.checked_mul(in_curve_bytes)?;
    let clut_nodes = checked_pow(grid, in_ch)?;
    let clut_samples = clut_nodes.checked_mul(out_ch)?;
    if clut_samples > MAX_CLUT_SAMPLES {
        return None;
    }
    let clut_bytes = clut_samples.checked_mul(2)?;
    let out_curve_bytes = out_entries.checked_mul(2)?;
    let out_bytes = out_ch.checked_mul(out_curve_bytes)?;
    let total = 52usize.checked_add(in_bytes)?.checked_add(clut_bytes)?.checked_add(out_bytes)?;
    if total > tag.len() {
        return None;
    }

    let mut pos = 52usize;
    let mut a_curves = Vec::with_capacity(in_ch);
    for _ in 0..in_ch {
        let lut = tag[pos..pos + in_curve_bytes]
            .chunks_exact(2)
            .map(|b| f32::from(u16::from_be_bytes([b[0], b[1]])) * (1.0 / 65535.0))
            .collect();
        a_curves.push(ToneCurve::Lut(lut));
        pos += in_curve_bytes;
    }

    let mut clut_data = Vec::new();
    clut_data.try_reserve_exact(clut_samples).ok()?;
    clut_data.extend(
        tag[pos..pos + clut_bytes]
            .chunks_exact(2)
            .map(|b| f32::from(u16::from_be_bytes([b[0], b[1]])) * (1.0 / 65535.0)),
    );
    pos += clut_bytes;

    let mut b_curves = Vec::with_capacity(out_ch);
    for _ in 0..out_ch {
        let lut = tag[pos..pos + out_curve_bytes]
            .chunks_exact(2)
            .map(|b| f32::from(u16::from_be_bytes([b[0], b[1]])) * (1.0 / 65535.0))
            .collect();
        b_curves.push(ToneCurve::Lut(lut));
        pos += out_curve_bytes;
    }

    let grid_arr = match in_ch {
        4 => [grid, grid, grid, grid],
        3 => [grid, grid, grid, 1],
        _ => [grid, 1, 1, 1],
    };
    Some(LutAToB {
        in_channels: in_ch,
        a_curves: Some(a_curves),
        clut: Some(ClutTable { grid: grid_arr, data: clut_data }),
        m_curves: None,
        matrix: None,
        b_curves: Some(b_curves),
        lab_encoding: LabEncoding::V2Legacy16,
    })
}

fn parse_mab(tag: &[u8], expected_in: usize) -> Option<LutAToB> {
    if tag.len() < 32 || &tag[0..4] != b"mAB " {
        return None;
    }
    let in_ch = usize::from(tag[8]);
    let out_ch = usize::from(tag[9]);
    if in_ch != expected_in || out_ch != 3 {
        return None;
    }
    let b_off = be_u32(tag, 12)? as usize;
    let mat_off = be_u32(tag, 16)? as usize;
    let m_off = be_u32(tag, 20)? as usize;
    let clut_off = be_u32(tag, 24)? as usize;
    let a_off = be_u32(tag, 28)? as usize;

    // ICC.1-2022 §10.11 required structural invariants: B curves are required; A requires CLUT; M requires Matrix.
    if b_off == 0 || (a_off != 0 && clut_off == 0) || (m_off != 0 && mat_off == 0) {
        return None;
    }

    let b_curves = parse_curve_sequence(tag, b_off, out_ch)?;
    let a_curves = if a_off != 0 {
        Some(parse_curve_sequence(tag, a_off, in_ch)?)
    } else {
        None
    };
    let m_curves = if m_off != 0 {
        Some(parse_curve_sequence(tag, m_off, out_ch)?)
    } else {
        None
    };

    let matrix = if mat_off != 0 {
        if mat_off.checked_add(48)? > tag.len() {
            return None;
        }
        let mut m = [[0.0f64; 3]; 3];
        for r in 0..3 {
            for c in 0..3 {
                let v = s15_fixed_16(tag, mat_off + (r * 3 + c) * 4)?;
                if !v.is_finite() {
                    return None;
                }
                m[r][c] = v;
            }
        }
        let off = [
            s15_fixed_16(tag, mat_off + 36)? as f32,
            s15_fixed_16(tag, mat_off + 40)? as f32,
            s15_fixed_16(tag, mat_off + 44)? as f32,
        ];
        if !off.iter().all(|v| v.is_finite()) {
            return None;
        }
        Some((mat3_to_f32(m), off))
    } else {
        None
    };

    let clut = if clut_off != 0 {
        if clut_off.checked_add(20)? > tag.len() {
            return None;
        }
        let mut grid = [1usize; 4];
        let mut nodes = 1usize;
        for ax in 0..in_ch {
            let g = usize::from(tag[clut_off + ax]);
            if g < 2 || g > MAX_CLUT_GRID {
                return None;
            }
            grid[ax] = g;
            nodes = nodes.checked_mul(g)?;
        }
        let precision = tag[clut_off + 16];
        if precision != 1 && precision != 2 {
            return None;
        }
        let samples = nodes.checked_mul(out_ch)?;
        if samples > MAX_CLUT_SAMPLES {
            return None;
        }
        let data_start = clut_off + 20;
        let data_bytes = samples.checked_mul(usize::from(precision))?;
        if data_start.checked_add(data_bytes)? > tag.len() {
            return None;
        }
        let mut data = Vec::new();
        data.try_reserve_exact(samples).ok()?;
        if precision == 1 {
            for &b in &tag[data_start..data_start + data_bytes] {
                data.push(f32::from(b) * (1.0 / 255.0));
            }
        } else {
            let mut pos = data_start;
            for _ in 0..samples {
                data.push(f32::from(be_u16(tag, pos)?) * (1.0 / 65535.0));
                pos += 2;
            }
        }
        Some(ClutTable { grid, data })
    } else {
        None
    };

    Some(LutAToB {
        in_channels: in_ch,
        a_curves,
        clut,
        m_curves,
        matrix,
        b_curves: Some(b_curves),
        lab_encoding: LabEncoding::V4,
    })
}

fn parse_a2b(tag: &[u8], expected_in: usize) -> Option<LutAToB> {
    match tag.get(0..4)? {
        b"mft1" => parse_mft1(tag, expected_in),
        b"mft2" => parse_mft2(tag, expected_in),
        b"mAB " => parse_mab(tag, expected_in),
        _ => None,
    }
}

fn checked_pow(base: usize, exp: usize) -> Option<usize> {
    let mut acc = 1usize;
    for _ in 0..exp {
        acc = acc.checked_mul(base)?;
    }
    Some(acc)
}

/// Synthesizes an RGB Matrix+TRC from an ICC v4.4 `cicp` tag when recognised primaries & transfer
/// are present and explicit matrix/LUT tags are absent.
pub(crate) fn cicp_to_rgb_matrix_trc(cicp: CicpTag) -> Option<RgbMatrixTrc> {
    if cicp.matrix != 0 {
        return None;
    }
    let m = match cicp.primaries {
        1 => rgb_to_xyz_d50((0.64, 0.33), (0.30, 0.60), (0.15, 0.06), D65_XY)?,
        9 => rgb_to_xyz_d50((0.708, 0.292), (0.170, 0.797), (0.131, 0.046), D65_XY)?,
        11 => rgb_to_xyz_d50((0.68, 0.32), (0.265, 0.69), (0.15, 0.06), (0.314, 0.351))?,
        12 => rgb_to_xyz_d50((0.68, 0.32), (0.265, 0.69), (0.15, 0.06), D65_XY)?,
        _ => return None,
    };
    let trc = match cicp.transfer {
        1 | 6 | 14 | 15 => ToneCurve::Parametric {
            kind: 3,
            params: [1.0 / 0.45, 1.0 / 1.099, 0.099 / 1.099, 1.0 / 4.5, 0.081, 0.0, 0.0],
        },
        4 => ToneCurve::Gamma(2.2),
        5 => ToneCurve::Gamma(2.8),
        8 => ToneCurve::Identity,
        13 => ToneCurve::Parametric {
            kind: 3,
            params: [2.4, 1.0 / 1.055, 0.055 / 1.055, 1.0 / 12.92, 0.04045, 0.0, 0.0],
        },
        _ => return None,
    };
    Some(RgbMatrixTrc {
        r_xyz: [m[0][0], m[1][0], m[2][0]],
        g_xyz: [m[0][1], m[1][1], m[2][1]],
        b_xyz: [m[0][2], m[1][2], m[2][2]],
        r_trc: trc.clone(),
        g_trc: trc.clone(),
        b_trc: trc,
    })
}

/// Parses and validates an untrusted ICC v2/v4 profile slice.
///
/// Returns `None` on empty, oversized (`> MAX_PROFILE_BYTES`), truncated, corrupt, or non-RGB/Gray
/// profiles without panicking.
pub(crate) fn parse_profile(bytes: &[u8]) -> Option<Profile> {
    if bytes.len() < 132 || bytes.len() > MAX_PROFILE_BYTES {
        return None;
    }
    if &bytes[36..40] != b"acsp" {
        return None;
    }
    let declared_size = be_u32(bytes, 0)? as usize;
    if declared_size < 128 || declared_size > bytes.len() {
        return None;
    }
    let version_major = bytes[8];
    if version_major < 2 || version_major > 5 {
        return None;
    }
    let color_space = match &bytes[16..20] {
        b"RGB " => DataColorSpace::Rgb,
        b"GRAY" => DataColorSpace::Gray,
        b"CMYK" => DataColorSpace::Cmyk,
        _ => return None,
    };
    let pcs = match &bytes[20..24] {
        b"XYZ " => Pcs::Xyz,
        b"Lab " => Pcs::Lab,
        _ => return None,
    };

    let tag_count = be_u32(bytes, 128)? as usize;
    if tag_count == 0 || tag_count > MAX_TAGS {
        return None;
    }
    let table_end = 132usize.checked_add(tag_count.checked_mul(12)?)?;
    if table_end > bytes.len() {
        return None;
    }

    let expected_in = match color_space {
        DataColorSpace::Rgb => 3,
        DataColorSpace::Gray => 1,
        DataColorSpace::Cmyk => 4,
    };

    let mut r_xyz = None;
    let mut g_xyz = None;
    let mut b_xyz = None;
    let mut r_trc = None;
    let mut g_trc = None;
    let mut b_trc = None;
    let mut gray_trc = None;
    let mut wtpt = None;
    let mut chad = None;
    let mut a2b0 = None;
    let mut a2b1 = None;
    let mut a2b2 = None;
    let mut cicp = None;

    for i in 0..tag_count {
        let base = 132 + i * 12;
        let sig: [u8; 4] = bytes[base..base + 4].try_into().ok()?;
        let off = be_u32(bytes, base + 4)? as usize;
        let size = be_u32(bytes, base + 8)? as usize;
        let end = off.checked_add(size)?;
        if off < 128 || size < 8 || end > bytes.len() {
            return None;
        }
        let tag = &bytes[off..end];
        match &sig {
            b"rXYZ" => r_xyz = Some(parse_xyz(tag)?),
            b"gXYZ" => g_xyz = Some(parse_xyz(tag)?),
            b"bXYZ" => b_xyz = Some(parse_xyz(tag)?),
            b"rTRC" => r_trc = Some(parse_curve(tag)?),
            b"gTRC" => g_trc = Some(parse_curve(tag)?),
            b"bTRC" => b_trc = Some(parse_curve(tag)?),
            b"kTRC" => gray_trc = Some(parse_curve(tag)?),
            b"wtpt" => wtpt = parse_xyz(tag),
            b"chad" => chad = parse_chad(tag),
            b"A2B0" => a2b0 = parse_a2b(tag, expected_in),
            b"A2B1" => a2b1 = parse_a2b(tag, expected_in),
            b"A2B2" => a2b2 = parse_a2b(tag, expected_in),
            b"cicp" => cicp = parse_cicp(tag),
            _ => {}
        }
    }

    let rgb_matrix = match (r_xyz, g_xyz, b_xyz, r_trc, g_trc, b_trc) {
        (Some(r_xyz), Some(g_xyz), Some(b_xyz), Some(r_trc), Some(g_trc), Some(b_trc)) => {
            Some(RgbMatrixTrc { r_xyz, g_xyz, b_xyz, r_trc, g_trc, b_trc })
        }
        _ => None,
    };

    Some(Profile {
        color_space,
        pcs,
        wtpt,
        chad,
        rgb_matrix,
        gray_trc,
        a2b0,
        a2b1,
        a2b2,
        cicp,
    })
}