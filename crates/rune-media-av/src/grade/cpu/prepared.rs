//! Frame-uniform prepared stage parameters for CPU grading and compositing evaluation.
//!
//! Each `Prepared*` type hoists identity checks, non-finite parameter sanitization, reciprocals,
//! transcendentals (`exp2`, `sin_cos`), `Arc` dereferences, and invariant grain hashes out of
//! per-pixel loops while preserving `0`-ULP IEEE-754 parity with the scalar formulas.

use super::{
    LUMA_W, dot3, map_rgb_alloc, map_rgb_in_place, mix3, mix4, pcg_hash, safe_pow_pos,
    safe_pow_signed, sanitize_sample_f32, smoothstep,
};
use crate::grade::lut::{Lut3d, LutInterpolation};
use crate::grade::params::{
    AscCdl, FilmGrain, LutStage, PrimaryGrade, WipeComposite, WipeMode, sanitize_clamped,
    sanitize_finite,
};

const GRAIN_CHANNEL_STRIDE: u32 = 2_654_435_761;
const GRAIN_SECOND_HASH_XOR: u32 = 0x9E37_79B9;
const GRAIN_U24_INV: f32 = 1.0 / 16_777_215.0;

#[inline]
fn sanitize_alpha_alloc(pixels: &[[f32; 4]]) -> Vec<[f32; 4]> {
    pixels.iter().map(|&px| [px[0], px[1], px[2], sanitize_sample_f32(px[3])]).collect()
}

#[inline]
fn sanitize_alpha_in_place(pixels: &mut [[f32; 4]]) {
    for px in pixels {
        px[3] = sanitize_sample_f32(px[3]);
    }
}

#[derive(Clone, Copy)]
struct ActivePrimary {
    exp_scale: f32,
    wb: [f32; 3],
    lift: [f64; 3],
    gain: [f64; 3],
    inv_gamma: [f32; 3],
    contrast: f64,
    pivot: f64,
    has_contrast: bool,
    sat: f32,
    has_sat: bool,
}

impl ActivePrimary {
    #[inline]
    fn eval(self, rgb: [f32; 3]) -> [f32; 3] {
        let rgb = rgb.map(sanitize_sample_f32);
        // Preserve left-associative `(rgb[i] * exp_scale) * wb[i]` rounding order.
        let mut c = [
            rgb[0] * self.exp_scale * self.wb[0],
            rgb[1] * self.exp_scale * self.wb[1],
            rgb[2] * self.exp_scale * self.wb[2],
        ];
        let max_f32 = f64::from(f32::MAX);
        for ch in 0..3 {
            let x = f64::from(c[ch]);
            let lg = (x * self.gain[ch] + self.lift[ch] * (1.0 - x)).clamp(-max_f32, max_f32)
                as f32;
            c[ch] = safe_pow_signed(lg, self.inv_gamma[ch]);
        }
        c = c.map(sanitize_sample_f32);
        if self.has_contrast {
            for v in &mut c {
                *v = ((f64::from(*v) - self.pivot) * self.contrast + self.pivot)
                    .clamp(-max_f32, max_f32) as f32;
            }
            c = c.map(sanitize_sample_f32);
        }
        if self.has_sat {
            let luma = dot3(c, LUMA_W);
            for v in &mut c {
                *v = luma + (*v - luma) * self.sat;
            }
        }
        c.map(sanitize_sample_f32)
    }
}

/// Prepared [`PrimaryGrade`] parameters hoisted once per stage (`None` when identity).
#[derive(Clone, Copy)]
pub(super) struct PreparedPrimary(Option<ActivePrimary>);

impl PreparedPrimary {
    #[inline]
    #[must_use]
    pub(super) fn from_params(params: &PrimaryGrade) -> Self {
        if params.is_identity() {
            return Self(None);
        }
        let contrast = sanitize_finite(params.contrast, 1.0);
        let pivot = sanitize_finite(params.pivot, 0.18);
        let sat = sanitize_finite(params.saturation, 1.0).max(0.0);
        Self(Some(ActivePrimary {
            exp_scale: sanitize_clamped(params.exposure, -16.0, 16.0, 0.0).exp2(),
            wb: params.white_balance_rgb(),
            lift: params.lift.map(|v| f64::from(sanitize_finite(v, 0.0))),
            gain: params.gain.map(|v| f64::from(sanitize_finite(v, 1.0))),
            inv_gamma: params.gamma.map(|v| 1.0 / sanitize_finite(v, 1.0).max(0.01)),
            contrast: f64::from(contrast),
            pivot: f64::from(pivot),
            has_contrast: (contrast - 1.0).abs() > 1e-6,
            sat,
            has_sat: (sat - 1.0).abs() > 1e-6,
        }))
    }

