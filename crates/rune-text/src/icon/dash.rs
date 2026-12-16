//! SVG `stroke-dasharray`, `stroke-dashoffset`, and `pathLength` support for monochrome icons.
//!
//! Matches Chromium/Skia semantics: odd-length dash arrays repeat to even length, all-zero dash
//! arrays draw solid, `pathLength` scales both dash array and dash offset by
//! `actual_length / path_length`, and SMIL interpolation repeats mismatched even lists to their
//! least common multiple (within `MAX_DASH_ARRAY`), falling back to a discrete midpoint step when
//! one keyframe is `none` or the LCM exceeds the cap.

use rune_svg::Cap;

use crate::path_stroke::PathBuf;
use crate::path_stroke::dash::{self as path_dash, DashScratch, EmitDashResult};

/// Maximum entries in a normalized (even-length) `stroke-dasharray`.
pub(crate) const MAX_DASH_ARRAY: usize = 32;
/// Maximum finite magnitude for dash lengths, offsets, and `pathLength`.
pub(crate) const MAX_DASH_VAL: f32 = 65_536.0;
/// Cap on estimated dash segments per stroked path so microscopic intervals never stall frames.
pub(crate) const MAX_DASH_SEGMENTS: usize = 2048;
/// Cap on total path-measurement steps (segments plus curve subdivisions) per stroked path so
/// huge control-point coordinates or tiny flatness tolerances cannot stall the UI thread or
/// allocate unbounded contour segments.
pub(crate) const MAX_DASH_SUBDIVISIONS: usize = 8192;
/// Minimum finite resolution scale accepted before icon dashing falls back to solid.
const MIN_DASH_RES_SCALE: f32 = 1e-4;
/// Maximum finite resolution scale accepted before icon dashing falls back to solid.
const MAX_DASH_RES_SCALE: f32 = 1e4;

/// Normalized SVG `stroke-dasharray`: `len == 0` means `none`, otherwise even `2..=MAX_DASH_ARRAY`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DashArray {
    pub(crate) vals: [f32; MAX_DASH_ARRAY],
    pub(crate) len: u8,
}

impl DashArray {
    pub(crate) const NONE: Self = Self { vals: [0.0; MAX_DASH_ARRAY], len: 0 };

    #[inline]
    pub(crate) fn is_none(self) -> bool {
        self.len == 0
    }

    #[inline]
    pub(crate) fn zeros(len: u8) -> Self {
        Self { vals: [0.0; MAX_DASH_ARRAY], len }
    }

    #[inline]
    pub(crate) fn as_slice(&self) -> &[f32] {
        &self.vals[..self.len as usize]
    }
}

impl Default for DashArray {
    fn default() -> Self {
        Self::NONE
    }
}

/// Resolved stroke dashing parameters handed to `area::render_aaa`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StrokeDashSpec {
    pub(crate) array: DashArray,
    pub(crate) offset: f32,
    pub(crate) path_length: Option<f32>,
}

/// Normalized SVG viewport diagonal (`sqrt(w^2 + h^2) / sqrt(2)`) used to resolve `%` lengths.
#[inline]
pub(crate) fn view_box_diagonal(vb: [f32; 4]) -> f32 {
    ((vb[2] as f64).hypot(vb[3] as f64) * std::f64::consts::FRAC_1_SQRT_2) as f32
}

/// Parses an SVG `pathLength` attribute (non-negative finite `<number>`).
pub(crate) fn parse_path_length(raw: &str) -> Option<f32> {
    let v = raw.trim().parse::<f32>().ok()?;
    (v.is_finite() && v >= 0.0).then(|| v.min(MAX_DASH_VAL))
}

/// Parses one length token for `stroke-dashoffset` or a `stroke-dasharray` entry (bare number,
/// `px`, or `%` against `vb_diag`). Rejects negative values unless `signed` is true.
pub(crate) fn parse_dash_len(raw: &str, vb_diag: f32, signed: bool) -> Option<f32> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    let val = if let Some(p) = t.strip_suffix('%') {
        let n = p.trim().parse::<f32>().ok()?;
        n * (vb_diag / 100.0)
    } else if let Some(p) = t.strip_suffix("px") {
        p.trim().parse::<f32>().ok()?
    } else {
        t.parse::<f32>().ok()?
    };
    if !val.is_finite() {
        return None;
    }
    if !signed && val < 0.0 {
        return None;
    }
    Some(if signed { val.clamp(-MAX_DASH_VAL, MAX_DASH_VAL) } else { val.clamp(0.0, MAX_DASH_VAL) })
}

