//! Analytic Gaussian rounded-box shadow shading and per-row `ShadowRow` reuse, matching
//! `shader.wgsl`.

use rune_paint::dither::dither_alpha;

use super::{clamp01, scale4, sd_rounded};
use rune_paint::{Instance, shader_consts};

/// shader.wgsl's `SHADOW_INSIDE`.
pub(crate) use shader_consts::SHADOW_INSIDE;

fn gaussian(x: f32, sigma: f32) -> f32 {
    (-(x * x) / (2.0 * sigma * sigma)).exp() / ((2.0 * shader_consts::CONTINUOUS_PI).sqrt() * sigma)
}

fn erf(x: f32) -> f32 {
    let [a1, a2, a3] = shader_consts::ERF_POLY;
    let s = if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else {
        0.0
    };
    let a = x.abs();
    // From 5.5 on, `s / r⁴` is under half an ulp of 1: the result is `s` exactly.
    if a >= 5.5 {
        return s;
    }
    let r = 1.0 + (a1 + (a2 + a3 * (a * a)) * a) * a;
    let r = r * r;
    s - s / (r * r)
}

pub(super) fn shadow_radii(i: &Instance, half: [f32; 2]) -> [f32; 4] {
    let m = half[0].min(half[1]);
    let raw = if i.uv[2] > 0.0 {
        [i.radii[0]; 4]
    } else {
        i.radii
    };
    raw.map(|r| r.abs().min(m))
}

#[inline]
fn shadow_span(y: f32, radii: [f32; 4], half: [f32; 2]) -> (f32, f32) {
    let [cl, cr] = if y > 0.0 {
        [radii[3], radii[2]]
    } else {
        [radii[0], radii[1]]
    };
    let dl = (half[1] - cl - y.abs()).min(0.0);
    let dr = (half[1] - cr - y.abs()).min(0.0);
    let left = half[0] - cl + (cl * cl - dl * dl).max(0.0).sqrt();
    let right = half[0] - cr + (cr * cr - dr * dr).max(0.0).sqrt();
    (left, right)
}

fn shadow_x(x: f32, y: f32, sigma: f32, radii: [f32; 4], half: [f32; 2]) -> f32 {
    let (left, right) = shadow_span(y, radii, half);
    let k = 0.5f32.sqrt() / sigma;
    (0.5 + 0.5 * erf((x + left) * k)) - (0.5 + 0.5 * erf((x - right) * k))
}

/// Whether `p` lies at least `SHADOW_INSIDE_SIGMA * sigma` inside the rounded box of half-size
/// `half` and uniform corner radius `corner`, matching `shader.wgsl`'s `shadow` early return.
#[inline]
fn shadow_inside(p: [f32; 2], half: [f32; 2], corner: f32, sigma: f32) -> bool {
    let qx = p[0].abs() - half[0] + corner;
    let qy = p[1].abs() - half[1] + corner;
    if !(qx.is_finite() && qy.is_finite()) {
        return false;
    }
    let mx = qx.max(0.0);
    let my = qy.max(0.0);
    let d = (mx * mx + my * my).sqrt() + qx.max(qy).min(0.0) - corner;
    d <= -shader_consts::SHADOW_INSIDE_SIGMA * sigma
}

/// `shadow`.
pub(super) fn shadow(p: [f32; 2], half: [f32; 2], sigma: f32, radii: [f32; 4]) -> f32 {
    let corner = radii[0].max(radii[1]).max(radii[2]).max(radii[3]);
    if shadow_inside(p, half, corner, sigma) {
        return SHADOW_INSIDE;
    }
    let (lo, hi) = (p[1] - half[1], p[1] + half[1]);
    if lo > hi || !lo.is_finite() || !hi.is_finite() {
        return 0.0;
    }
    let start = (-shader_consts::SHADOW_WINDOW_SIGMA * sigma).clamp(lo, hi);
    let end = (shader_consts::SHADOW_WINDOW_SIGMA * sigma).clamp(lo, hi);
    let step = (end - start) / shader_consts::SHADOW_SAMPLES as f32;
    let mut y = start + step * 0.5;
    let mut v = 0.0;
    for _ in 0..shader_consts::SHADOW_SAMPLES {
        v += shadow_x(p[0], p[1] - y, sigma, radii, half) * gaussian(y, sigma) * step;
        y += step;
    }
    v
}

