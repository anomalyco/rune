//! GPU-free composable layer/image effects (`RenderEffect`), blur mask filters (`BlurStyle`),
//! Skia's sigma-to-radius conversions, and shared anisotropic downsample-blur planning.
//!
//! Both `rune-render-fx::render_effect::RenderEffectPass` (GPU, lazy runtime-WGSL) and
//! `rune-cpu-boot` (CPU software fallback) execute the same [`BlurPlan`] and [`RenderEffectChain`]
//! semantics, including anisotropic `(sigma_x, sigma_y)`, all four [`TileMode`]s, and
//! `sigma > 64` via iterative per-axis 2× downsampling.

#![forbid(unsafe_code)]

mod draw;

use rune_core::BlendMode;

use crate::paint_shader::{ColorFilter, TileMode};

pub use draw::{LAYER_RENDER_EFFECT_PARAM, LayerRenderEffectDraw};

/// Skia's `kBlurSigmaScale` (`1 / sqrt(3)`), converting between box-blur radius and Gaussian sigma.
pub const BLUR_SIGMA_SCALE: f32 = 0.577_35;

/// Maximum Gaussian standard deviation (in device pixels) supported by [`RenderEffect`] blurs.
/// Values above `64.0` are executed via iterative per-axis 2× downsampling.
pub const MAX_RENDER_EFFECT_SIGMA: f32 = 512.0;

/// Per-axis effective sigma ceiling above which [`plan_blur`] inserts another 2× downsample step.
pub const BLUR_DOWNSAMPLE_SIGMA: f32 = 8.0;

/// Maximum integer half-kernel radius (excluding center tap) stored in a [`BlurKernel`].
pub const MAX_BLUR_KERNEL_RADIUS: usize = 24;

/// Maximum packed `vec4<f32>` entries in a [`BlurKernel`] (`1 + MAX_BLUR_KERNEL_RADIUS <= 32`).
pub const MAX_BLUR_KERNEL_TAPS: usize = 32;

/// Maximum iterative 2× downsample steps generated per blur (`2^8 = 256×`).
pub const MAX_BLUR_DOWNSAMPLE_STEPS: usize = 8;

/// Converts a blur radius (in device pixels) to Gaussian sigma using Skia's
/// `SkBlurMask::ConvertRadiusToSigma` rule (`0.57735 * radius + 0.5` for `radius > 0`).
#[inline]
pub fn radius_to_sigma(radius: f32) -> f32 {
    if radius.is_finite() && radius > 0.0 {
        BLUR_SIGMA_SCALE * radius + 0.5
    } else {
        0.0
    }
}

/// Converts a Gaussian sigma (in device pixels) to blur radius using Skia's
/// `SkBlurMask::ConvertSigmaToRadius` rule (`(sigma - 0.5) / 0.57735` for `sigma > 0.5`).
#[inline]
pub fn sigma_to_radius(sigma: f32) -> f32 {
    if sigma.is_finite() && sigma > 0.5 {
        (sigma - 0.5) / BLUR_SIGMA_SCALE
    } else {
        0.0
    }
}

/// Sanitizes a blur standard deviation to `0.0..=MAX_RENDER_EFFECT_SIGMA` (`NaN` -> `0.0`).
#[inline]
pub fn sanitize_effect_sigma(sigma: f32) -> f32 {
    if sigma.is_finite() && sigma > 0.0 {
        sigma.min(MAX_RENDER_EFFECT_SIGMA)
    } else {
        0.0
    }
}

/// Conservative `3 * sigma` pixel support radius for a Gaussian blur of `sigma`.
#[inline]
pub fn blur_support_radius(sigma: f32) -> u32 {
    let s = sanitize_effect_sigma(sigma);
    if s <= 1e-4 { 0 } else { (3.0 * s).ceil() as u32 }
}

/// Blur mask filter style matching Skia's `SkBlurStyle`.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum BlurStyle {
    /// Fuzzy inside and outside (`blur`).
    #[default]
    Normal = 0,
    /// Solid original inside, fuzzy outside (`src + blur * (1 - src.a)`).
    Solid = 1,
    /// Transparent inside, fuzzy outside (`blur * (1 - src.a)`).
    Outer = 2,
    /// Fuzzy inside, transparent outside (`blur * src.a`).
    Inner = 3,
}

