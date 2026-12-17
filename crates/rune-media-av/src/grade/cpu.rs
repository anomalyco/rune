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

/// Maximum byte size allowed for a CPU [`RgbaImageF32`] buffer on the current target.
fn max_rgba_budget_bytes() -> u64 {
    let pixel_bytes = std::mem::size_of::<[f32; 4]>() as u64;
    let max_dim = u64::from(crate::frame::MAX_FRAME_DIMENSION);
    max_dim
        .saturating_mul(max_dim)
        .saturating_mul(pixel_bytes)
        .min(isize::MAX as u64)
}

/// Validates that `width × height` RGBA `f32` pixels are non-zero, within
/// [`crate::frame::MAX_FRAME_DIMENSION`], and fit within `isize::MAX` bytes.
fn validate_rgba_dimensions(width: u32, height: u32) -> Result<usize, GradeError> {
    if width == 0 || height == 0 {
        return Err(GradeError::ZeroDimensions);
    }
    let pixel_bytes = std::mem::size_of::<[f32; 4]>();
    let budget = max_rgba_budget_bytes();
    let required = u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(pixel_bytes as u64);
    if width.max(height) > crate::frame::MAX_FRAME_DIMENSION {
        return Err(GradeError::PoolBudgetExceeded { required, budget });
    }
    let count = (width as usize)
        .checked_mul(height as usize)
        .ok_or(GradeError::PoolBudgetExceeded { required, budget })?;
    let bytes = count
        .checked_mul(pixel_bytes)
        .ok_or(GradeError::PoolBudgetExceeded { required, budget })?;
    if bytes > isize::MAX as usize {
        return Err(GradeError::PoolBudgetExceeded { required, budget });
    }
    Ok(count)
}

/// Validates an [`RgbaImageF32`]'s dimensions and exact backing slice length.
fn validate_rgba_image(img: &RgbaImageF32) -> Result<(), GradeError> {
    let expected = validate_rgba_dimensions(img.width, img.height)?;
    if img.pixels.len() != expected {
        return Err(GradeError::DimensionMismatch {
            expected: [img.width, img.height],
            actual: [u32::try_from(img.pixels.len()).unwrap_or(u32::MAX), 1],
        });
    }
    Ok(())
}

/// Replaces `NaN` with `0.0` and clamps extreme magnitudes (including `±Inf`) into `[-1e16, 1e16]`, leaving
/// ordinary finite HDR samples unchanged while preventing `Inf - Inf = NaN`.
#[inline]
fn sanitize_sample_f32(v: f32) -> f32 {
    if v.is_nan() { 0.0 } else { v.clamp(-1e16, 1e16) }
}

impl RgbaImageF32 {
    /// Creates an RGBA `f32` image after verifying non-zero, bounded dimensions and exact pixel count.
    pub fn new(width: u32, height: u32, pixels: Vec<[f32; 4]>) -> Result<Self, GradeError> {
        let img = Self { width, height, pixels };
        validate_rgba_image(&img)?;
        Ok(img)
    }

    /// Creates a solid-color `width × height` image.
    pub fn solid(width: u32, height: u32, rgba: [f32; 4]) -> Result<Self, GradeError> {
        let len = validate_rgba_dimensions(width, height)?;
        let mut pixels = Vec::new();
        pixels.try_reserve_exact(len).map_err(|_| GradeError::PoolBudgetExceeded {
            required: (len as u64).saturating_mul(std::mem::size_of::<[f32; 4]>() as u64),
            budget: max_rgba_budget_bytes(),
        })?;
        pixels.resize(len, rgba);
        Ok(Self { width, height, pixels })
    }

    /// Returns the pixel at `(x, y)`, clamping to image bounds and returning `[0.0; 4]` if the
    /// dimensions are zero or the backing buffer does not cover the computed index.
    #[must_use]
    pub fn pixel(&self, x: u32, y: u32) -> [f32; 4] {
        if self.width == 0 || self.height == 0 {
            return [0.0; 4];
        }
        let cx = x.min(self.width - 1) as usize;
        let cy = y.min(self.height - 1) as usize;
        let Some(idx) = cy.checked_mul(self.width as usize).and_then(|row| row.checked_add(cx))
        else {
            return [0.0; 4];
        };
        self.pixels.get(idx).copied().unwrap_or([0.0; 4])
    }
}