/// `shadow` for one row of a `KIND_SHADOW`: what its four y samples take from the row alone
/// (each sample's left and right curved extents and Gaussian weight), so a pixel costs only its
/// erf pairs. The arithmetic and its order are `shadow`'s.
pub(crate) struct ShadowRow {
    /// The row's centre relative to the shadow's centre.
    y: f32,
    py: f32,
    samples: [(f32, f32, f32); shader_consts::SHADOW_SAMPLES],
    step: f32,
    half: [f32; 2],
    sigma: f32,
    corner: f32,
    k: f32,
    /// Within `|x| <= mid.0` every sample's erf pair is exactly `1 - 0`: the row's value there is
    /// `mid.1` whatever `x` is.
    pub mid: (f32, f32),
    /// Beyond `|x| >= zero_reach` (or whenever `step == 0.0`), every sample's erf pair cancels
    /// to exact `0.0` and `inside(x)` is false.
    zero_reach: f32,
}

impl ShadowRow {
    /// What a pixel's sum depends on besides its `x`: rows that share it share every column's.
    pub(crate) fn key(&self) -> [u32; shader_consts::SHADOW_SAMPLES * 3 + 1] {
        let mut k = [self.step.to_bits(); shader_consts::SHADOW_SAMPLES * 3 + 1];
        for (n, &(l, r, g)) in self.samples.iter().enumerate() {
            k[n * 3] = l.to_bits();
            k[n * 3 + 1] = r.to_bits();
            k[n * 3 + 2] = g.to_bits();
        }
        k
    }

    /// Whether `x` (from the shadow's centre) is in the interior `shadow` returns
    /// `SHADOW_INSIDE` for.
    pub(crate) fn inside(&self, x: f32) -> bool {
        shadow_inside([x, self.y], self.half, self.corner, self.sigma)
    }

    /// The run of `x` (from the shadow's centre, `|x| <= reach`) where this row's colour doesn't
    /// change, and its blur there: the interior, on a row that crosses it, else the middle.
    pub(crate) fn flat(&self) -> Option<(f32, f32)> {
        // Signed distance is monotonically non-decreasing in `|x|`, so this row crosses the
        // interior iff `inside(0.0)` holds; when it does, never fall back to `self.mid` because
        // `self.mid.1` can differ from `SHADOW_INSIDE` by a ULP.
        if self.inside(0.0) {
            let m = shader_consts::SHADOW_INSIDE_SIGMA * self.sigma;
            let qy = self.y.abs() - self.half[1] + self.corner;
            let raw = if qy <= 0.0 {
                self.half[0] - m
            } else {
                let r_in = self.corner - m;
                self.half[0] - self.corner + (r_in * r_in - qy * qy).max(0.0).sqrt()
            };
            let reach = if self.inside(raw) { raw } else { raw - raw.abs() * 1e-6 - 1e-3 };
            return (reach > 0.0 && self.inside(reach)).then_some((reach, SHADOW_INSIDE));
        }
        (self.mid.0 > 0.0).then_some(self.mid)
    }

    /// Whether this row's vertical blur window collapsed (`step == 0.0`), making the shadow
    /// integral provably `0.0` at every `x`.
    #[inline]
    pub(crate) fn is_zero_row(&self) -> bool {
        self.step == 0.0
    }

    /// Whether `x` (from the shadow's centre) lies strictly beyond every sample's erf support
    /// (and outside `inside(x)`), where `shadow` returns exact `0.0`.
    #[inline]
    pub(crate) fn is_zero(&self, x: f32) -> bool {
        self.step == 0.0 || x.abs() >= self.zero_reach
    }

    /// The erf sum at `x` (from the shadow's centre), outside the interior.
    pub(crate) fn sum(&self, x: f32) -> f32 {
        if self.step == 0.0 || x.abs() >= self.zero_reach {
            return 0.0;
        }
        if x.abs() <= self.mid.0 {
            return self.mid.1;
        }
        let mut v = 0.0;
        for &(left, right, g) in &self.samples {
            let sx =
                (0.5 + 0.5 * erf((x + left) * self.k)) - (0.5 + 0.5 * erf((x - right) * self.k));
            v += sx * g * self.step;
        }
        v
    }
}

