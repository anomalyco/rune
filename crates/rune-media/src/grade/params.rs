//! Declarative, ordered GPU video grading and compositing pass-chain specification.

use super::lut::{FNV1A_OFFSET_BASIS, Lut3d, LutInterpolation, fnv1a_update};
use std::sync::Arc;

/// Maximum separable Gaussian preview blur sigma in pixels.
pub const MAX_BLUR_RADIUS: f32 = 32.0;

/// Default middle-grey contrast pivot in linear light (`18%` reflectance).
pub const DEFAULT_CONTRAST_PIVOT: f32 = 0.18;

const IDENTITY_EPS: f32 = 1e-6;

/// Working color space in which the `Rgba16Float` grading pass chain executes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GradingSpace {
    /// Decoded linear light (extended linear sRGB, matching `video.wgsl` and
    /// `ExternalTextureColorSpace::LinearSrgb`).
    #[default]
    Linear,
    /// Source-encoded / log RGB directly after YCbCr matrix conversion, without applying the
    /// source transfer EOTF or gamut conversion — suited for log-space technical/creative LUTs.
    SourceEncoded,
}

/// Primary color-correction controls (exposure, white balance, lift/gamma/gain, contrast,
/// saturation).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrimaryGrade {
    /// Shadow lift offset per channel (`[0.0, 0.0, 0.0]` is identity).
    pub lift: [f32; 3],
    /// Midtone gamma per channel (`[1.0, 1.0, 1.0]` is identity; values `<= 0.01` clamp to `0.01`).
    pub gamma: [f32; 3],
    /// Highlight gain multiplier per channel (`[1.0, 1.0, 1.0]` is identity).
    pub gain: [f32; 3],
    /// Exposure adjustment in EV stops (`0.0` is identity; scales RGB by `2^exposure`).
    pub exposure: f32,
    /// Contrast slope around [`Self::pivot`] (`1.0` is identity).
    pub contrast: f32,
    /// Contrast pivot value (defaults to [`DEFAULT_CONTRAST_PIVOT`]).
    pub pivot: f32,
    /// Rec.709 luma-preserving saturation (`1.0` is identity, `0.0` is monochrome).
    pub saturation: f32,
    /// Warm (`+`) / cool (`-`) white-balance shift clamped to `[-1.0, 1.0]` (`0.0` is identity).
    pub temperature: f32,
    /// Magenta (`+`) / green (`-`) tint shift clamped to `[-1.0, 1.0]` (`0.0` is identity).
    pub tint: f32,
}

impl Default for PrimaryGrade {
    fn default() -> Self {
        Self::identity()
    }
}

impl PrimaryGrade {
    /// Exact no-op primary grade.
    #[must_use]
    pub const fn identity() -> Self {
        Self {
            lift: [0.0; 3],
            gamma: [1.0; 3],
            gain: [1.0; 3],
            exposure: 0.0,
            contrast: 1.0,
            pivot: DEFAULT_CONTRAST_PIVOT,
            saturation: 1.0,
            temperature: 0.0,
            tint: 0.0,
        }
    }

    #[must_use]
    pub const fn with_lift(mut self, lift: [f32; 3]) -> Self {
        self.lift = lift;
        self
    }

    #[must_use]
    pub const fn with_gamma(mut self, gamma: [f32; 3]) -> Self {
        self.gamma = gamma;
        self
    }

    #[must_use]
    pub const fn with_gain(mut self, gain: [f32; 3]) -> Self {
        self.gain = gain;
        self
    }

    #[must_use]
    pub const fn with_exposure(mut self, exposure: f32) -> Self {
        self.exposure = exposure;
        self
    }

    #[must_use]
    pub const fn with_contrast(mut self, contrast: f32) -> Self {
        self.contrast = contrast;
        self
    }

    #[must_use]
    pub const fn with_pivot(mut self, pivot: f32) -> Self {
        self.pivot = pivot;
        self
    }

    #[must_use]
    pub const fn with_saturation(mut self, saturation: f32) -> Self {
        self.saturation = saturation;
        self
    }

