//! Pure-Rust CPU reference evaluator matching every built-in WGSL grading and compositing pass.

use super::params::{
    AscCdl, FilmGrain, GradeChain, GradeStage, LutStage, PreviewBlur, PrimaryGrade, WipeComposite,
    WipeMode, sanitize_clamped, sanitize_finite,
};
use super::config::GradeError;

const LUMA_W: [f32; 3] = [0.2126, 0.7152, 0.0722];

/// Linear/floating-point RGBA pixel buffer for CPU reference evaluation and GPU parity tests.
#[derive(Clone, Debug, PartialEq)]
pub struct RgbaImageF32 {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<[f32; 4]>,
}

impl RgbaImageF32 {
    /// Creates an RGBA `f32` image after verifying non-zero dimensions and exact pixel count.
    pub fn new(width: u32, height: u32, pixels: Vec<[f32; 4]>) -> Result<Self, GradeError> {
        if width == 0 || height == 0 {
            return Err(GradeError::ZeroDimensions);
        }
        let expected = (width as usize).saturating_mul(height as usize);
        if pixels.len() != expected {
            return Err(GradeError::DimensionMismatch {
                expected: [width, height],
                actual: [pixels.len() as u32, 1],
            });
        }
        Ok(Self { width, height, pixels })
    }

    /// Creates a solid-color `width × height` image.
    pub fn solid(width: u32, height: u32, rgba: [f32; 4]) -> Result<Self, GradeError> {
        if width == 0 || height == 0 {
            return Err(GradeError::ZeroDimensions);
        }
        let len = (width as usize).saturating_mul(height as usize);
        Ok(Self { width, height, pixels: vec![rgba; len] })
    }

    /// Returns the pixel at `(x, y)`, clamping to image bounds.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [f32; 4] {
        let cx = x.min(self.width - 1) as usize;
        let cy = y.min(self.height - 1) as usize;
        self.pixels[cy * self.width as usize + cx]
    }
}

/// Evaluates [`PrimaryGrade`] on one RGB triple, matching `pass_single.wgsl::fs_primary`.
#[must_use]
pub fn eval_primary(rgb: [f32; 3], params: &PrimaryGrade) -> [f32; 3] {
    if params.is_identity() {
        return rgb;
    }
    let exp_scale = sanitize_clamped(params.exposure, -16.0, 16.0, 0.0).exp2();
    let wb = params.white_balance_rgb();
    let lift = [
        sanitize_finite(params.lift[0], 0.0),
        sanitize_finite(params.lift[1], 0.0),
        sanitize_finite(params.lift[2], 0.0),
    ];
    let gain = [
        sanitize_finite(params.gain[0], 1.0),
        sanitize_finite(params.gain[1], 1.0),
        sanitize_finite(params.gain[2], 1.0),
    ];
    let inv_gamma = [
        1.0 / sanitize_finite(params.gamma[0], 1.0).max(0.01),
        1.0 / sanitize_finite(params.gamma[1], 1.0).max(0.01),
        1.0 / sanitize_finite(params.gamma[2], 1.0).max(0.01),
    ];
    let contrast = sanitize_finite(params.contrast, 1.0);
    let pivot = sanitize_finite(params.pivot, 0.18);
    let sat = sanitize_finite(params.saturation, 1.0).max(0.0);

    let mut c = [
        rgb[0] * exp_scale * wb[0],
        rgb[1] * exp_scale * wb[1],
        rgb[2] * exp_scale * wb[2],
    ];
    for ch in 0..3 {
        c[ch] = c[ch] * gain[ch] + lift[ch] * (1.0 - c[ch]);
        c[ch] = safe_pow_signed(c[ch], inv_gamma[ch]);
    }
    if (contrast - 1.0).abs() > 1e-6 {
        for v in &mut c {
            *v = (*v - pivot) * contrast + pivot;
        }
    }
    if (sat - 1.0).abs() > 1e-6 {
        let luma = dot3(c, LUMA_W);
        for v in &mut c {
            *v = luma + (*v - luma) * sat;
        }
    }
    c
}