    #[inline]
    #[must_use]
    pub(super) fn eval(self, rgb: [f32; 3]) -> [f32; 3] {
        self.0.map_or(rgb, |active| active.eval(rgb))
    }

    pub(super) fn eval_alloc(self, pixels: &[[f32; 4]]) -> Vec<[f32; 4]> {
        match self.0 {
            None => sanitize_alpha_alloc(pixels),
            Some(active) => map_rgb_alloc(pixels, |rgb| active.eval(rgb)),
        }
    }

    pub(super) fn eval_in_place(self, pixels: &mut [[f32; 4]]) {
        match self.0 {
            None => sanitize_alpha_in_place(pixels),
            Some(active) => map_rgb_in_place(pixels, |rgb| active.eval(rgb)),
        }
    }
}

#[derive(Clone, Copy)]
struct ActiveCdl {
    slope: [f64; 3],
    offset: [f64; 3],
    power: [f32; 3],
    sat: f32,
    has_sat: bool,
}

impl ActiveCdl {
    #[inline]
    fn eval(self, rgb: [f32; 3]) -> [f32; 3] {
        let rgb = rgb.map(sanitize_sample_f32);
        let mut c = [0.0f32; 3];
        let max_f32 = f64::from(f32::MAX);
        for ch in 0..3 {
            let v = (f64::from(rgb[ch]) * self.slope[ch] + self.offset[ch]).clamp(0.0, max_f32)
                as f32;
            c[ch] = safe_pow_pos(v, self.power[ch]);
        }
        c = c.map(sanitize_sample_f32);
        if self.has_sat {
            let luma = dot3(c, LUMA_W);
            for v in &mut c {
                *v = luma + (*v - luma) * self.sat;
            }
        }
        c.map(sanitize_sample_f32)
    }
}

/// Prepared [`AscCdl`] parameters hoisted once per stage (`None` when identity).
#[derive(Clone, Copy)]
pub(super) struct PreparedCdl(Option<ActiveCdl>);

impl PreparedCdl {
    #[inline]
    #[must_use]
    pub(super) fn from_params(params: &AscCdl) -> Self {
        if params.is_identity() {
            return Self(None);
        }
        let sat = sanitize_finite(params.saturation, 1.0).max(0.0);
        Self(Some(ActiveCdl {
            slope: params.slope.map(|v| f64::from(sanitize_finite(v, 1.0).max(0.0))),
            offset: params.offset.map(|v| f64::from(sanitize_finite(v, 0.0))),
            power: params.power.map(|v| sanitize_finite(v, 1.0).max(0.001)),
            sat,
            has_sat: (sat - 1.0).abs() > 1e-6,
        }))
    }

    #[inline]
    #[must_use]
    pub(super) fn eval(self, rgb: [f32; 3]) -> [f32; 3] {
        self.0.map_or(rgb, |active| active.eval(rgb))
    }

    pub(super) fn eval_alloc(self, pixels: &[[f32; 4]]) -> Vec<[f32; 4]> {
        match self.0 {
            None => sanitize_alpha_alloc(pixels),
            Some(active) => map_rgb_alloc(pixels, |rgb| active.eval(rgb)),
        }
    }

    pub(super) fn eval_in_place(self, pixels: &mut [[f32; 4]]) {
        match self.0 {
            None => sanitize_alpha_in_place(pixels),
            Some(active) => map_rgb_in_place(pixels, |rgb| active.eval(rgb)),
        }
    }
}

#[derive(Clone, Copy)]
struct ActiveLut<'a> {
    lut: &'a Lut3d,
    intensity: f32,
    interpolation: LutInterpolation,
}

#[inline]
fn eval_lut_alloc(
    pixels: &[[f32; 4]],
    intensity: f32,
    sample: impl Fn([f32; 3]) -> [f32; 3],
) -> Vec<[f32; 4]> {
    if intensity >= 1.0 {
        map_rgb_alloc(pixels, |rgb| sample(rgb.map(sanitize_sample_f32)).map(sanitize_sample_f32))
    } else {
        map_rgb_alloc(pixels, |rgb| {
            let rgb = rgb.map(sanitize_sample_f32);
            mix3(rgb, sample(rgb), intensity).map(sanitize_sample_f32)
        })
    }
}