/// Parses an SVG `stroke-dasharray` value (or a SMIL `by`/`additive="sum"` delta when `is_delta`
/// is true). Odd-length lists are repeated once to even length per SVG 2 / Chromium.
pub(crate) fn parse_dash_array(raw: &str, vb_diag: f32, is_delta: bool) -> Option<DashArray> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    if t == "none" {
        return (!is_delta).then_some(DashArray::NONE);
    }

    let mut vals = [0.0f32; MAX_DASH_ARRAY];
    let mut count = 0usize;
    let mut seen_comma = false;
    let bytes = t.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b',' {
            if count == 0 || seen_comma {
                return None;
            }
            seen_comma = true;
            i += 1;
            continue;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b',' {
            i += 1;
        }
        let v = parse_dash_len(&t[start..i], vb_diag, is_delta)?;
        if count >= MAX_DASH_ARRAY {
            return None;
        }
        vals[count] = v;
        count += 1;
        seen_comma = false;
    }
    if count == 0 || seen_comma {
        return None;
    }
    if count % 2 == 1 {
        if count * 2 > MAX_DASH_ARRAY {
            return None;
        }
        for j in 0..count {
            vals[count + j] = vals[j];
        }
        count *= 2;
    }
    Some(DashArray { vals, len: count as u8 })
}

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

fn lcm_bounded(a: usize, b: usize) -> Option<usize> {
    if a == 0 || b == 0 {
        return None;
    }
    let l = (a / gcd(a, b)).checked_mul(b)?;
    (l <= MAX_DASH_ARRAY).then_some(l)
}

/// True when two normalized dash arrays represent the same pattern within tolerance.
pub(crate) fn dash_eq(a: DashArray, b: DashArray) -> bool {
    if a.len == 0 && b.len == 0 {
        return true;
    }
    let Some(l) = lcm_bounded(a.len as usize, b.len as usize) else {
        return false;
    };
    (0..l).all(|i| (a.vals[i % a.len as usize] - b.vals[i % b.len as usize]).abs() <= 1e-6)
}

/// Euclidean distance between two dash arrays (used by SMIL `calcMode="paced"`).
pub(crate) fn dash_distance(a: DashArray, b: DashArray) -> f32 {
    let Some(l) = lcm_bounded(a.len as usize, b.len as usize) else {
        return 0.0;
    };
    let sq: f32 = (0..l)
        .map(|i| {
            let d = b.vals[i % b.len as usize] - a.vals[i % a.len as usize];
            d * d
        })
        .sum();
    sq.sqrt()
}

/// Interpolates between two dash arrays at `frac`, repeating mismatched even lists to their LCM
/// (matching Chromium), or falling back to a midpoint step for `none` / over-cap LCM.
pub(crate) fn lerp_dash_array(a: DashArray, b: DashArray, frac: f32, is_delta: bool) -> DashArray {
    let Some(l) = lcm_bounded(a.len as usize, b.len as usize) else {
        return if frac < 0.5 { a } else { b };
    };
    let mut vals = [0.0f32; MAX_DASH_ARRAY];
    for (i, slot) in vals.iter_mut().enumerate().take(l) {
        let av = a.vals[i % a.len as usize];
        let bv = b.vals[i % b.len as usize];
        let out = av + (bv - av) * frac;
        let v = if out.is_finite() { out } else { bv };
        *slot = if is_delta { v.clamp(-MAX_DASH_VAL, MAX_DASH_VAL) } else { v.clamp(0.0, MAX_DASH_VAL) };
    }
    DashArray { vals, len: l as u8 }
}

/// Element-wise addition for SMIL `by` and `additive="sum"` on `stroke-dasharray`.
pub(crate) fn add_dash_array(base: DashArray, delta: DashArray, clamp_nonneg: bool) -> Option<DashArray> {
    let l = lcm_bounded(base.len as usize, delta.len as usize)?;
    let mut vals = [0.0f32; MAX_DASH_ARRAY];
    for (i, slot) in vals.iter_mut().enumerate().take(l) {
        let out = base.vals[i % base.len as usize] + delta.vals[i % delta.len as usize];
        if !out.is_finite() {
            return None;
        }
        *slot = if clamp_nonneg { out.clamp(0.0, MAX_DASH_VAL) } else { out.clamp(-MAX_DASH_VAL, MAX_DASH_VAL) };
    }
    Some(DashArray { vals, len: l as u8 })
}

/// Outcome of single-pass dashing into a caller-supplied [`PathBuf`] scratch buffer.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub(crate) enum DashResult {
    /// Draw the stroke undashed (e.g. all-zero dasharray or microscopic interval cap fallback).
    Solid,
    /// Dash pattern yields zero visible segments (draw nothing).
    Empty,
    /// Dashed subpaths were written into `out`.
    Dashed,
}

/// Result of dashing a path into an owned [`PathBuf`] (convenience wrapper for tests).
#[cfg(test)]
pub(crate) enum DashOutcome {
    Solid,
    Empty,
    #[allow(dead_code)]
    Dashed(PathBuf),
}