/// Evaluates [`AscCdl`] on one RGB triple, matching `pass_single.wgsl::fs_cdl`.
#[must_use]
pub fn eval_cdl(rgb: [f32; 3], params: &AscCdl) -> [f32; 3] {
    if params.is_identity() {
        return rgb;
    }
    let slope = [
        sanitize_finite(params.slope[0], 1.0).max(0.0),
        sanitize_finite(params.slope[1], 1.0).max(0.0),
        sanitize_finite(params.slope[2], 1.0).max(0.0),
    ];
    let offset = [
        sanitize_finite(params.offset[0], 0.0),
        sanitize_finite(params.offset[1], 0.0),
        sanitize_finite(params.offset[2], 0.0),
    ];
    let power = [
        sanitize_finite(params.power[0], 1.0).max(0.001),
        sanitize_finite(params.power[1], 1.0).max(0.001),
        sanitize_finite(params.power[2], 1.0).max(0.001),
    ];
    let sat = sanitize_finite(params.saturation, 1.0).max(0.0);

    let mut c = [0.0f32; 3];
    for ch in 0..3 {
        let v = (rgb[ch] * slope[ch] + offset[ch]).max(0.0);
        c[ch] = safe_pow_pos(v, power[ch]);
    }
    if (sat - 1.0).abs() > 1e-6 {
        let luma = dot3(c, LUMA_W);
        for v in &mut c {
            *v = luma + (*v - luma) * sat;
        }
    }
    c
}

/// Evaluates [`LutStage`] on one RGB triple, matching `pass_lut.wgsl`.
#[must_use]
pub fn eval_lut(rgb: [f32; 3], stage: &LutStage) -> [f32; 3] {
    if stage.is_identity() {
        return rgb;
    }
    let intensity = sanitize_clamped(stage.intensity, 0.0, 1.0, 1.0);
    let graded = stage.lut.sample(rgb, stage.interpolation);
    [
        rgb[0] + (graded[0] - rgb[0]) * intensity,
        rgb[1] + (graded[1] - rgb[1]) * intensity,
        rgb[2] + (graded[2] - rgb[2]) * intensity,
    ]
}

/// Evaluates deterministic [`FilmGrain`] at integer pixel `(px, py)`, bit-matching
/// `pass_single.wgsl::fs_grain`.
#[must_use]
pub fn eval_grain_pixel(rgb: [f32; 3], px: u32, py: u32, params: &FilmGrain) -> [f32; 3] {
    if params.is_identity() {
        return rgb;
    }
    let amount = sanitize_clamped(params.amount, 0.0, 1.0, 0.0);
    let inv_cell = 1.0 / sanitize_clamped(params.size, 0.5, 8.0, 1.0);
    let roughness = sanitize_clamped(params.roughness, 0.0, 1.0, 0.5);

    let cx = ((px as f32) * inv_cell).floor().max(0.0) as u32;
    let cy = ((py as f32) * inv_cell).floor().max(0.0) as u32;
    let noise = if params.monochrome {
        let g = grain_sample(cx, cy, params.seed, 0);
        [g, g, g]
    } else {
        [
            grain_sample(cx, cy, params.seed, 0),
            grain_sample(cx, cy, params.seed, 1),
            grain_sample(cx, cy, params.seed, 2),
        ]
    };

    let luma = dot3(rgb, LUMA_W).clamp(0.0, 1.0);
    let midtone = 4.0 * luma * (1.0 - luma);
    let envelope = midtone + (1.0 - midtone) * roughness;
    let strength = amount * 0.12 * envelope;
    [
        rgb[0] + noise[0] * strength,
        rgb[1] + noise[1] * strength,
        rgb[2] + noise[2] * strength,
    ]
}