#[inline]
fn eval_lut_in_place(
    pixels: &mut [[f32; 4]],
    intensity: f32,
    sample: impl Fn([f32; 3]) -> [f32; 3],
) {
    if intensity >= 1.0 {
        map_rgb_in_place(pixels, |rgb| {
            sample(rgb.map(sanitize_sample_f32)).map(sanitize_sample_f32)
        });
    } else {
        map_rgb_in_place(pixels, |rgb| {
            let rgb = rgb.map(sanitize_sample_f32);
            mix3(rgb, sample(rgb), intensity).map(sanitize_sample_f32)
        });
    }
}

/// Prepared [`LutStage`] borrowing its underlying [`Lut3d`] with hoisted intensity and mode.
#[derive(Clone, Copy)]
pub(super) struct PreparedLut<'a>(Option<ActiveLut<'a>>);

impl<'a> PreparedLut<'a> {
    #[inline]
    #[must_use]
    pub(super) fn from_params(stage: &'a LutStage) -> Self {
        if stage.is_identity() {
            return Self(None);
        }
        Self(Some(ActiveLut {
            lut: &stage.lut,
            intensity: sanitize_clamped(stage.intensity, 0.0, 1.0, 1.0),
            interpolation: stage.interpolation,
        }))
    }

    #[inline]
    #[must_use]
    pub(super) fn eval(self, rgb: [f32; 3]) -> [f32; 3] {
        let Some(active) = self.0 else {
            return rgb;
        };
        let rgb = rgb.map(sanitize_sample_f32);
        let graded = active.lut.sample(rgb, active.interpolation);
        mix3(rgb, graded, active.intensity).map(sanitize_sample_f32)
    }

    pub(super) fn eval_alloc(self, pixels: &[[f32; 4]]) -> Vec<[f32; 4]> {
        let Some(active) = self.0 else {
            return sanitize_alpha_alloc(pixels);
        };
        match active.interpolation {
            LutInterpolation::Trilinear => {
                eval_lut_alloc(pixels, active.intensity, |rgb| active.lut.sample_trilinear(rgb))
            }
            LutInterpolation::Tetrahedral => {
                eval_lut_alloc(pixels, active.intensity, |rgb| active.lut.sample_tetrahedral(rgb))
            }
        }
    }

    pub(super) fn eval_in_place(self, pixels: &mut [[f32; 4]]) {
        let Some(active) = self.0 else {
            sanitize_alpha_in_place(pixels);
            return;
        };
        match active.interpolation {
            LutInterpolation::Trilinear => {
                eval_lut_in_place(pixels, active.intensity, |rgb| active.lut.sample_trilinear(rgb));
            }
            LutInterpolation::Tetrahedral => {
                eval_lut_in_place(pixels, active.intensity, |rgb| {
                    active.lut.sample_tetrahedral(rgb)
                });
            }
        }
    }
}

#[inline]
fn grain_cell(coord: u32, inv_cell: f32) -> u32 {
    ((coord as f32) * inv_cell).floor().max(0.0) as u32
}

#[inline]
fn grain_from_row_hash(cx: u32, row_hash: u32) -> f32 {
    let h1 = pcg_hash(cx ^ row_hash);
    let h2 = pcg_hash(h1 ^ GRAIN_SECOND_HASH_XOR);
    let u1 = (h1 & 0x00FF_FFFF) as f32 * GRAIN_U24_INV;
    let u2 = (h2 & 0x00FF_FFFF) as f32 * GRAIN_U24_INV;
    (u1 + u2) - 1.0
}

#[inline]
fn scan_row_cells<T, N: Copy>(
    inv_cell: f32,
    mut items: impl Iterator<Item = T>,
    mut sample: impl FnMut(u32) -> N,
    mut emit: impl FnMut(T, N),
) {
    let Some(first) = items.next() else {
        return;
    };
    // `inv_cell` is finite and positive (`1.0 / [0.5, 8.0]`), so `x = 0` always maps to cell `0`.
    let mut prev_cx = 0u32;
    let mut prev = sample(0);
    emit(first, prev);
    for (idx, item) in items.enumerate() {
        let cx = grain_cell((idx + 1) as u32, inv_cell);
        if cx != prev_cx {
            prev_cx = cx;
            prev = sample(cx);
        }
        emit(item, prev);
    }
}

#[derive(Clone, Copy)]
struct ActiveGrain {
    amount_scale: f32,
    inv_cell: f32,
    roughness: f32,
    seed_hash: [u32; 3],
    monochrome: bool,
}