impl BlurStyle {
    /// Numeric discriminant (`0..=3`) matching WGSL uniform constants.
    #[inline]
    pub const fn as_u32(self) -> u32 {
        self as u32
    }

    /// Combines a premultiplied original pixel `src` and blurred pixel `blur` under this style.
    #[inline]
    pub fn combine_premul(self, src: [f32; 4], blur: [f32; 4]) -> [f32; 4] {
        let sa = if src[3].is_finite() { src[3].clamp(0.0, 1.0) } else { 0.0 };
        let inv_sa = 1.0 - sa;
        match self {
            Self::Normal => blur,
            Self::Solid => std::array::from_fn(|k| (src[k] + blur[k] * inv_sa).clamp(0.0, 1.0)),
            Self::Outer => blur.map(|v| (v * inv_sa).clamp(0.0, 1.0)),
            Self::Inner => blur.map(|v| (v * sa).clamp(0.0, 1.0)),
        }
    }

    /// Combines original and blurred scalar alpha coverage in `0.0..=1.0`.
    #[inline]
    pub fn combine_alpha(self, src_a: f32, blur_a: f32) -> f32 {
        let s = if src_a.is_finite() { src_a.clamp(0.0, 1.0) } else { 0.0 };
        let b = if blur_a.is_finite() { blur_a.clamp(0.0, 1.0) } else { 0.0 };
        match self {
            Self::Normal => b,
            Self::Solid => (s + b * (1.0 - s)).clamp(0.0, 1.0),
            Self::Outer => (b * (1.0 - s)).clamp(0.0, 1.0),
            Self::Inner => (b * s).clamp(0.0, 1.0),
        }
    }
}

/// One symmetric 1D integer-offset Gaussian half-kernel (`weights[0]` is the center tap,
/// `weights[k]` applies to both `-k` and `+k` for `1..=radius`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlurKernel {
    pub radius: usize,
    pub weights: [f32; MAX_BLUR_KERNEL_TAPS],
}

impl BlurKernel {
    /// Builds a normalized 1D Gaussian half-kernel for `sigma`. When `3 * sigma` exceeds
    /// [`MAX_BLUR_KERNEL_RADIUS`] (for example, a huge `sigma` on a 1-pixel buffer), weights are
    /// normalized against the continuous Gaussian integral `sqrt(2π) * sigma` for `Decal` or the
    /// truncated tap sum otherwise.
    pub fn new(sigma: f32, tile: TileMode) -> Self {
        let mut weights = [0.0f32; MAX_BLUR_KERNEL_TAPS];
        if !sigma.is_finite() || sigma <= 1e-4 {
            weights[0] = 1.0;
            return Self { radius: 0, weights };
        }
        let want = (3.0 * sigma).ceil() as usize;
        let radius = want.min(MAX_BLUR_KERNEL_RADIUS);
        let inv_2s2 = 0.5 / (sigma * sigma);
        weights[0] = 1.0;
        let mut sum = 1.0f32;
        for (k, slot) in weights[1..=radius].iter_mut().enumerate() {
            let d = (k + 1) as f32;
            let w = (-d * d * inv_2s2).exp();
            *slot = w;
            sum += 2.0 * w;
        }
        let norm = if want > MAX_BLUR_KERNEL_RADIUS && tile == TileMode::Decal {
            sum.max((std::f32::consts::TAU).sqrt() * sigma)
        } else {
            sum.max(1e-6)
        };
        let inv = 1.0 / norm;
        for w in &mut weights[..=radius] {
            *w *= inv;
        }
        Self { radius, weights }
    }
}

/// Shared anisotropic downsample-blur-upsample execution plan for CPU and GPU paths.
#[derive(Clone, Debug, PartialEq)]
pub struct BlurPlan {
    /// Original input/output extent `[width, height]`.
    pub size: [u32; 2],
    /// Intermediate extents produced by each 2× per-axis downsample step.
    pub down_steps: Vec<[u32; 2]>,
    /// Working extent at which the separable Gaussian passes run.
    pub work: [u32; 2],
    /// Effective Gaussian sigma `[sx, sy]` in `work`-space pixels (variance-compensated).
    pub work_sigma: [f32; 2],
}