/// Applies `spec` (including `pathLength` normalization and segment-count bounds) to `user` in a
/// single bounded contour-measurement pass, writing dashed subpaths directly into `out`.
pub(crate) fn apply_dash_into(
    user: &PathBuf,
    spec: &StrokeDashSpec,
    cap: Cap,
    res: f32,
    scratch: &mut DashScratch,
    out: &mut PathBuf,
) -> DashResult {
    if !(MIN_DASH_RES_SCALE..=MAX_DASH_RES_SCALE).contains(&res) || !spec.offset.is_finite() {
        return DashResult::Solid;
    }
    let raw = spec.array.as_slice();
    if raw.len() < 2 || (raw.len() & 1) != 0 {
        return DashResult::Solid;
    }
    if raw.iter().any(|&v| !v.is_finite() || v < 0.0) {
        return DashResult::Solid;
    }
    let raw_sum: f64 = raw.iter().map(|&v| v as f64).sum();
    if !raw_sum.is_finite() || raw_sum <= 0.0 {
        return DashResult::Solid;
    }

    let mut budget = MAX_DASH_SUBDIVISIONS;
    let Some(total_len) = path_dash::measure_contours(user, res, &mut budget, scratch) else {
        return DashResult::Solid;
    };
    if !total_len.is_finite() || total_len <= 0.0 {
        return DashResult::Solid;
    }

    let scale: f64 = match spec.path_length {
        None => 1.0,
        Some(pl) if !pl.is_finite() || pl < 0.0 => return DashResult::Solid,
        Some(pl) if pl > 0.0 => total_len / pl as f64,
        // SVG 2: pathLength="0" scales 0 -> 0 and >0 -> +infinity.
        Some(_) => {
            if spec.offset == 0.0 {
                if raw[0] > 0.0 {
                    return DashResult::Solid;
                }
                if cap == Cap::Butt {
                    return DashResult::Empty;
                }
                (total_len * 4.0) / raw_sum
            } else {
                return DashResult::Empty;
            }
        }
    };
    if !scale.is_finite() || scale <= 0.0 {
        return DashResult::Solid;
    }

    let mut scaled = [0.0f32; MAX_DASH_ARRAY];
    let mut interval_len = 0.0f64;
    for (i, &v) in raw.iter().enumerate() {
        let sv = (v as f64 * scale) as f32;
        if !sv.is_finite() || sv < 0.0 {
            return DashResult::Solid;
        }
        scaled[i] = sv;
        interval_len += sv as f64;
    }
    if !interval_len.is_finite() || interval_len <= 0.0 {
        return DashResult::Solid;
    }
    let scaled_slice = &scaled[..raw.len()];
    let interval_len_f32: f32 = scaled_slice.iter().sum();
    if !interval_len_f32.is_finite() || interval_len_f32 <= 0.0 {
        return DashResult::Solid;
    }

    let scaled_offset = (spec.offset as f64 * scale) as f32;
    if !scaled_offset.is_finite() {
        return DashResult::Solid;
    }

    // Bound total emitted dash segments to keep icon rasterization fast even for hostile or
    // near-zero animated dash intervals (e.g. from="0" to="10" at t = 0.001).
    let est_segments = (total_len / interval_len) * (scaled_slice.len() / 2) as f64;
    if !est_segments.is_finite() || est_segments > MAX_DASH_SEGMENTS as f64 {
        let all_on_zero = scaled_slice.iter().step_by(2).all(|&v| v == 0.0);
        return if all_on_zero && cap == Cap::Butt { DashResult::Empty } else { DashResult::Solid };
    }

    match path_dash::emit_dashed(scratch, scaled_slice, scaled_offset, MAX_DASH_SEGMENTS, out) {
        EmitDashResult::Dashed => DashResult::Dashed,
        EmitDashResult::Empty => DashResult::Empty,
        EmitDashResult::BudgetExceeded => {
            let all_on_zero = scaled_slice.iter().step_by(2).all(|&v| v == 0.0);
            if all_on_zero && cap == Cap::Butt { DashResult::Empty } else { DashResult::Solid }
        }
    }
}

/// Applies `spec` to `user`, returning an owned [`DashOutcome`].
#[cfg(test)]
pub(crate) fn apply_dash(user: &PathBuf, spec: &StrokeDashSpec, cap: Cap, res: f32) -> DashOutcome {
    let mut scratch = DashScratch::default();
    let mut out = PathBuf::new();
    match apply_dash_into(user, spec, cap, res, &mut scratch, &mut out) {
        DashResult::Solid => DashOutcome::Solid,
        DashResult::Empty => DashOutcome::Empty,
        DashResult::Dashed => DashOutcome::Dashed(out),
    }
}

/// Measures the total arc length of `path` using the exact same contour subdivision tolerance and
/// per-contour `f32` accumulation as Chromium/Skia dashing.
#[cfg(test)]
pub(crate) fn measure_path_length(path: &PathBuf, res_scale: f32) -> Option<f64> {
    let mut budget = MAX_DASH_SUBDIVISIONS;
    measure_path_length_with_budget(path, res_scale, &mut budget)
}

/// Like [`measure_path_length`], decrementing `budget` once per path verb and once per curve
/// subdivision so callers can observe or tighten the exact step bound.
#[cfg(test)]
pub(super) fn measure_path_length_with_budget(
    path: &PathBuf,
    res_scale: f32,
    budget: &mut usize,
) -> Option<f64> {
    if !(MIN_DASH_RES_SCALE..=MAX_DASH_RES_SCALE).contains(&res_scale) {
        return None;
    }
    let mut scratch = DashScratch::default();
    path_dash::measure_contours(path, res_scale, budget, &mut scratch)
}