impl ActiveGrain {
    #[inline]
    fn apply(self, rgb: [f32; 3], noise: [f32; 3]) -> [f32; 3] {
        let rgb = rgb.map(sanitize_sample_f32);
        let luma = dot3(rgb, LUMA_W).clamp(0.0, 1.0);
        let midtone = 4.0 * luma * (1.0 - luma);
        let strength = self.amount_scale * (midtone + (1.0 - midtone) * self.roughness);
        [rgb[0] + noise[0] * strength, rgb[1] + noise[1] * strength, rgb[2] + noise[2] * strength]
            .map(sanitize_sample_f32)
    }

    #[inline]
    fn eval_row<T>(self, y: u32, items: impl Iterator<Item = T>, mut f: impl FnMut(T, [f32; 3])) {
        let cy = grain_cell(y, self.inv_cell);
        if self.monochrome {
            let rh = pcg_hash(cy ^ self.seed_hash[0]);
            scan_row_cells(self.inv_cell, items, |cx| grain_from_row_hash(cx, rh), |it, g| {
                f(it, [g, g, g]);
            });
        } else {
            let rh = self.seed_hash.map(|sh| pcg_hash(cy ^ sh));
            scan_row_cells(self.inv_cell, items, |cx| rh.map(|r| grain_from_row_hash(cx, r)), f);
        }
    }
}

/// Prepared [`FilmGrain`] parameters with hoisted seed hashes and inverse cell size.
#[derive(Clone, Copy)]
pub(super) struct PreparedGrain(Option<ActiveGrain>);

impl PreparedGrain {
    #[inline]
    #[must_use]
    pub(super) fn from_params(params: &FilmGrain) -> Self {
        if params.is_identity() {
            return Self(None);
        }
        let seed = params.seed;
        let seed_hash = if params.monochrome {
            [pcg_hash(seed), 0, 0]
        } else {
            [
                pcg_hash(seed),
                pcg_hash(seed.wrapping_add(GRAIN_CHANNEL_STRIDE)),
                pcg_hash(seed.wrapping_add(2u32.wrapping_mul(GRAIN_CHANNEL_STRIDE))),
            ]
        };
        Self(Some(ActiveGrain {
            amount_scale: sanitize_clamped(params.amount, 0.0, 1.0, 0.0) * 0.12,
            inv_cell: 1.0 / sanitize_clamped(params.size, 0.5, 8.0, 1.0),
            roughness: sanitize_clamped(params.roughness, 0.0, 1.0, 0.5),
            seed_hash,
            monochrome: params.monochrome,
        }))
    }

    #[inline]
    #[must_use]
    pub(super) fn eval(self, rgb: [f32; 3], px: u32, py: u32) -> [f32; 3] {
        let Some(active) = self.0 else {
            return rgb;
        };
        let cx = grain_cell(px, active.inv_cell);
        let cy = grain_cell(py, active.inv_cell);
        let noise = if active.monochrome {
            let g = grain_from_row_hash(cx, pcg_hash(cy ^ active.seed_hash[0]));
            [g, g, g]
        } else {
            active.seed_hash.map(|sh| grain_from_row_hash(cx, pcg_hash(cy ^ sh)))
        };
        active.apply(rgb, noise)
    }

    pub(super) fn eval_alloc(self, pixels: &[[f32; 4]], wu: usize, hu: usize) -> Vec<[f32; 4]> {
        if wu == 0 || hu == 0 {
            return Vec::new();
        }
        let Some(active) = self.0 else {
            return sanitize_alpha_alloc(&pixels[..wu * hu.min(pixels.len() / wu)]);
        };
        let mut out = Vec::with_capacity(pixels.len());
        for (y, row) in pixels.chunks_exact(wu).take(hu).enumerate() {
            active.eval_row(y as u32, row.iter().copied(), |px, noise| {
                let rgb = active.apply([px[0], px[1], px[2]], noise);
                out.push([rgb[0], rgb[1], rgb[2], sanitize_sample_f32(px[3])]);
            });
        }
        out
    }

    pub(super) fn eval_in_place(self, pixels: &mut [[f32; 4]], wu: usize, hu: usize) {
        if wu == 0 || hu == 0 {
            return;
        }
        let Some(active) = self.0 else {
            let end = wu * hu.min(pixels.len() / wu);
            sanitize_alpha_in_place(&mut pixels[..end]);
            return;
        };
        for (y, row) in pixels.chunks_exact_mut(wu).take(hu).enumerate() {
            active.eval_row(y as u32, row.iter_mut(), |px, noise| {
                let rgb = active.apply([px[0], px[1], px[2]], noise);
                *px = [rgb[0], rgb[1], rgb[2], sanitize_sample_f32(px[3])];
            });
        }
    }
}

