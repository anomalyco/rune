//! Pure-Rust CPU reference evaluator matching every built-in WGSL grading and compositing pass.

mod prepared;
#[cfg(test)]
mod prepared_tests;

use prepared::{PreparedCdl, PreparedGrain, PreparedLut, PreparedPrimary, PreparedWipe};

use super::config::GradeError;
use super::params::{
    AscCdl, FilmGrain, GradeChain, GradeStage, LutStage, PreviewBlur, PrimaryGrade, WipeComposite,
};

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
    PreparedPrimary::from_params(params).eval(rgb)
}

/// Evaluates [`AscCdl`] on one RGB triple, matching `pass_single.wgsl::fs_cdl`.
#[must_use]
pub fn eval_cdl(rgb: [f32; 3], params: &AscCdl) -> [f32; 3] {
    PreparedCdl::from_params(params).eval(rgb)
}

/// Evaluates [`LutStage`] on one RGB triple, matching `pass_lut.wgsl`.
#[must_use]
pub fn eval_lut(rgb: [f32; 3], stage: &LutStage) -> [f32; 3] {
    PreparedLut::from_params(stage).eval(rgb)
}

/// Evaluates deterministic [`FilmGrain`] at integer pixel `(px, py)`, bit-matching
/// `pass_single.wgsl::fs_grain`.
#[must_use]
pub fn eval_grain_pixel(rgb: [f32; 3], px: u32, py: u32, params: &FilmGrain) -> [f32; 3] {
    PreparedGrain::from_params(params).eval(rgb, px, py)
}

const MAX_BLUR_TAPS: usize = (super::params::MAX_BLUR_RADIUS as usize) * 2 + 1;

struct BlurKernel {
    weights: [f32; MAX_BLUR_TAPS],
    r: usize,
    taps: usize,
    inv: f32,
}

impl BlurKernel {
    fn new(params: &PreviewBlur) -> Self {
        let (sigma, k) = params.kernel_params();
        let inv_two_sigma_sq = 0.5 / (sigma * sigma);
        let r = k as usize;
        let radius = k as i32;
        let taps = 2 * r + 1;
        let mut weights = [0.0f32; MAX_BLUR_TAPS];
        let mut wsum = 0.0f32;
        for (slot, i) in weights[..taps].iter_mut().zip(-radius..=radius) {
            let fi = i as f32;
            let weight = (-(fi * fi) * inv_two_sigma_sq).exp();
            *slot = weight;
            wsum += weight;
        }
        Self { weights, r, taps, inv: 1.0 / wsum.max(1e-6) }
    }

    #[inline]
    fn weights(&self) -> &[f32] {
        &self.weights[..self.taps]
    }
}

/// Runs the horizontal Gaussian pass for one row into `dst_row`, preserving exact accumulation
/// order and `+0.0` accumulator initialization when a ring slot is reused.
fn blur_horiz_row(
    src_row: &[[f32; 4]],
    clean_row: &mut [[f32; 4]],
    dst_row: &mut [[f32; 4]],
    kernel: &BlurKernel,
) {
    let w = src_row.len();
    let r = kernel.r;
    for (dst, &p) in clean_row.iter_mut().zip(src_row) {
        *dst = p.map(sanitize_sample_f32);
    }
    dst_row.fill([0.0f32; 4]);
    let src_row = &*clean_row;
    let first = src_row[0];
    let last = src_row[w - 1];
    for (tap_idx, &weight) in kernel.weights().iter().enumerate() {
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
        acc[0] *= kernel.inv;
        acc[1] *= kernel.inv;
        acc[2] *= kernel.inv;
        acc[3] *= kernel.inv;
    }
}