/// Evaluates separable 2-pass Gaussian [`PreviewBlur`], matching `pass_single.wgsl::fs_blur`.
#[must_use]
pub fn eval_blur_separable(src: &RgbaImageF32, params: &PreviewBlur) -> RgbaImageF32 {
    if params.is_identity() {
        return src.clone();
    }
    let (sigma, k) = params.kernel_params();
    let inv_two_sigma_sq = 0.5 / (sigma * sigma);
    let radius = k as i32;
    let w = src.width as usize;
    let h = src.height as usize;

    // Horizontal pass.
    let mut horiz = vec![[0.0f32; 4]; w * h];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = [0.0f32; 4];
            let mut wsum = 0.0f32;
            for i in -radius..=radius {
                let fi = i as f32;
                let weight = (-(fi * fi) * inv_two_sigma_sq).exp();
                let sx = (x as i32 + i).clamp(0, w as i32 - 1) as usize;
                let p = src.pixels[row + sx];
                for c in 0..4 {
                    acc[c] += p[c] * weight;
                }
                wsum += weight;
            }
            let inv = 1.0 / wsum.max(1e-6);
            horiz[row + x] = [acc[0] * inv, acc[1] * inv, acc[2] * inv, acc[3] * inv];
        }
    }

    // Vertical pass.
    let mut out = vec![[0.0f32; 4]; w * h];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = [0.0f32; 4];
            let mut wsum = 0.0f32;
            for i in -radius..=radius {
                let fi = i as f32;
                let weight = (-(fi * fi) * inv_two_sigma_sq).exp();
                let sy = (y as i32 + i).clamp(0, h as i32 - 1) as usize;
                let p = horiz[sy * w + x];
                for c in 0..4 {
                    acc[c] += p[c] * weight;
                }
                wsum += weight;
            }
            let inv = 1.0 / wsum.max(1e-6);
            out[row + x] = [acc[0] * inv, acc[1] * inv, acc[2] * inv, acc[3] * inv];
        }
    }

    RgbaImageF32 { width: src.width, height: src.height, pixels: out }
}

/// Evaluates [`WipeComposite`] at normalized pixel-center `uv`, matching `pass_dual.wgsl::fs_wipe`.
#[must_use]
pub fn eval_wipe_pixel(
    primary: [f32; 4],
    secondary: [f32; 4],
    uv: [f32; 2],
    params: &WipeComposite,
) -> [f32; 4] {
    let (a, b) = if params.swap_ab { (secondary, primary) } else { (primary, secondary) };
    let position = sanitize_clamped(params.position, 0.0, 1.0, 0.5);
    let feather = sanitize_clamped(params.feather, 0.0, 0.5, 0.0);
    let divider_width = sanitize_clamped(params.divider_width, 0.0, 0.05, 0.0);
    let diff_gain = sanitize_clamped(params.difference_gain, 0.0, 64.0, 1.0);

    match params.mode {
        WipeMode::Blend => mix4(a, b, position),
        WipeMode::Difference => [
            (a[0] - b[0]).abs() * diff_gain,
            (a[1] - b[1]).abs() * diff_gain,
            (a[2] - b[2]).abs() * diff_gain,
            a[3].max(b[3]),
        ],
        WipeMode::Vertical | WipeMode::Horizontal | WipeMode::Diagonal { .. } => {
            let signed_dist = match params.mode {
                WipeMode::Vertical => uv[0] - position,
                WipeMode::Horizontal => uv[1] - position,
                WipeMode::Diagonal { angle_rad } => {
                    let ang = sanitize_finite(angle_rad, 0.0);
                    (uv[0] - position) * ang.cos() + (uv[1] - 0.5) * ang.sin()
                }
                WipeMode::Blend | WipeMode::Difference => 0.0,
            };
            let t = if feather <= 1e-6 {
                if signed_dist >= 0.0 { 1.0 } else { 0.0 }
            } else {
                let half_f = feather * 0.5;
                smoothstep(-half_f, half_f, signed_dist)
            };
            let mut out = mix4(a, b, t);
            if divider_width > 1e-6 && signed_dist.abs() <= divider_width * 0.5 {
                let dcol = params.divider_color;
                let da = sanitize_clamped(dcol[3], 0.0, 1.0, 0.85);
                out = mix4(
                    out,
                    [
                        sanitize_finite(dcol[0], 1.0),
                        sanitize_finite(dcol[1], 1.0),
                        sanitize_finite(dcol[2], 1.0),
                        1.0,
                    ],
                    da,
                );
            }
            out
        }
    }
}