    #[must_use]
    pub const fn with_temperature(mut self, temperature: f32) -> Self {
        self.temperature = temperature;
        self
    }

    #[must_use]
    pub const fn with_tint(mut self, tint: f32) -> Self {
        self.tint = tint;
        self
    }

    /// Returns `true` when all parameters evaluate to the identity transform and the pass can be
    /// bypassed without touching the GPU.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        near3(self.lift, [0.0; 3])
            && near3(self.gamma, [1.0; 3])
            && near3(self.gain, [1.0; 3])
            && near(self.exposure, 0.0)
            && near(self.contrast, 1.0)
            && near(self.saturation, 1.0)
            && near(self.temperature, 0.0)
            && near(self.tint, 0.0)
    }

    /// Computes sanitized white-balance RGB multipliers from [`Self::temperature`] and
    /// [`Self::tint`].
    #[must_use]
    pub(crate) fn white_balance_rgb(&self) -> [f32; 3] {
        let temp = sanitize_clamped(self.temperature, -1.0, 1.0, 0.0);
        let tint = sanitize_clamped(self.tint, -1.0, 1.0, 0.0);
        [
            (1.0 + temp * 0.18 + tint * 0.06).max(0.1),
            (1.0 - tint * 0.12).max(0.1),
            (1.0 - temp * 0.18 + tint * 0.06).max(0.1),
        ]
    }
}

/// ASC Color Decision List (CDL v1.2) transform:
/// `out = pow(max(in * slope + offset, 0.0), power)` followed by Rec.709 luma saturation.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AscCdl {
    /// Per-channel slope (`>= 0.0`, default `[1.0; 3]`).
    pub slope: [f32; 3],
    /// Per-channel offset (default `[0.0; 3]`).
    pub offset: [f32; 3],
    /// Per-channel power (`> 0.0`, default `[1.0; 3]`).
    pub power: [f32; 3],
    /// Post-SOP saturation (`>= 0.0`, default `1.0`).
    pub saturation: f32,
}

impl Default for AscCdl {
    fn default() -> Self {
        Self::identity()
    }
}

impl AscCdl {
    /// Exact no-op ASC CDL transform.
    #[must_use]
    pub const fn identity() -> Self {
        Self { slope: [1.0; 3], offset: [0.0; 3], power: [1.0; 3], saturation: 1.0 }
    }

    #[must_use]
    pub const fn with_slope(mut self, slope: [f32; 3]) -> Self {
        self.slope = slope;
        self
    }

    #[must_use]
    pub const fn with_offset(mut self, offset: [f32; 3]) -> Self {
        self.offset = offset;
        self
    }

    #[must_use]
    pub const fn with_power(mut self, power: [f32; 3]) -> Self {
        self.power = power;
        self
    }

    #[must_use]
    pub const fn with_saturation(mut self, saturation: f32) -> Self {
        self.saturation = saturation;
        self
    }

    /// Returns `true` when this CDL stage is an exact identity transform.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        near3(self.slope, [1.0; 3])
            && near3(self.offset, [0.0; 3])
            && near3(self.power, [1.0; 3])
            && near(self.saturation, 1.0)
    }
}

/// 3D LUT grading stage referencing a shared [`Lut3d`].
#[derive(Clone, Debug, PartialEq)]
pub struct LutStage {
    /// Shared 3D LUT lattice.
    pub lut: Arc<Lut3d>,
    /// Blend intensity in `[0.0, 1.0]` (`0.0` bypasses the stage, `1.0` applies full LUT).
    pub intensity: f32,
    /// Trilinear vs tetrahedral 3D interpolation mode.
    pub interpolation: LutInterpolation,
}

impl LutStage {
    /// Creates a full-strength tetrahedral LUT stage.
    #[must_use]
    pub fn new(lut: Arc<Lut3d>) -> Self {
        Self { lut, intensity: 1.0, interpolation: LutInterpolation::Tetrahedral }
    }

    #[must_use]
    pub const fn with_intensity(mut self, intensity: f32) -> Self {
        self.intensity = intensity;
        self
    }