/// Evaluates [`PrimaryGrade`] on one RGB triple, matching `pass_single.wgsl::fs_primary`.
#[must_use]
pub fn eval_primary(rgb: [f32; 3], params: &PrimaryGrade) -> [f32; 3] {
    if params.is_identity() {
        return rgb;
    }
    let rgb = rgb.map(sanitize_sample_f32);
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
    let max_f32 = f64::from(f32::MAX);
    for ch in 0..3 {
        let x = f64::from(c[ch]);
        let lg = (x * f64::from(gain[ch]) + f64::from(lift[ch]) * (1.0 - x))
            .clamp(-max_f32, max_f32) as f32;
        c[ch] = safe_pow_signed(lg, inv_gamma[ch]);
    }
    c = c.map(sanitize_sample_f32);
    if (contrast - 1.0).abs() > 1e-6 {
        let pivot = f64::from(pivot);
        let contrast = f64::from(contrast);
        for v in &mut c {
            *v = ((f64::from(*v) - pivot) * contrast + pivot).clamp(-max_f32, max_f32) as f32;
        }
        c = c.map(sanitize_sample_f32);
    }
    if (sat - 1.0).abs() > 1e-6 {
        let luma = dot3(c, LUMA_W);
        for v in &mut c {
            *v = luma + (*v - luma) * sat;
        }
    }
    c.map(sanitize_sample_f32)
}

/// Evaluates [`AscCdl`] on one RGB triple, matching `pass_single.wgsl::fs_cdl`.
#[must_use]
pub fn eval_cdl(rgb: [f32; 3], params: &AscCdl) -> [f32; 3] {
    if params.is_identity() {
        return rgb;
    }
    let rgb = rgb.map(sanitize_sample_f32);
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
    let max_f32 = f64::from(f32::MAX);
    for ch in 0..3 {
        let v = (f64::from(rgb[ch]) * f64::from(slope[ch]) + f64::from(offset[ch]))
            .clamp(0.0, max_f32) as f32;
        c[ch] = safe_pow_pos(v, power[ch]);
    }
    c = c.map(sanitize_sample_f32);
    if (sat - 1.0).abs() > 1e-6 {
        let luma = dot3(c, LUMA_W);
        for v in &mut c {
            *v = luma + (*v - luma) * sat;
        }
    }
    c.map(sanitize_sample_f32)
}

/// Evaluates [`LutStage`] on one RGB triple, matching `pass_lut.wgsl`.
#[must_use]
pub fn eval_lut(rgb: [f32; 3], stage: &LutStage) -> [f32; 3] {
    if stage.is_identity() {
        return rgb;
    }
    let rgb = rgb.map(sanitize_sample_f32);
    let intensity = sanitize_clamped(stage.intensity, 0.0, 1.0, 1.0);
    let graded = stage.lut.sample(rgb, stage.interpolation);
    mix3(rgb, graded, intensity).map(sanitize_sample_f32)
}

/// Evaluates deterministic [`FilmGrain`] at integer pixel `(px, py)`, bit-matching
/// `pass_single.wgsl::fs_grain`.
#[must_use]
pub fn eval_grain_pixel(rgb: [f32; 3], px: u32, py: u32, params: &FilmGrain) -> [f32; 3] {
    if params.is_identity() {
        return rgb;
    }
    let rgb = rgb.map(sanitize_sample_f32);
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
    .map(sanitize_sample_f32)
}