/// Evaluates an ordered [`GradeChain`] on CPU in `f32` precision, bypassing all identity stages.
pub fn evaluate_chain(
    primary: &RgbaImageF32,
    secondary: Option<&RgbaImageF32>,
    chain: &GradeChain,
) -> Result<RgbaImageF32, GradeError> {
    if chain.uses_secondary() {
        let Some(sec) = secondary else {
            return Err(GradeError::MissingSecondaryInput);
        };
        if sec.width != primary.width || sec.height != primary.height {
            return Err(GradeError::DimensionMismatch {
                expected: [primary.width, primary.height],
                actual: [sec.width, sec.height],
            });
        }
    }

    let mut cur = primary.clone();
    let w = cur.width;
    let h = cur.height;

    for stage in chain.active_stages() {
        match stage {
            GradeStage::Primary(p) => {
                for px in &mut cur.pixels {
                    let rgb = eval_primary([px[0], px[1], px[2]], p);
                    *px = [rgb[0], rgb[1], rgb[2], px[3]];
                }
            }
            GradeStage::Cdl(cdl) => {
                for px in &mut cur.pixels {
                    let rgb = eval_cdl([px[0], px[1], px[2]], cdl);
                    *px = [rgb[0], rgb[1], rgb[2], px[3]];
                }
            }
            GradeStage::Lut3d(lut) => {
                for px in &mut cur.pixels {
                    let rgb = eval_lut([px[0], px[1], px[2]], lut);
                    *px = [rgb[0], rgb[1], rgb[2], px[3]];
                }
            }
            GradeStage::Grain(grain) => {
                for y in 0..h {
                    let row = (y * w) as usize;
                    for x in 0..w {
                        let px = &mut cur.pixels[row + x as usize];
                        let rgb = eval_grain_pixel([px[0], px[1], px[2]], x, y, grain);
                        *px = [rgb[0], rgb[1], rgb[2], px[3]];
                    }
                }
            }
            GradeStage::Blur(blur) => {
                cur = eval_blur_separable(&cur, blur);
            }
            GradeStage::Wipe(wipe) => {
                let sec = secondary.ok_or(GradeError::MissingSecondaryInput)?;
                for y in 0..h {
                    let v = (y as f32 + 0.5) / h as f32;
                    let row = (y * w) as usize;
                    for x in 0..w {
                        let u = (x as f32 + 0.5) / w as f32;
                        let idx = row + x as usize;
                        cur.pixels[idx] =
                            eval_wipe_pixel(cur.pixels[idx], sec.pixels[idx], [u, v], wipe);
                    }
                }
            }
            GradeStage::Custom(_) => {
                return Err(GradeError::UnsupportedOnCpu("custom WGSL stage"));
            }
        }
    }
    Ok(cur)
}

#[inline]
fn dot3(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

#[inline]
fn safe_pow_pos(v: f32, e: f32) -> f32 {
    if v <= 0.0 {
        return 0.0;
    }
    if (e - 1.0).abs() <= 1e-6 {
        return v;
    }
    v.powf(e)
}

#[inline]
fn safe_pow_signed(v: f32, e: f32) -> f32 {
    let a = v.abs();
    if a <= 0.0 {
        return 0.0;
    }
    if (e - 1.0).abs() <= 1e-6 {
        return v;
    }
    if v < 0.0 { -a.powf(e) } else { a.powf(e) }
}

#[inline]
fn pcg_hash(v: u32) -> u32 {
    let state = v.wrapping_mul(747_796_405).wrapping_add(2_891_336_453);
    let shift = (state >> 28).wrapping_add(4);
    let word = ((state >> shift) ^ state).wrapping_mul(277_803_737);
    (word >> 22) ^ word
}

#[inline]
fn grain_sample(cx: u32, cy: u32, seed: u32, channel: u32) -> f32 {
    let c_seed = seed.wrapping_add(channel.wrapping_mul(2_654_435_761));
    let h1 = pcg_hash(cx ^ pcg_hash(cy ^ pcg_hash(c_seed)));
    let h2 = pcg_hash(h1 ^ 0x9E37_79B9);
    let u1 = (h1 & 0x00FF_FFFF) as f32 * (1.0 / 16_777_215.0);
    let u2 = (h2 & 0x00FF_FFFF) as f32 * (1.0 / 16_777_215.0);
    (u1 + u2) - 1.0
}

#[inline]
fn mix4(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
        a[3] + (b[3] - a[3]) * t,
    ]
}

#[inline]
fn smoothstep(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}