    #[must_use]
    pub const fn with_interpolation(mut self, interpolation: LutInterpolation) -> Self {
        self.interpolation = interpolation;
        self
    }

    /// Returns `true` when intensity is zero or non-finite and the LUT stage is a no-op.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        !self.intensity.is_finite() || self.intensity <= IDENTITY_EPS
    }
}

/// Deterministic, integer-hashed film grain generator with bit-exact CPU/GPU parity.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FilmGrain {
    /// Grain intensity in `[0.0, 1.0]` (`0.0` bypasses the pass).
    pub amount: f32,
    /// Grain cell size in output pixels, clamped to `[0.5, 8.0]` (`1.0` = per-pixel grain).
    pub size: f32,
    /// Envelope blend in `[0.0, 1.0]`: `0.0` concentrates grain in midtones, `1.0` is uniform.
    pub roughness: f32,
    /// Deterministic seed (typically frame index or clip seed).
    pub seed: u32,
    /// When `true` (default), applies identical luminance grain to R/G/B; when `false`, generates
    /// independent per-channel color grain.
    pub monochrome: bool,
}

impl Default for FilmGrain {
    fn default() -> Self {
        Self::identity()
    }
}

impl FilmGrain {
    /// Disabled film grain (`amount = 0.0`).
    #[must_use]
    pub const fn identity() -> Self {
        Self { amount: 0.0, size: 1.0, roughness: 0.5, seed: 0, monochrome: true }
    }

    #[must_use]
    pub const fn new(amount: f32, seed: u32) -> Self {
        Self { amount, size: 1.0, roughness: 0.5, seed, monochrome: true }
    }

    #[must_use]
    pub const fn with_size(mut self, size: f32) -> Self {
        self.size = size;
        self
    }

    #[must_use]
    pub const fn with_roughness(mut self, roughness: f32) -> Self {
        self.roughness = roughness;
        self
    }

    #[must_use]
    pub const fn with_seed(mut self, seed: u32) -> Self {
        self.seed = seed;
        self
    }

    #[must_use]
    pub const fn with_monochrome(mut self, monochrome: bool) -> Self {
        self.monochrome = monochrome;
        self
    }

    /// Returns `true` when grain amount is zero or non-finite.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        !self.amount.is_finite() || self.amount <= IDENTITY_EPS
    }
}

/// Separable 2-pass (horizontal + vertical) Gaussian preview blur.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreviewBlur {
    /// Gaussian sigma in pixels, clamped to `[0.0, MAX_BLUR_RADIUS]` (`0.0` bypasses blur).
    pub radius: f32,
}

impl Default for PreviewBlur {
    fn default() -> Self {
        Self::identity()
    }
}

impl PreviewBlur {
    /// Zero-radius identity blur.
    #[must_use]
    pub const fn identity() -> Self {
        Self { radius: 0.0 }
    }

    /// Creates a preview blur with Gaussian sigma `radius` pixels.
    #[must_use]
    pub const fn new(radius: f32) -> Self {
        Self { radius }
    }

    /// Returns `true` when blur radius is negligible (`<= 1e-4` px) or non-finite.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        !self.radius.is_finite() || self.radius <= 1e-4
    }

    /// Sanitized sigma and integer tap half-width (`1..=32`) for active blur passes.
    #[must_use]
    pub(crate) fn kernel_params(&self) -> (f32, u32) {
        let sigma = sanitize_clamped(self.radius, 0.0, MAX_BLUR_RADIUS, 0.0);
        let k = (sigma * 2.5).ceil().clamp(1.0, MAX_BLUR_RADIUS) as u32;
        (sigma, k)
    }
}

/// Comparison geometry for [`WipeComposite`].
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum WipeMode {
    /// Vertical split at `uv.x == position` (left = A, right = B).
    #[default]
    Vertical,
    /// Horizontal split at `uv.y == position` (top = A, bottom = B).
    Horizontal,
    /// Oriented split passing through `(position, 0.5)` with normal `(cos(angle_rad), sin(angle_rad))`.
    Diagonal { angle_rad: f32 },
    /// Uniform opacity crossfade `mix(A, B, position)`.
    Blend,
    /// Absolute channel difference `abs(A.rgb - B.rgb) * difference_gain`.
    Difference,
}