/// Computes an anisotropic [`BlurPlan`] for `size` and `(sigma_x, sigma_y)`.
///
/// Each axis is halved independently while its remaining sigma exceeds [`BLUR_DOWNSAMPLE_SIGMA`]
/// and its extent is greater than `1`, keeping crisp axes at full 1:1 resolution while bounding
/// the separable kernel to [`MAX_BLUR_KERNEL_RADIUS`] even for `sigma > 64`.
pub fn plan_blur(size: [u32; 2], sigma_x: f32, sigma_y: f32) -> BlurPlan {
    let sx = sanitize_effect_sigma(sigma_x);
    let sy = sanitize_effect_sigma(sigma_y);
    if size[0] == 0 || size[1] == 0 {
        return BlurPlan { size, down_steps: Vec::new(), work: size, work_sigma: [0.0, 0.0] };
    }
    let mut cur = size;
    let mut down_steps = Vec::new();
    for _ in 0..MAX_BLUR_DOWNSAMPLE_STEPS {
        let scale_x = size[0] as f32 / cur[0] as f32;
        let scale_y = size[1] as f32 / cur[1] as f32;
        let halve_x = cur[0] > 1 && sx / scale_x > BLUR_DOWNSAMPLE_SIGMA;
        let halve_y = cur[1] > 1 && sy / scale_y > BLUR_DOWNSAMPLE_SIGMA;
        if !halve_x && !halve_y {
            break;
        }
        let next = [
            if halve_x { cur[0].div_ceil(2) } else { cur[0] },
            if halve_y { cur[1].div_ceil(2) } else { cur[1] },
        ];
        if next == cur {
            break;
        }
        down_steps.push(next);
        cur = next;
    }
    let eff = |s: f32, orig: u32, work: u32| -> f32 {
        if s <= 1e-4 {
            return 0.0;
        }
        let scale = (orig as f32 / work as f32).max(1.0);
        if scale <= 1.0 {
            return s;
        }
        // Subtract box-prefilter + bilinear-reconstruction variance (matches `layer_blur`).
        let var = (scale * scale - 1.0) * 0.25;
        (s * s - var).max(0.0).sqrt() / scale
    };
    BlurPlan {
        size,
        down_steps,
        work: cur,
        work_sigma: [eff(sx, size[0], cur[0]), eff(sy, size[1], cur[1])],
    }
}

/// One node in a composable [`RenderEffectChain`] (matching Android's `RenderEffect` and Skia's
/// `SkImageFilters` / `SkMaskFilter::MakeBlur`).
#[derive(Clone, Debug, PartialEq)]
pub enum RenderEffect {
    /// Anisotropic premultiplied Gaussian blur with explicit edge [`TileMode`].
    Blur { sigma_x: f32, sigma_y: f32, tile: TileMode },
    /// Blur mask filter (`Normal`, `Solid`, `Outer`, `Inner`) applied against the node's input.
    BlurMask { style: BlurStyle, sigma_x: f32, sigma_y: f32 },
    /// Alpha-cast drop shadow (`color` is premultiplied RGBA in target space). When `shadow_only`
    /// is `true`, omits the original source (matching `SkImageFilters::DropShadowOnly`).
    DropShadow {
        dx: f32,
        dy: f32,
        sigma_x: f32,
        sigma_y: f32,
        color: [f32; 4],
        shadow_only: bool,
    },
    /// Per-pixel colour filter (4×5 matrix, blend-mode, lighting, or composed).
    ColorFilter(ColorFilter),
    /// Translates the image by `(dx, dy)` device pixels (bilinear, transparent outside bounds).
    Offset { dx: f32, dy: f32 },
    /// Applies `inner` first and feeds its result into `outer` (matching Skia's
    /// `SkImageFilters::Compose` and Android's `RenderEffect.createChainEffect`).
    Compose { outer: Box<RenderEffect>, inner: Box<RenderEffect> },
    /// Evaluates `dst` and `src` against this node's input and composites `src` over `dst` using
    /// `mode` (matching Skia's `SkImageFilters::Blend` and Android's
    /// `RenderEffect.createBlendModeEffect`).
    Blend { dst: Box<RenderEffectChain>, src: Box<RenderEffectChain>, mode: BlendMode },
}

impl RenderEffect {
    /// Convenience constructor for a blur using Skia's radius-to-sigma conversion.
    #[inline]
    pub fn blur_radius(radius_x: f32, radius_y: f32, tile: TileMode) -> Self {
        Self::Blur {
            sigma_x: radius_to_sigma(radius_x),
            sigma_y: radius_to_sigma(radius_y),
            tile,
        }
    }