/// Evaluates separable 2-pass Gaussian [`PreviewBlur`], matching `pass_single.wgsl::fs_blur`.
#[must_use]
pub fn eval_blur_separable(src: &RgbaImageF32, params: &PreviewBlur) -> RgbaImageF32 {
    if params.is_identity() {
        return src.clone();
    }
    let w = src.width as usize;
    let h = src.height as usize;
    let Some(total) = w
        .checked_mul(h)
        .filter(|&n| w > 0 && h > 0 && src.pixels.len() >= n)
    else {
        return src.clone();
    };
    let (sigma, k) = params.kernel_params();
    let inv_two_sigma_sq = 0.5 / (sigma * sigma);
    let r = k as usize;
    let radius = k as i32;
    let taps = 2 * r + 1;
    let mut weights_buf = [0.0f32; (super::params::MAX_BLUR_RADIUS as usize) * 2 + 1];
    let weights = &mut weights_buf[..taps];
    let mut wsum = 0.0f32;
    for (slot, i) in weights.iter_mut().zip(-radius..=radius) {
        let fi = i as f32;
        let weight = (-(fi * fi) * inv_two_sigma_sq).exp();
        *slot = weight;
        wsum += weight;
    }
    let weights = &*weights;
    let inv = 1.0 / wsum.max(1e-6);

    // Horizontal pass: accumulate taps `-radius..=radius` across contiguous row sub-slices.
    let mut horiz = vec![[0.0f32; 4]; total];
    let mut clean_row = vec![[0.0f32; 4]; w];
    for (src_row, dst_row) in src.pixels[..total]
        .chunks_exact(w)
        .zip(horiz.chunks_exact_mut(w))
    {
        for (dst, &p) in clean_row.iter_mut().zip(src_row) {
            *dst = p.map(sanitize_sample_f32);
        }
        let src_row = clean_row.as_slice();
        let first = src_row[0];
        let last = src_row[w - 1];
        for (tap_idx, &weight) in weights.iter().enumerate() {
            if tap_idx < r {
                let neg = r - tap_idx;
                let clamp_n = neg.min(w);
                let pw = [
                    first[0] * weight,
                    first[1] * weight,
                    first[2] * weight,
                    first[3] * weight,
                ];
                for acc in &mut dst_row[..clamp_n] {
                    acc[0] += pw[0];
                    acc[1] += pw[1];
                    acc[2] += pw[2];
                    acc[3] += pw[3];
                }
                if neg < w {
                    for (acc, &p) in dst_row[neg..].iter_mut().zip(&src_row[..w - neg]) {
                        acc[0] += p[0] * weight;
                        acc[1] += p[1] * weight;
                        acc[2] += p[2] * weight;
                        acc[3] += p[3] * weight;
                    }
                }
            } else if tap_idx == r {
                for (acc, &p) in dst_row.iter_mut().zip(src_row) {
                    acc[0] += p[0] * weight;
                    acc[1] += p[1] * weight;
                    acc[2] += p[2] * weight;
                    acc[3] += p[3] * weight;
                }
            } else {
                let pos = tap_idx - r;
                let interior = w.saturating_sub(pos);
                if interior > 0 {
                    for (acc, &p) in dst_row[..interior].iter_mut().zip(&src_row[pos..]) {
                        acc[0] += p[0] * weight;
                        acc[1] += p[1] * weight;
                        acc[2] += p[2] * weight;
                        acc[3] += p[3] * weight;
                    }
                }
                let pw = [
                    last[0] * weight,
                    last[1] * weight,
                    last[2] * weight,
                    last[3] * weight,
                ];
                for acc in &mut dst_row[interior..] {
                    acc[0] += pw[0];
                    acc[1] += pw[1];
                    acc[2] += pw[2];
                    acc[3] += pw[3];
                }
            }
        }
        for acc in dst_row.iter_mut() {
            acc[0] *= inv;
            acc[1] *= inv;
            acc[2] *= inv;
            acc[3] *= inv;
        }
    }

    // Vertical pass: stream whole horizontal rows sequentially into each output row.
    let mut out = vec![[0.0f32; 4]; total];
    for (y, out_row) in out.chunks_exact_mut(w).enumerate() {
        for (tap_idx, &weight) in weights.iter().enumerate() {
            let sy = (y + tap_idx).saturating_sub(r).min(h - 1);
            let h_row = &horiz[sy * w..(sy + 1) * w];
            for (acc, &p) in out_row.iter_mut().zip(h_row) {
                acc[0] += p[0] * weight;
                acc[1] += p[1] * weight;
                acc[2] += p[2] * weight;
                acc[3] += p[3] * weight;
            }
        }
        for acc in out_row.iter_mut() {
            for ch in acc.iter_mut() {
                let v = *ch * inv;
                *ch = if v.is_finite() { v } else { sanitize_sample_f32(v) };
            }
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
    let primary = primary.map(sanitize_sample_f32);
    let secondary = secondary.map(sanitize_sample_f32);
    let uv = uv.map(sanitize_sample_f32);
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
                    let (sin, cos) = sanitize_finite(angle_rad, 0.0).sin_cos();
                    (uv[0] - position) * cos + (uv[1] - 0.5) * sin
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
    .map(sanitize_sample_f32)
}

/// Evaluates an ordered [`GradeChain`] on CPU in `f32` precision, bypassing all identity stages.
pub fn evaluate_chain(
    primary: &RgbaImageF32,
    secondary: Option<&RgbaImageF32>,
    chain: &GradeChain,
) -> Result<RgbaImageF32, GradeError> {
    validate_rgba_image(primary)?;
    if chain.uses_secondary() {
        let Some(sec) = secondary else {
            return Err(GradeError::MissingSecondaryInput);
        };
        validate_rgba_image(sec)?;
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
                    *px = [rgb[0], rgb[1], rgb[2], sanitize_sample_f32(px[3])];
                }
            }
            GradeStage::Cdl(cdl) => {
                for px in &mut cur.pixels {
                    let rgb = eval_cdl([px[0], px[1], px[2]], cdl);
                    *px = [rgb[0], rgb[1], rgb[2], sanitize_sample_f32(px[3])];
                }
            }
            GradeStage::Lut3d(lut) => {
                for px in &mut cur.pixels {
                    let rgb = eval_lut([px[0], px[1], px[2]], lut);
                    *px = [rgb[0], rgb[1], rgb[2], sanitize_sample_f32(px[3])];
                }
            }
            GradeStage::Grain(grain) => {
                let (wu, hu) = (w as usize, h as usize);
                if wu > 0 && hu > 0 {
                    for (y, row) in cur.pixels.chunks_exact_mut(wu).take(hu).enumerate() {
                        let y = y as u32;
                        for (x, px) in row.iter_mut().enumerate() {
                            let rgb = eval_grain_pixel([px[0], px[1], px[2]], x as u32, y, grain);
                            *px = [rgb[0], rgb[1], rgb[2], sanitize_sample_f32(px[3])];
                        }
                    }
                }
            }
            GradeStage::Blur(blur) => {
                cur = eval_blur_separable(&cur, blur);
            }
            GradeStage::Wipe(wipe) => {
                let sec = secondary.ok_or(GradeError::MissingSecondaryInput)?;
                let (wu, hu) = (w as usize, h as usize);
                if wu > 0 && hu > 0 {
                    let (fw, fh) = (w as f32, h as f32);
                    for (y, (cur_row, sec_row)) in cur
                        .pixels
                        .chunks_exact_mut(wu)
                        .take(hu)
                        .zip(sec.pixels.chunks_exact(wu))
                        .enumerate()
                    {
                        let v = (y as f32 + 0.5) / fh;
                        for (x, (px, &spx)) in cur_row.iter_mut().zip(sec_row).enumerate() {
                            let u = (x as f32 + 0.5) / fw;
                            *px = eval_wipe_pixel(*px, spx, [u, v], wipe);
                        }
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
fn mix3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    if t <= 0.0 {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

#[inline]
fn mix4(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    if t <= 0.0 {
        return a;
    }
    if t >= 1.0 {
        return b;
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn eval_blur_naive_ref(src: &RgbaImageF32, params: &PreviewBlur) -> RgbaImageF32 {
        let (sigma, k) = params.kernel_params();
        let inv_two_sigma_sq = 0.5 / (sigma * sigma);
        let radius = k as i32;
        let (w, h) = (src.width as usize, src.height as usize);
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
        RgbaImageF32 {
            width: src.width,
            height: src.height,
            pixels: out,
        }
    }

    #[test]
    fn precomputed_blur_matches_naive_reference_within_ieee754_parity() {
        for (w, h, sigma) in [
            (1u32, 1u32, 2.0f32),
            (2, 5, 4.0),
            (7, 2, 3.5),
            (17, 11, 6.25),
        ] {
            let pixels: Vec<[f32; 4]> = (0..(w * h) as usize)
                .map(|i| {
                    let f = i as f32;
                    [
                        (f * 0.37).sin() * 1.5,
                        (f * 0.71).cos() * 0.8 + 0.4,
                        ((i % 7) as f32) * 0.25 - 0.2,
                        ((i % 5) as f32) * 0.2,
                    ]
                })
                .collect();
            let img = RgbaImageF32::new(w, h, pixels).unwrap();
            let blur = PreviewBlur::new(sigma);
            let actual = eval_blur_separable(&img, &blur);
            let expected = eval_blur_naive_ref(&img, &blur);
            assert_eq!(actual.pixels.len(), expected.pixels.len());
            for (a, e) in actual.pixels.iter().zip(&expected.pixels) {
                for c in 0..4 {
                    assert_eq!(
                        a[c].to_bits(),
                        e[c].to_bits(),
                        "mismatch at w={w} h={h} c={c}"
                    );
                }
            }
        }

        let boundary = RgbaImageF32::solid(3, 3, [1e16, -1e16, 0.5, 1e16]).unwrap();
        let blur = PreviewBlur::new(2.0);
        let actual = eval_blur_separable(&boundary, &blur);
        let expected = eval_blur_naive_ref(&boundary, &blur);
        for (a, e) in actual.pixels.iter().zip(&expected.pixels) {
            for c in 0..4 {
                assert_eq!(a[c].to_bits(), e[c].to_bits(), "boundary mismatch c={c}");
            }
        }
    }
}