#[derive(Clone, Copy)]
enum PreparedWipeMode {
    Blend,
    Difference,
    Vertical,
    Horizontal,
    Diagonal { sin: f32, cos: f32 },
}

#[derive(Clone, Copy)]
struct PreparedDivider {
    half_width: f32,
    color: [f32; 4],
    alpha: f32,
}

/// Prepared [`WipeComposite`] parameters with hoisted diagonal `(sin, cos)`, feather half-width,
/// and sanitized divider color/alpha.
#[derive(Clone, Copy)]
pub(super) struct PreparedWipe {
    mode: PreparedWipeMode,
    swap_ab: bool,
    position: f32,
    half_feather: Option<f32>,
    divider: Option<PreparedDivider>,
    diff_gain: f32,
}

impl PreparedWipe {
    #[inline]
    #[must_use]
    pub(super) fn from_params(params: &WipeComposite) -> Self {
        let feather = sanitize_clamped(params.feather, 0.0, 0.5, 0.0);
        let divider_width = sanitize_clamped(params.divider_width, 0.0, 0.05, 0.0);
        let mode = match params.mode {
            WipeMode::Blend => PreparedWipeMode::Blend,
            WipeMode::Difference => PreparedWipeMode::Difference,
            WipeMode::Vertical => PreparedWipeMode::Vertical,
            WipeMode::Horizontal => PreparedWipeMode::Horizontal,
            WipeMode::Diagonal { angle_rad } => {
                let (sin, cos) = sanitize_finite(angle_rad, 0.0).sin_cos();
                PreparedWipeMode::Diagonal { sin, cos }
            }
        };
        let dcol = params.divider_color;
        let divider = (divider_width > 1e-6).then(|| PreparedDivider {
            half_width: divider_width * 0.5,
            color: [
                sanitize_finite(dcol[0], 1.0),
                sanitize_finite(dcol[1], 1.0),
                sanitize_finite(dcol[2], 1.0),
                1.0,
            ],
            alpha: sanitize_clamped(dcol[3], 0.0, 1.0, 0.85),
        });
        Self {
            mode,
            swap_ab: params.swap_ab,
            position: sanitize_clamped(params.position, 0.0, 1.0, 0.5),
            half_feather: (feather > 1e-6).then_some(feather * 0.5),
            divider,
            diff_gain: sanitize_clamped(params.difference_gain, 0.0, 64.0, 1.0),
        }
    }

    #[inline]
    fn order_ab(self, primary: [f32; 4], secondary: [f32; 4]) -> ([f32; 4], [f32; 4]) {
        let (p, s) = (primary.map(sanitize_sample_f32), secondary.map(sanitize_sample_f32));
        if self.swap_ab { (s, p) } else { (p, s) }
    }

    #[inline]
    fn eval_blend(self, primary: [f32; 4], secondary: [f32; 4]) -> [f32; 4] {
        let (a, b) = self.order_ab(primary, secondary);
        mix4(a, b, self.position).map(sanitize_sample_f32)
    }

    #[inline]
    fn eval_difference(self, primary: [f32; 4], secondary: [f32; 4]) -> [f32; 4] {
        let (a, b) = self.order_ab(primary, secondary);
        [
            (a[0] - b[0]).abs() * self.diff_gain,
            (a[1] - b[1]).abs() * self.diff_gain,
            (a[2] - b[2]).abs() * self.diff_gain,
            a[3].max(b[3]),
        ]
        .map(sanitize_sample_f32)
    }

    #[inline]
    fn split_weights(self, signed_dist: f32) -> (f32, Option<PreparedDivider>) {
        let t = if let Some(half_f) = self.half_feather {
            smoothstep(-half_f, half_f, signed_dist)
        } else if signed_dist >= 0.0 {
            1.0
        } else {
            0.0
        };
        (t, self.divider.filter(|d| signed_dist.abs() <= d.half_width))
    }

    #[inline]
    fn apply_split(
        self,
        primary: [f32; 4],
        secondary: [f32; 4],
        t: f32,
        hit: Option<PreparedDivider>,
    ) -> [f32; 4] {
        let (a, b) = self.order_ab(primary, secondary);
        let mut out = mix4(a, b, t);
        if let Some(d) = hit {
            out = mix4(out, d.color, d.alpha);
        }
        out.map(sanitize_sample_f32)
    }