    /// Convenience constructor for an isotropic blur mask filter.
    #[inline]
    pub fn blur_mask(style: BlurStyle, sigma: f32) -> Self {
        Self::BlurMask { style, sigma_x: sigma, sigma_y: sigma }
    }

    /// Convenience constructor for an isotropic blur mask filter using Skia's radius-to-sigma
    /// conversion.
    #[inline]
    pub fn blur_mask_radius(style: BlurStyle, radius: f32) -> Self {
        Self::blur_mask(style, radius_to_sigma(radius))
    }

    /// Composes `inner` followed by `outer` (matching Android's `createChainEffect(outer, inner)`).
    #[inline]
    pub fn compose(outer: Self, inner: Self) -> Self {
        Self::Compose { outer: Box::new(outer), inner: Box::new(inner) }
    }

    /// Blends the outputs of `src` and `dst` (each reading this node's input) with `mode`.
    #[inline]
    pub fn blend(dst: RenderEffectChain, src: RenderEffectChain, mode: BlendMode) -> Self {
        Self::Blend { dst: Box::new(dst), src: Box::new(src), mode }
    }

    /// Returns `true` when this effect is a no-op.
    pub fn is_noop(&self) -> bool {
        match self {
            Self::Blur { sigma_x, sigma_y, .. } => {
                sanitize_effect_sigma(*sigma_x) <= 1e-4 && sanitize_effect_sigma(*sigma_y) <= 1e-4
            }
            Self::BlurMask { style, sigma_x, sigma_y } => {
                let zero = sanitize_effect_sigma(*sigma_x) <= 1e-4
                    && sanitize_effect_sigma(*sigma_y) <= 1e-4;
                zero && matches!(style, BlurStyle::Normal | BlurStyle::Solid)
            }
            Self::DropShadow { color, shadow_only, .. } => {
                !*shadow_only && (!color[3].is_finite() || color[3] <= 0.0)
            }
            Self::ColorFilter(f) => f.is_identity(),
            Self::Offset { dx, dy } => {
                (!dx.is_finite() || *dx == 0.0) && (!dy.is_finite() || *dy == 0.0)
            }
            Self::Compose { outer, inner } => outer.is_noop() && inner.is_noop(),
            Self::Blend { dst, src, mode } => {
                (*mode == BlendMode::Dst && dst.is_noop())
                    || (*mode == BlendMode::Src && src.is_noop())
            }
        }
    }

    /// Expands `[x0, y0, x1, y1]` to cover this effect's output support.
    pub fn map_bounds(&self, r: [f32; 4]) -> [f32; 4] {
        match self {
            Self::Blur { sigma_x, sigma_y, .. } => {
                let px = blur_support_radius(*sigma_x) as f32;
                let py = blur_support_radius(*sigma_y) as f32;
                [r[0] - px, r[1] - py, r[2] + px, r[3] + py]
            }
            Self::BlurMask { style, sigma_x, sigma_y } => {
                if *style == BlurStyle::Inner {
                    return r;
                }
                let px = blur_support_radius(*sigma_x) as f32;
                let py = blur_support_radius(*sigma_y) as f32;
                [r[0] - px, r[1] - py, r[2] + px, r[3] + py]
            }
            Self::DropShadow { dx, dy, sigma_x, sigma_y, shadow_only, .. } => {
                let ox = if dx.is_finite() { *dx } else { 0.0 };
                let oy = if dy.is_finite() { *dy } else { 0.0 };
                let px = blur_support_radius(*sigma_x) as f32;
                let py = blur_support_radius(*sigma_y) as f32;
                let sh = [r[0] + ox - px, r[1] + oy - py, r[2] + ox + px, r[3] + oy + py];
                if *shadow_only {
                    sh
                } else {
                    [r[0].min(sh[0]), r[1].min(sh[1]), r[2].max(sh[2]), r[3].max(sh[3])]
                }
            }
            Self::ColorFilter(_) => r,
            Self::Offset { dx, dy } => {
                let ox = if dx.is_finite() { *dx } else { 0.0 };
                let oy = if dy.is_finite() { *dy } else { 0.0 };
                [r[0] + ox, r[1] + oy, r[2] + ox, r[3] + oy]
            }
            Self::Compose { outer, inner } => outer.map_bounds(inner.map_bounds(r)),
            Self::Blend { dst, src, .. } => {
                let d = dst.output_bounds(r);
                let s = src.output_bounds(r);
                [d[0].min(s[0]), d[1].min(s[1]), d[2].max(s[2]), d[3].max(s[3])]
            }
        }
    }
}