/// A/B wipe, split, blend, and difference compositor between the graded primary stream (A) and a
/// secondary reference/comparison frame (B).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WipeComposite {
    /// Split geometry or blend/difference mode.
    pub mode: WipeMode,
    /// Split coordinate or blend factor in `[0.0, 1.0]` (default `0.5`).
    pub position: f32,
    /// Soft transition width in normalized UV units, clamped to `[0.0, 0.5]` (`0.0` = hard edge).
    pub feather: f32,
    /// Optional divider line thickness in UV units, clamped to `[0.0, 0.05]` (`0.0` = hidden).
    pub divider_width: f32,
    /// RGBA color of the divider line when `divider_width > 0.0`.
    pub divider_color: [f32; 4],
    /// Gain multiplier applied in [`WipeMode::Difference`], clamped to `[0.0, 64.0]`.
    pub difference_gain: f32,
    /// When `true`, swaps A (primary) and B (secondary) inputs before compositing.
    pub swap_ab: bool,
}

impl Default for WipeComposite {
    fn default() -> Self {
        Self::vertical(0.5)
    }
}

impl WipeComposite {
    /// Creates a crisp vertical A/B wipe at `position` (`0.0..=1.0`).
    #[must_use]
    pub const fn vertical(position: f32) -> Self {
        Self {
            mode: WipeMode::Vertical,
            position,
            feather: 0.0,
            divider_width: 0.0,
            divider_color: [1.0, 1.0, 1.0, 0.85],
            difference_gain: 1.0,
            swap_ab: false,
        }
    }

    /// Creates a crisp horizontal A/B wipe at `position` (`0.0..=1.0`).
    #[must_use]
    pub const fn horizontal(position: f32) -> Self {
        Self { mode: WipeMode::Horizontal, ..Self::vertical(position) }
    }

    /// Creates a diagonal A/B wipe passing through `(position, 0.5)` at `angle_rad`.
    #[must_use]
    pub const fn diagonal(position: f32, angle_rad: f32) -> Self {
        Self { mode: WipeMode::Diagonal { angle_rad }, ..Self::vertical(position) }
    }

    /// Creates an opacity blend `mix(A, B, factor)`.
    #[must_use]
    pub const fn blend(factor: f32) -> Self {
        Self { mode: WipeMode::Blend, ..Self::vertical(factor) }
    }

    /// Creates an amplified difference view `abs(A - B) * gain`.
    #[must_use]
    pub const fn difference(gain: f32) -> Self {
        Self { mode: WipeMode::Difference, difference_gain: gain, ..Self::vertical(0.5) }
    }

    #[must_use]
    pub const fn with_feather(mut self, feather: f32) -> Self {
        self.feather = feather;
        self
    }

    #[must_use]
    pub const fn with_divider(mut self, width: f32, color: [f32; 4]) -> Self {
        self.divider_width = width;
        self.divider_color = color;
        self
    }

    #[must_use]
    pub const fn with_swap_ab(mut self, swap_ab: bool) -> Self {
        self.swap_ab = swap_ab;
        self
    }

    /// Returns `true` when this compositor is a pure identity (`Blend` with `position <= 0.0` and
    /// `swap_ab == false`).
    #[must_use]
    pub fn is_identity(&self) -> bool {
        !self.swap_ab
            && matches!(self.mode, WipeMode::Blend)
            && (!self.position.is_finite() || self.position <= IDENTITY_EPS)
    }
}