    #[inline]
    #[must_use]
    pub(super) fn eval(self, primary: [f32; 4], secondary: [f32; 4], uv: [f32; 2]) -> [f32; 4] {
        let uv = uv.map(sanitize_sample_f32);
        let signed_dist = match self.mode {
            PreparedWipeMode::Blend => return self.eval_blend(primary, secondary),
            PreparedWipeMode::Difference => return self.eval_difference(primary, secondary),
            PreparedWipeMode::Vertical => uv[0] - self.position,
            PreparedWipeMode::Horizontal => uv[1] - self.position,
            PreparedWipeMode::Diagonal { sin, cos } => {
                (uv[0] - self.position) * cos + (uv[1] - 0.5) * sin
            }
        };
        let (t, hit) = self.split_weights(signed_dist);
        self.apply_split(primary, secondary, t, hit)
    }

    #[inline]
    fn eval_row<P>(
        self,
        row: impl Iterator<Item = P>,
        sec_row: &[[f32; 4]],
        fw: f32,
        v: f32,
        mut read: impl FnMut(&P) -> [f32; 4],
        mut write: impl FnMut(P, [f32; 4]),
    ) {
        // Callers pass positive integer dimensions, so `(x + 0.5) / fw` and `v` lie in `(0, 1]`
        // and are already invariant under `sanitize_sample_f32`.
        match self.mode {
            PreparedWipeMode::Blend => {
                for (slot, &spx) in row.zip(sec_row) {
                    let px = read(&slot);
                    write(slot, self.eval_blend(px, spx));
                }
            }
            PreparedWipeMode::Difference => {
                for (slot, &spx) in row.zip(sec_row) {
                    let px = read(&slot);
                    write(slot, self.eval_difference(px, spx));
                }
            }
            PreparedWipeMode::Vertical => {
                for (x, (slot, &spx)) in row.zip(sec_row).enumerate() {
                    let (t, hit) = self.split_weights((x as f32 + 0.5) / fw - self.position);
                    let px = read(&slot);
                    write(slot, self.apply_split(px, spx, t, hit));
                }
            }
            PreparedWipeMode::Horizontal => {
                let (t, hit) = self.split_weights(v - self.position);
                for (slot, &spx) in row.zip(sec_row) {
                    let px = read(&slot);
                    write(slot, self.apply_split(px, spx, t, hit));
                }
            }
            PreparedWipeMode::Diagonal { sin, cos } => {
                let y_term = (v - 0.5) * sin;
                for (x, (slot, &spx)) in row.zip(sec_row).enumerate() {
                    let (t, hit) =
                        self.split_weights(((x as f32 + 0.5) / fw - self.position) * cos + y_term);
                    let px = read(&slot);
                    write(slot, self.apply_split(px, spx, t, hit));
                }
            }
        }
    }

    pub(super) fn eval_alloc(
        self,
        primary: &[[f32; 4]],
        secondary: &[[f32; 4]],
        w: u32,
        h: u32,
    ) -> Vec<[f32; 4]> {
        let (wu, hu) = (w as usize, h as usize);
        if wu == 0 || hu == 0 {
            return Vec::new();
        }
        let (fw, fh) = (w as f32, h as f32);
        let mut out = Vec::with_capacity(primary.len());
        for (y, (src_row, sec_row)) in
            primary.chunks_exact(wu).take(hu).zip(secondary.chunks_exact(wu)).enumerate()
        {
            self.eval_row(
                src_row.iter().copied(),
                sec_row,
                fw,
                (y as f32 + 0.5) / fh,
                |px| *px,
                |_, res| out.push(res),
            );
        }
        out
    }

    pub(super) fn eval_in_place(
        self,
        primary: &mut [[f32; 4]],
        secondary: &[[f32; 4]],
        w: u32,
        h: u32,
    ) {
        let (wu, hu) = (w as usize, h as usize);
        if wu == 0 || hu == 0 {
            return;
        }
        let (fw, fh) = (w as f32, h as f32);
        for (y, (cur_row, sec_row)) in
            primary.chunks_exact_mut(wu).take(hu).zip(secondary.chunks_exact(wu)).enumerate()
        {
            self.eval_row(
                cur_row.iter_mut(),
                sec_row,
                fw,
                (y as f32 + 0.5) / fh,
                |px| **px,
                |px, res| *px = res,
            );
        }
    }
}