/// Ordered sequence of [`RenderEffect`] stages plus optional clip-to-layer rect and layer alpha
/// (matching `saveLayer` + Android `RenderEffect.createChainEffect`).
#[derive(Clone, Debug, PartialEq)]
pub struct RenderEffectChain {
    /// Stages applied in order (`steps[0]` reads the source layer).
    pub steps: Vec<RenderEffect>,
    /// Optional layer-local clip rectangle `[x0, y0, x1, y1]` applied to the final output.
    pub clip_rect: Option<[f32; 4]>,
    /// Final layer opacity in `0.0..=1.0` applied to the completed chain.
    pub alpha: f32,
}

impl Default for RenderEffectChain {
    #[inline]
    fn default() -> Self {
        Self { steps: Vec::new(), clip_rect: None, alpha: 1.0 }
    }
}

impl RenderEffectChain {
    /// Creates an empty chain with `alpha = 1.0` and no clip.
    #[inline]
    pub fn new() -> Self {
        Self::default()
    }

    /// Appends `effect` to the end of the chain.
    #[inline]
    pub fn then(mut self, effect: RenderEffect) -> Self {
        self.steps.push(effect);
        self
    }

    /// Restricts the final output to layer-local `[x0, y0, x1, y1]`.
    #[inline]
    pub fn clip(mut self, rect: [f32; 4]) -> Self {
        self.clip_rect = Some(rect);
        self
    }

    /// Sets the final layer opacity (clamped to `0.0..=1.0`; `NaN` -> `0.0`).
    #[inline]
    pub fn alpha(mut self, alpha: f32) -> Self {
        self.alpha = if alpha.is_finite() { alpha.clamp(0.0, 1.0) } else { 0.0 };
        self
    }

    /// Computes the output bounds `[x0, y0, x1, y1]` for an input rect `r`, intersected with
    /// [`Self::clip_rect`] when set.
    pub fn output_bounds(&self, mut r: [f32; 4]) -> [f32; 4] {
        for step in &self.steps {
            r = step.map_bounds(r);
        }
        if let Some(c) = self.clip_rect {
            r = [r[0].max(c[0]), r[1].max(c[1]), r[2].min(c[2]), r[3].min(c[3])];
        }
        r
    }

    /// Evaluates this chain on a tightly packed premultiplied `RGBA8` buffer of `width × height`
    /// on the CPU, returning a new `RGBA8` buffer (or empty `Vec` on invalid dimensions).
    pub fn apply_rgba_premul_u8(&self, src: &[u8], width: u32, height: u32, srgb: bool) -> Vec<u8> {
        let Some(px_count) = (width as usize).checked_mul(height as usize) else {
            return Vec::new();
        };
        if width == 0 || height == 0 || src.len() < px_count.saturating_mul(4) {
            return Vec::new();
        }
        let inv = 1.0 / 255.0;
        let mut cur: Vec<[f32; 4]> = src[..px_count * 4]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| [p[0] as f32 * inv, p[1] as f32 * inv, p[2] as f32 * inv, p[3] as f32 * inv])
            .collect();
        self.apply_premul_f32(&mut cur, width, height, srgb);
        let mut out = Vec::with_capacity(px_count * 4);
        for c in cur {
            for ch in c {
                let v = if ch.is_finite() { ch.clamp(0.0, 1.0) } else { 0.0 };
                out.push((v * 255.0).round() as u8);
            }
        }
        out
    }

    /// Evaluates this chain in place on premultiplied float `RGBA` pixels of `width × height`.
    pub fn apply_premul_f32(&self, buf: &mut Vec<[f32; 4]>, width: u32, height: u32, srgb: bool) {
        let Some(px_count) = (width as usize).checked_mul(height as usize) else {
            return;
        };
        if width == 0 || height == 0 || buf.len() < px_count {
            return;
        }
        buf.truncate(px_count);
        for step in &self.steps {
            apply_step_premul_f32(step, buf, width, height, px_count, srgb);
        }
        let alpha = if self.alpha.is_finite() { self.alpha.clamp(0.0, 1.0) } else { 0.0 };
        if self.clip_rect.is_some() || alpha < 1.0 {
            for y in 0..height {
                let py = y as f32 + 0.5;
                for x in 0..width {
                    let px = x as f32 + 0.5;
                    let inside = self.clip_rect.is_none_or(|c| {
                        px >= c[0] && px < c[2] && py >= c[1] && py < c[3]
                    });
                    let slot = &mut buf[y as usize * width as usize + x as usize];
                    if !inside || alpha <= 0.0 {
                        *slot = [0.0; 4];
                    } else if alpha < 1.0 {
                        *slot = slot.map(|v| v * alpha);
                    }
                }
            }
        }
    }
}