/// Custom WGSL grading/compositing pass cached strictly by `(shader_hash, variant_hash, format)`
/// — updating [`Self::params`] never triggers pipeline recompilation.
///
/// The `wgsl` snippet must define:
/// ```wgsl
/// fn grade_custom(
///     primary: vec4<f32>,
///     secondary: vec4<f32>,
///     uv: vec2<f32>,
///     params: array<vec4<f32>, 4>,
/// ) -> vec4<f32>
/// ```
#[derive(Clone, Debug, PartialEq)]
pub struct CustomPass {
    /// User WGSL source defining `grade_custom(...)`.
    pub wgsl: Arc<str>,
    /// Compile-time WGSL `const` defines (`(IDENT, WGSL_LITERAL)`), included in `variant_hash`.
    pub defines: Vec<(String, String)>,
    /// Uniform parameters passed into `grade_custom(..., params)` without rebuilding pipelines.
    pub params: [[f32; 4]; 4],
    /// When `false`, the custom pass is treated as identity and skipped.
    pub enabled: bool,
    /// Set `true` if `grade_custom` reads `secondary` (enforces secondary input validation).
    pub uses_secondary: bool,
}

impl CustomPass {
    /// Creates an enabled custom pass with no defines and zeroed uniform parameters.
    #[must_use]
    pub fn new(wgsl: impl Into<Arc<str>>) -> Self {
        Self {
            wgsl: wgsl.into(),
            defines: Vec::new(),
            params: [[0.0; 4]; 4],
            enabled: true,
            uses_secondary: false,
        }
    }

    #[must_use]
    pub fn with_define(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.defines.push((name.into(), value.into()));
        self
    }

    #[must_use]
    pub const fn with_params(mut self, params: [[f32; 4]; 4]) -> Self {
        self.params = params;
        self
    }

    #[must_use]
    pub const fn with_enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    #[must_use]
    pub const fn with_uses_secondary(mut self, uses_secondary: bool) -> Self {
        self.uses_secondary = uses_secondary;
        self
    }

    #[must_use]
    pub const fn is_identity(&self) -> bool {
        !self.enabled
    }

    /// Deterministic 64-bit hash of the custom WGSL source text.
    #[must_use]
    pub fn shader_hash(&self) -> u64 {
        fnv1a_update(FNV1A_OFFSET_BASIS, self.wgsl.as_bytes())
    }

    /// Deterministic 64-bit hash of sorted compile-time defines (independent of insertion order
    /// and independent of runtime [`Self::params`]).
    #[must_use]
    pub fn variant_hash(&self) -> u64 {
        let mut sorted: Vec<(&str, &str)> =
            self.defines.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        sorted.sort_unstable();
        let mut h = FNV1A_OFFSET_BASIS;
        for (k, v) in sorted {
            h = fnv1a_update(h, k.as_bytes());
            h = fnv1a_update(h, b"=");
            h = fnv1a_update(h, v.as_bytes());
            h = fnv1a_update(h, b";");
        }
        h
    }
}

/// A single ordered pass stage inside a [`GradeChain`].
#[derive(Clone, Debug, PartialEq)]
pub enum GradeStage {
    Primary(PrimaryGrade),
    Cdl(AscCdl),
    Lut3d(LutStage),
    Grain(FilmGrain),
    Blur(PreviewBlur),
    Wipe(WipeComposite),
    Custom(CustomPass),
}

impl GradeStage {
    /// Returns `true` when this stage is a mathematical identity and can be bypassed.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        match self {
            Self::Primary(p) => p.is_identity(),
            Self::Cdl(c) => c.is_identity(),
            Self::Lut3d(l) => l.is_identity(),
            Self::Grain(g) => g.is_identity(),
            Self::Blur(b) => b.is_identity(),
            Self::Wipe(w) => w.is_identity(),
            Self::Custom(c) => c.is_identity(),
        }
    }

    /// Returns `true` when this stage requires a secondary comparison/reference input.
    #[must_use]
    pub fn uses_secondary(&self) -> bool {
        if self.is_identity() {
            return false;
        }
        match self {
            Self::Wipe(_) => true,
            Self::Custom(c) => c.uses_secondary,
            Self::Primary(_)
            | Self::Cdl(_)
            | Self::Lut3d(_)
            | Self::Grain(_)
            | Self::Blur(_) => false,
        }
    }

    /// Number of GPU render passes emitted by this stage (`0` if identity, `2` for separable blur,
    /// `1` otherwise).
    #[must_use]
    pub fn gpu_pass_count(&self) -> usize {
        if self.is_identity() {
            return 0;
        }
        match self {
            Self::Blur(_) => 2,
            _ => 1,
        }
    }
}