/// Accumulates the vertical Gaussian pass for row `y` from `ring` into zero-initialized `out_row`.
fn blur_vert_row(
    ring: &[[f32; 4]],
    ring_rows: usize,
    w: usize,
    h: usize,
    y: usize,
    kernel: &BlurKernel,
    out_row: &mut [[f32; 4]],
) {
    for (tap_idx, &weight) in kernel.weights().iter().enumerate() {
        let sy = (y + tap_idx).saturating_sub(kernel.r).min(h - 1);
        let slot = (sy % ring_rows) * w;
        let h_row = &ring[slot..slot + w];
        for (acc, &p) in out_row.iter_mut().zip(h_row) {
            acc[0] += p[0] * weight;
            acc[1] += p[1] * weight;
            acc[2] += p[2] * weight;
            acc[3] += p[3] * weight;
        }
    }
    for acc in out_row.iter_mut() {
        for ch in acc.iter_mut() {
            let v = *ch * kernel.inv;
            *ch = if v.is_finite() { v } else { sanitize_sample_f32(v) };
        }
    }
}

/// Allocates a `(2r + 1).min(h)`-row ring buffer and one sanitized-row scratch buffer, priming
/// rows `0..r.min(h)`. Because `ring_rows <= h` and callers guarantee `w * h <= src.len()`,
/// `ring_rows * w` cannot overflow `usize` or exceed the input allocation.
fn prime_blur_ring(
    src: &[[f32; 4]],
    w: usize,
    h: usize,
    kernel: &BlurKernel,
) -> (Vec<[f32; 4]>, Vec<[f32; 4]>, usize) {
    let ring_rows = kernel.taps.min(h);
    let mut ring = vec![[0.0f32; 4]; ring_rows * w];
    let mut clean_row = vec![[0.0f32; 4]; w];
    for sy in 0..kernel.r.min(h) {
        let row = sy * w;
        blur_horiz_row(&src[row..row + w], &mut clean_row, &mut ring[row..row + w], kernel);
    }
    (ring, clean_row, ring_rows)
}

/// Streams separable blur from `src` into freshly zeroed `dst` via a rolling `(2r + 1)`-row ring.
fn blur_into(src: &[[f32; 4]], dst: &mut [[f32; 4]], w: usize, h: usize, kernel: &BlurKernel) {
    let (mut ring, mut clean_row, ring_rows) = prime_blur_ring(src, w, h, kernel);
    for (y, out_row) in dst.chunks_exact_mut(w).enumerate() {
        let next_y = y + kernel.r;
        if next_y < h {
            let slot = (next_y % ring_rows) * w;
            blur_horiz_row(
                &src[next_y * w..(next_y + 1) * w],
                &mut clean_row,
                &mut ring[slot..slot + w],
                kernel,
            );
        }
        blur_vert_row(&ring, ring_rows, w, h, y, kernel, out_row);
    }
}

/// Streams separable blur in place across `pixels` using a rolling `(2r + 1)`-row ring.
///
/// Each input row `sy` is blurred horizontally into `ring[sy % ring_rows]` before output row `y`
/// overwrites `pixels[y]` (since `next_y = y + r >= y` and `ring` retains the full `[y - r, y + r]`
/// window), so overwriting `pixels[y]` never clobbers an unread source row.
fn blur_in_place(pixels: &mut [[f32; 4]], w: usize, h: usize, kernel: &BlurKernel) {
    let (mut ring, mut clean_row, ring_rows) = prime_blur_ring(pixels, w, h, kernel);
    for y in 0..h {
        let next_y = y + kernel.r;
        if next_y < h {
            let slot = (next_y % ring_rows) * w;
            blur_horiz_row(
                &pixels[next_y * w..(next_y + 1) * w],
                &mut clean_row,
                &mut ring[slot..slot + w],
                kernel,
            );
        }
        let out_row = &mut pixels[y * w..(y + 1) * w];
        out_row.fill([0.0f32; 4]);
        blur_vert_row(&ring, ring_rows, w, h, y, kernel, out_row);
    }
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
    let kernel = BlurKernel::new(params);
    let mut out = vec![[0.0f32; 4]; total];
    blur_into(&src.pixels[..total], &mut out, w, h, &kernel);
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
    PreparedWipe::from_params(params).eval(primary, secondary, uv)
}