fn apply_step_premul_f32(
    step: &RenderEffect,
    buf: &mut Vec<[f32; 4]>,
    width: u32,
    height: u32,
    px_count: usize,
    srgb: bool,
) {
    if step.is_noop() {
        return;
    }
    match step {
        RenderEffect::Blur { sigma_x, sigma_y, tile } => {
            *buf = blur_premul_f32(buf, [width, height], *sigma_x, *sigma_y, *tile);
        }
        RenderEffect::BlurMask { style, sigma_x, sigma_y } => {
            let blurred =
                blur_premul_f32(buf, [width, height], *sigma_x, *sigma_y, TileMode::Decal);
            for (s, b) in buf.iter_mut().zip(blurred.iter()) {
                *s = style.combine_premul(*s, *b);
            }
        }
        RenderEffect::DropShadow { dx, dy, sigma_x, sigma_y, color, shadow_only } => {
            let ox = if dx.is_finite() { *dx } else { 0.0 };
            let oy = if dy.is_finite() { *dy } else { 0.0 };
            let col = color.map(|v| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 });
            let blurred =
                blur_premul_f32(buf, [width, height], *sigma_x, *sigma_y, TileMode::Decal);
            let mut out = vec![[0.0f32; 4]; px_count];
            for y in 0..height {
                let sy = y as f32 + 0.5 - oy;
                for x in 0..width {
                    let sx = x as f32 + 0.5 - ox;
                    let sa =
                        sample_bilinear_f32(&blurred, [width, height], [sx, sy], TileMode::Decal)[3]
                            .clamp(0.0, 1.0);
                    let sh = col.map(|v| v * sa);
                    let idx = y as usize * width as usize + x as usize;
                    out[idx] = if *shadow_only {
                        sh
                    } else {
                        let s = buf[idx];
                        let inv_a = 1.0 - s[3].clamp(0.0, 1.0);
                        std::array::from_fn(|k| (s[k] + sh[k] * inv_a).clamp(0.0, 1.0))
                    };
                }
            }
            *buf = out;
        }
        RenderEffect::ColorFilter(filter) => {
            for px in buf.iter_mut() {
                *px = filter.apply_premul(*px, srgb);
            }
        }
        RenderEffect::Offset { dx, dy } => {
            let ox = if dx.is_finite() { *dx } else { 0.0 };
            let oy = if dy.is_finite() { *dy } else { 0.0 };
            let mut out = vec![[0.0f32; 4]; px_count];
            for y in 0..height {
                let sy = y as f32 + 0.5 - oy;
                for x in 0..width {
                    let sx = x as f32 + 0.5 - ox;
                    out[y as usize * width as usize + x as usize] =
                        sample_bilinear_f32(buf, [width, height], [sx, sy], TileMode::Decal);
                }
            }
            *buf = out;
        }
        RenderEffect::Compose { outer, inner } => {
            apply_step_premul_f32(inner, buf, width, height, px_count, srgb);
            apply_step_premul_f32(outer, buf, width, height, px_count, srgb);
        }
        RenderEffect::Blend { dst, src, mode } => {
            let mut dst_buf = buf.clone();
            dst.apply_premul_f32(&mut dst_buf, width, height, srgb);
            let mut src_buf = buf.clone();
            src.apply_premul_f32(&mut src_buf, width, height, srgb);
            for ((out, s), d) in buf.iter_mut().zip(src_buf.iter()).zip(dst_buf.iter()) {
                *out = mode.blend_premul_unorm(*s, *d);
            }
        }
    }
}

#[inline]
fn load_f32(buf: &[[f32; 4]], size: [u32; 2], x: i32, y: i32, tile: TileMode) -> [f32; 4] {
    let (Some(tx), Some(ty)) =
        (tile.apply_index(x, size[0] as i32), tile.apply_index(y, size[1] as i32))
    else {
        return [0.0; 4];
    };
    buf[ty as usize * size[0] as usize + tx as usize]
}