fn shadow_row_for(y: f32, py: f32, half: [f32; 2], sigma: f32, radii: [f32; 4]) -> ShadowRow {
    let corner = radii[0].max(radii[1]).max(radii[2]).max(radii[3]);
    let (lo, hi) = (y - half[1], y + half[1]);
    if lo > hi || !lo.is_finite() || !hi.is_finite() || !sigma.is_finite() || sigma <= 0.0 {
        return ShadowRow {
            y,
            py,
            samples: [(0.0, 0.0, 0.0); shader_consts::SHADOW_SAMPLES],
            step: 0.0,
            half: [0.0, 0.0],
            sigma,
            corner: 0.0,
            k: 0.0,
            mid: (-1.0, 0.0),
            zero_reach: 0.0,
        };
    }
    let start = (-shader_consts::SHADOW_WINDOW_SIGMA * sigma).clamp(lo, hi);
    let end = (shader_consts::SHADOW_WINDOW_SIGMA * sigma).clamp(lo, hi);
    let step = (end - start) / shader_consts::SHADOW_SAMPLES as f32;
    if step == 0.0 {
        return ShadowRow {
            y,
            py,
            samples: [(0.0, 0.0, 0.0); shader_consts::SHADOW_SAMPLES],
            step: 0.0,
            half,
            sigma,
            corner,
            k: 0.0,
            mid: (-1.0, 0.0),
            zero_reach: 0.0,
        };
    }
    let mut s = start + step * 0.5;
    let samples = std::array::from_fn(|_| {
        let at = s;
        s += step;
        let (left, right) = shadow_span(y - at, radii, half);
        (left, right, gaussian(at, sigma))
    });
    let k = 0.5f32.sqrt() / sigma;
    // `erf` is exactly ±1 from 5.5 out; `(x + left) * k` and `(x - right) * k` must reach it for every sample.
    let reach = samples
        .iter()
        .map(|s| s.0.min(s.1))
        .fold(f32::INFINITY, f32::min)
        - 5.5 / k;
    let mut v = 0.0;
    for &(_, _, g) in &samples {
        v += 1.0 * g * step;
    }
    // Shrunk by a part in a million, so rounding in `x ± reach` can't land a pixel short of 5.5.
    let mid = (reach - reach.abs() * 1e-6 - 1e-3, v);
    // Beyond `max(left, right) + 5.5 / k` (and strictly past `half[0]` so `inside` is false),
    // every sample's erf pair cancels to exact `0.0`.
    let max_extent = samples
        .iter()
        .map(|s| s.0.max(s.1))
        .fold(half[0], f32::max)
        + 5.5 / k;
    let zero_reach = if max_extent.is_finite() {
        max_extent + max_extent.abs() * 1e-6 + 1e-3
    } else {
        f32::INFINITY
    };
    ShadowRow {
        y,
        py,
        samples,
        step,
        half,
        sigma,
        corner,
        k,
        mid,
        zero_reach,
    }
}

pub(crate) fn shadow_row(i: &Instance, py: f32) -> ShadowRow {
    let half = [i.rect[2] * 0.5, i.rect[3] * 0.5];
    let y = py - (i.rect[1] + half[1]);
    let sigma = i.params[2].max(shader_consts::SHADOW_MIN_SIGMA);
    let radii = shadow_radii(i, half);
    shadow_row_for(y, py, half, sigma, radii)
}

/// `shadow` for one row of a blurred `KIND_INSET` (`i.params[2] >= INSET_SHARP_SIGMA`), using
/// the spread-adjusted inner box, radii, and `(uv[0], uv[1])` offset.
pub(crate) fn inset_shadow_row(i: &Instance, py: f32) -> ShadowRow {
    let half = [i.rect[2] * 0.5, i.rect[3] * 0.5];
    let spread = i.params[0];
    let ih = half.map(|v| (v - spread).max(0.0));
    let m = ih[0].min(ih[1]);
    let radii = i.radii.map(|r| (r.abs() - spread).min(m).max(0.0));
    let y = (py - (i.rect[1] + half[1])) - i.uv[1];
    shadow_row_for(y, py, ih, i.params[2], radii)
}

/// Applies `KIND_SHADOW`'s optional cutout hole at `p` to blur coverage `cov` and tints by fill.
#[inline]
pub(super) fn shadow_cutout(i: &Instance, p: [f32; 2], mut cov: f32, dither: bool) -> [f32; 4] {
    if i.uv[2] > 0.0 {
        let hole = [i.uv[2] * 0.5, i.uv[3] * 0.5];
        let at = [
            p[0] - (i.rect[0] + i.uv[0] + hole[0]),
            p[1] - (i.rect[1] + i.uv[1] + hole[1]),
        ];
        cov *= clamp01(0.5 + sd_rounded(at, hole, [i.radii[3]; 4]));
    }
    let c = scale4(i.fill, cov);
    if dither && i.params[2] > 0.5 {
        dither_alpha(c, [p[0] - i.rect[0], p[1] - i.rect[1]])
    } else {
        c
    }
}

/// `KIND_SHADOW`'s colour at `px` given its blur `cov` there: cut by its hole, if it has one.
#[cfg(test)]
pub(crate) fn shadow_cov(
    i: &Instance,
    row: &ShadowRow,
    px: f32,
    cov: f32,
) -> [f32; 4] {
    shadow_cutout(i, [px, row.py], cov, false)
}

/// `KIND_SHADOW`'s colour at `px` given its blur `cov` there, with optional soft-shadow dithering.
pub(crate) fn shadow_cov_dithered(
    i: &Instance,
    row: &ShadowRow,
    px: f32,
    cov: f32,
    dither: bool,
) -> [f32; 4] {
    shadow_cutout(i, [px, row.py], cov, dither)
}