#[inline]
fn map_rgb_alloc(pixels: &[[f32; 4]], f: impl Fn([f32; 3]) -> [f32; 3]) -> Vec<[f32; 4]> {
    pixels
        .iter()
        .map(|&px| {
            let rgb = f([px[0], px[1], px[2]]);
            [rgb[0], rgb[1], rgb[2], sanitize_sample_f32(px[3])]
        })
        .collect()
}

#[inline]
fn map_rgb_in_place(pixels: &mut [[f32; 4]], f: impl Fn([f32; 3]) -> [f32; 3]) {
    for px in pixels {
        let rgb = f([px[0], px[1], px[2]]);
        *px = [rgb[0], rgb[1], rgb[2], sanitize_sample_f32(px[3])];
    }
}

/// Fuses allocation of the working frame with the first active stage, skipping `primary.clone()`.
fn eval_first_stage(
    primary: &RgbaImageF32,
    secondary: Option<&RgbaImageF32>,
    stage: &GradeStage,
) -> Result<RgbaImageF32, GradeError> {
    let w = primary.width;
    let h = primary.height;
    let pixels = match stage {
        GradeStage::Primary(p) => PreparedPrimary::from_params(p).eval_alloc(&primary.pixels),
        GradeStage::Cdl(cdl) => PreparedCdl::from_params(cdl).eval_alloc(&primary.pixels),
        GradeStage::Lut3d(lut) => PreparedLut::from_params(lut).eval_alloc(&primary.pixels),
        GradeStage::Grain(grain) => {
            PreparedGrain::from_params(grain).eval_alloc(&primary.pixels, w as usize, h as usize)
        }
        GradeStage::Blur(blur) => return Ok(eval_blur_separable(primary, blur)),
        GradeStage::Wipe(wipe) => {
            let sec = secondary.ok_or(GradeError::MissingSecondaryInput)?;
            PreparedWipe::from_params(wipe).eval_alloc(&primary.pixels, &sec.pixels, w, h)
        }
        GradeStage::Custom(_) => {
            return Err(GradeError::UnsupportedOnCpu("custom WGSL stage"));
        }
    };
    Ok(RgbaImageF32 { width: w, height: h, pixels })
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
    if chain.active_stages().any(|s| matches!(s, GradeStage::Custom(_))) {
        return Err(GradeError::UnsupportedOnCpu("custom WGSL stage"));
    }

    let mut stages = chain.active_stages();
    let Some(first) = stages.next() else {
        return Ok(primary.clone());
    };
    let mut cur = eval_first_stage(primary, secondary, first)?;
    let w = cur.width;
    let h = cur.height;

    for stage in stages {
        match stage {
            GradeStage::Primary(p) => PreparedPrimary::from_params(p).eval_in_place(&mut cur.pixels),
            GradeStage::Cdl(cdl) => PreparedCdl::from_params(cdl).eval_in_place(&mut cur.pixels),
            GradeStage::Lut3d(lut) => PreparedLut::from_params(lut).eval_in_place(&mut cur.pixels),
            GradeStage::Grain(grain) => {
                PreparedGrain::from_params(grain).eval_in_place(
                    &mut cur.pixels,
                    w as usize,
                    h as usize,
                );
            }
            GradeStage::Blur(blur) => {
                if !blur.is_identity() {
                    let kernel = BlurKernel::new(blur);
                    blur_in_place(&mut cur.pixels, w as usize, h as usize, &kernel);
                }
            }
            GradeStage::Wipe(wipe) => {
                let sec = secondary.ok_or(GradeError::MissingSecondaryInput)?;
                PreparedWipe::from_params(wipe).eval_in_place(&mut cur.pixels, &sec.pixels, w, h);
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