fn sample_bilinear_f32(buf: &[[f32; 4]], size: [u32; 2], p: [f32; 2], tile: TileMode) -> [f32; 4] {
    let lx = p[0] - 0.5;
    let ly = p[1] - 0.5;
    let bx = lx.floor();
    let by = ly.floor();
    let fx = lx - bx;
    let fy = ly - by;
    let (x0, y0) = (bx as i32, by as i32);
    let (x1, y1) = (x0.saturating_add(1), y0.saturating_add(1));
    let c00 = load_f32(buf, size, x0, y0, tile);
    let c10 = load_f32(buf, size, x1, y0, tile);
    let c01 = load_f32(buf, size, x0, y1, tile);
    let c11 = load_f32(buf, size, x1, y1, tile);
    std::array::from_fn(|k| {
        let top = c00[k] + (c10[k] - c00[k]) * fx;
        let bot = c01[k] + (c11[k] - c01[k]) * fx;
        top + (bot - top) * fy
    })
}

fn resample_f32(src: &[[f32; 4]], src_size: [u32; 2], dst_size: [u32; 2], tile: TileMode) -> Vec<[f32; 4]> {
    let sx = src_size[0] as f32 / dst_size[0] as f32;
    let sy = src_size[1] as f32 / dst_size[1] as f32;
    let mut out = vec![[0.0f32; 4]; dst_size[0] as usize * dst_size[1] as usize];
    for y in 0..dst_size[1] {
        let py = (y as f32 + 0.5) * sy;
        let row = y as usize * dst_size[0] as usize;
        for x in 0..dst_size[0] {
            let px = (x as f32 + 0.5) * sx;
            out[row + x as usize] = sample_bilinear_f32(src, src_size, [px, py], tile);
        }
    }
    out
}

fn blur_axis_f32(
    src: &[[f32; 4]],
    size: [u32; 2],
    horizontal: bool,
    kernel: &BlurKernel,
    tile: TileMode,
) -> Vec<[f32; 4]> {
    if kernel.radius == 0 {
        return src.to_vec();
    }
    let mut out = vec![[0.0f32; 4]; size[0] as usize * size[1] as usize];
    let w0 = kernel.weights[0];
    for y in 0..size[1] as i32 {
        let row = y as usize * size[0] as usize;
        for x in 0..size[0] as i32 {
            let c = load_f32(src, size, x, y, tile);
            let mut acc = c.map(|v| v * w0);
            for k in 1..=kernel.radius {
                let wk = kernel.weights[k];
                let d = k as i32;
                let (a, b) = if horizontal {
                    (load_f32(src, size, x - d, y, tile), load_f32(src, size, x + d, y, tile))
                } else {
                    (load_f32(src, size, x, y - d, tile), load_f32(src, size, x, y + d, tile))
                };
                for ch in 0..4 {
                    acc[ch] += (a[ch] + b[ch]) * wk;
                }
            }
            out[row + x as usize] = acc;
        }
    }
    out
}

/// CPU anisotropic premultiplied Gaussian blur executing [`plan_blur`].
pub fn blur_premul_f32(
    src: &[[f32; 4]],
    size: [u32; 2],
    sigma_x: f32,
    sigma_y: f32,
    tile: TileMode,
) -> Vec<[f32; 4]> {
    let plan = plan_blur(size, sigma_x, sigma_y);
    if size[0] == 0 || size[1] == 0 || (plan.work_sigma[0] <= 1e-4 && plan.work_sigma[1] <= 1e-4 && plan.down_steps.is_empty()) {
        return src.to_vec();
    }
    let mut cur = src.to_vec();
    let mut cur_size = size;
    for &next_size in &plan.down_steps {
        cur = resample_f32(&cur, cur_size, next_size, tile);
        cur_size = next_size;
    }
    let kx = BlurKernel::new(plan.work_sigma[0], tile);
    if kx.radius > 0 {
        cur = blur_axis_f32(&cur, cur_size, true, &kx, tile);
    }
    let ky = BlurKernel::new(plan.work_sigma[1], tile);
    if ky.radius > 0 {
        cur = blur_axis_f32(&cur, cur_size, false, &ky, tile);
    }
    if cur_size != size {
        cur = resample_f32(&cur, cur_size, size, tile);
    }
    cur
}

#[cfg(test)]
#[path = "render_effect_tests.rs"]
mod tests;