/// Deterministic ordered sequence of grading and compositing passes executed in `Rgba16Float`
/// precision without CPU readback.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GradeChain {
    /// Working color space applied when ingesting a decoded [`crate::native_surface::ImportedSurface`].
    pub space: GradingSpace,
    /// Ordered list of grading and compositing stages.
    pub stages: Vec<GradeStage>,
}

impl GradeChain {
    /// Creates an empty (identity) grading chain operating in [`GradingSpace::Linear`].
    #[must_use]
    pub const fn new() -> Self {
        Self { space: GradingSpace::Linear, stages: Vec::new() }
    }

    #[must_use]
    pub const fn with_space(mut self, space: GradingSpace) -> Self {
        self.space = space;
        self
    }

    #[must_use]
    pub fn with_stage(mut self, stage: GradeStage) -> Self {
        self.stages.push(stage);
        self
    }

    #[must_use]
    pub fn with_primary(self, primary: PrimaryGrade) -> Self {
        self.with_stage(GradeStage::Primary(primary))
    }

    #[must_use]
    pub fn with_cdl(self, cdl: AscCdl) -> Self {
        self.with_stage(GradeStage::Cdl(cdl))
    }

    #[must_use]
    pub fn with_lut(self, lut: LutStage) -> Self {
        self.with_stage(GradeStage::Lut3d(lut))
    }

    #[must_use]
    pub fn with_grain(self, grain: FilmGrain) -> Self {
        self.with_stage(GradeStage::Grain(grain))
    }

    #[must_use]
    pub fn with_blur(self, blur: PreviewBlur) -> Self {
        self.with_stage(GradeStage::Blur(blur))
    }

    #[must_use]
    pub fn with_wipe(self, wipe: WipeComposite) -> Self {
        self.with_stage(GradeStage::Wipe(wipe))
    }

    #[must_use]
    pub fn with_custom(self, custom: CustomPass) -> Self {
        self.with_stage(GradeStage::Custom(custom))
    }

    /// Appends a stage to the end of the chain.
    pub fn push(&mut self, stage: GradeStage) {
        self.stages.push(stage);
    }

    /// Returns `true` when every stage in the chain is an identity (or the chain is empty), so
    /// callers and [`super::GradeRunner`] can bypass intermediate grading passes entirely.
    #[must_use]
    pub fn is_identity(&self) -> bool {
        self.stages.iter().all(GradeStage::is_identity)
    }

    /// Iterates over non-identity stages in execution order.
    pub fn active_stages(&self) -> impl Iterator<Item = &GradeStage> {
        self.stages.iter().filter(|s| !s.is_identity())
    }

    /// Total number of non-identity GPU render passes (`Blur` counts as 2).
    #[must_use]
    pub fn total_gpu_passes(&self) -> usize {
        self.stages.iter().map(GradeStage::gpu_pass_count).sum()
    }

    /// Returns `true` when at least one active stage reads the secondary comparison input.
    #[must_use]
    pub fn uses_secondary(&self) -> bool {
        self.stages.iter().any(GradeStage::uses_secondary)
    }
}

#[inline]
pub(crate) fn sanitize_finite(v: f32, default: f32) -> f32 {
    if v.is_finite() { v } else { default }
}

#[inline]
pub(crate) fn sanitize_clamped(v: f32, min: f32, max: f32, default: f32) -> f32 {
    if v.is_finite() { v.clamp(min, max) } else { default }
}

#[inline]
fn near(a: f32, b: f32) -> bool {
    a.is_finite() && (a - b).abs() <= IDENTITY_EPS
}

#[inline]
fn near3(a: [f32; 3], b: [f32; 3]) -> bool {
    near(a[0], b[0]) && near(a[1], b[1]) && near(a[2], b[2])
}