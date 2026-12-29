//! Declarative, ordered GPU video grading and compositing pass-chain specification.

use super::lut::{FNV1A_OFFSET_BASIS, Lut3d, LutInterpolation, fnv1a_update};
use std::sync::Arc;

/// Maximum separable Gaussian preview blur sigma in pixels.
pub const MAX_BLUR_RADIUS: f32 = 32.0;

/// Default middle-grey contrast pivot in linear light (`18%` reflectance).
pub const DEFAULT_CONTRAST_PIVOT: f32 = 0.18;

/// Maximum number of previous decoded frames retained for a temporal [`CustomPass`].
pub const MAX_TEMPORAL_HISTORY: u8 = 2;

const IDENTITY_EPS: f32 = 1e-6;

/// Generates `#[must_use]` by-value `const` builder setters that each assign one field.
macro_rules! setters {
    ($($name:ident => $field:ident: $ty:ty),* $(,)?) => {$(
        #[must_use]
        pub const fn $name(mut self, $field: $ty) -> Self {
            self.$field = $field;
            self
        }
    )*};
}

/// Generates `#[must_use]` [`GradeChain`] builders that each append one [`GradeStage`] variant.
macro_rules! stage_builders {
    ($($name:ident($arg:ident: $ty:ty) => $variant:ident),* $(,)?) => {$(
        #[must_use]
        pub fn $name(self, $arg: $ty) -> Self {
            self.with_stage(GradeStage::$variant($arg))
        }
    )*};
}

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

    setters! {
        with_lift => lift: [f32; 3],
        with_gamma => gamma: [f32; 3],
        with_gain => gain: [f32; 3],
        with_exposure => exposure: f32,
        with_contrast => contrast: f32,
        with_pivot => pivot: f32,
        with_saturation => saturation: f32,
        with_temperature => temperature: f32,
        with_tint => tint: f32,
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
        Self {
            slope: [1.0; 3],
            offset: [0.0; 3],
            power: [1.0; 3],
            saturation: 1.0,
        }
    }

    setters! {
        with_slope => slope: [f32; 3],
        with_offset => offset: [f32; 3],
        with_power => power: [f32; 3],
        with_saturation => saturation: f32,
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
        Self {
            lut,
            intensity: 1.0,
            interpolation: LutInterpolation::Tetrahedral,
        }
    }

    setters! {
        with_intensity => intensity: f32,
        with_interpolation => interpolation: LutInterpolation,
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
        Self {
            amount: 0.0,
            size: 1.0,
            roughness: 0.5,
            seed: 0,
            monochrome: true,
        }
    }

    #[must_use]
    pub const fn new(amount: f32, seed: u32) -> Self {
        Self {
            amount,
            size: 1.0,
            roughness: 0.5,
            seed,
            monochrome: true,
        }
    }

    setters! {
        with_size => size: f32,
        with_roughness => roughness: f32,
        with_seed => seed: u32,
        with_monochrome => monochrome: bool,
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
        Self {
            mode: WipeMode::Horizontal,
            ..Self::vertical(position)
        }
    }

    /// Creates a diagonal A/B wipe passing through `(position, 0.5)` at `angle_rad`.
    #[must_use]
    pub const fn diagonal(position: f32, angle_rad: f32) -> Self {
        Self {
            mode: WipeMode::Diagonal { angle_rad },
            ..Self::vertical(position)
        }
    }

    /// Creates an opacity blend `mix(A, B, factor)`.
    #[must_use]
    pub const fn blend(factor: f32) -> Self {
        Self {
            mode: WipeMode::Blend,
            ..Self::vertical(factor)
        }
    }

    /// Creates an amplified difference view `abs(A - B) * gain`.
    #[must_use]
    pub const fn difference(gain: f32) -> Self {
        Self {
            mode: WipeMode::Difference,
            difference_gain: gain,
            ..Self::vertical(0.5)
        }
    }

    #[must_use]
    pub const fn with_divider(mut self, width: f32, color: [f32; 4]) -> Self {
        self.divider_width = width;
        self.divider_color = color;
        self
    }

    setters! {
        with_feather => feather: f32,
        with_swap_ab => swap_ab: bool,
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
///
/// Spatial passes (sharpening, denoise, upscaling) may also call these built-in WGSL helpers:
/// - `grade_sample(uv: vec2<f32>) -> vec4<f32>` — bilinear, clamp-to-edge sample of the primary input.
/// - `grade_sample_secondary(uv: vec2<f32>) -> vec4<f32>` — bilinear sample of the secondary input.
/// - `grade_source_size() -> vec2<f32>` — pixel dimensions of the primary input texture.
/// - `grade_texel_size() -> vec2<f32>` — `1.0 / grade_source_size()` for neighbor offsets.
/// - `grade_output_size() -> vec2<f32>` — pixel dimensions of this pass's render target (may
///   differ from `grade_source_size()` when upscaling or downscaling).
///
/// Temporal passes ([`Self::with_history_frames`] `1` or `2`) additionally receive a dedicated
/// temporal bind-group layout exposing previous ingested decoded frames (in the chain's
/// [`GradingSpace`], at native decoded resolution before grading/upscaling) and timing helpers:
/// - `grade_sample_prev(uv: vec2<f32>) -> vec4<f32>` — previous frame (`t - 1`), or current input
///   when `grade_history_count() == 0`.
/// - `grade_sample_prev2(uv: vec2<f32>) -> vec4<f32>` — frame `t - 2`, falling back to `t - 1`
///   (or current input) when fewer than 2 previous frames are available.
/// - `grade_history_count() -> u32` — valid previous frames available (`0..=history_frames`).
/// - `grade_frame_index() -> u32` — decoded frame counter since start or the last history flush.
/// - `grade_pts() -> f32` — current frame presentation timestamp in seconds.
/// - `grade_prev_pts() -> f32` — previous frame timestamp in seconds (`grade_pts()` when empty).
/// - `grade_frame_duration() -> f32` — nominal or observed frame duration in seconds.
/// - `grade_phase() -> f32` — interpolation phase in `[0.0, 1.0]` across `prev -> curr`.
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
    /// Number of previous ingested decoded frames requested (`0` default = zero-cost single-frame
    /// path; values above [`MAX_TEMPORAL_HISTORY`] clamp to `2`).
    pub history_frames: u8,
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
            history_frames: 0,
        }
    }

    #[must_use]
    pub fn with_define(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.defines.push((name.into(), value.into()));
        self
    }

    /// Requests `frames` previous ingested decoded frames (`0..=MAX_TEMPORAL_HISTORY`, clamped).
    #[must_use]
    pub const fn with_history_frames(mut self, frames: u8) -> Self {
        self.history_frames = if frames > MAX_TEMPORAL_HISTORY { MAX_TEMPORAL_HISTORY } else { frames };
        self
    }

    setters! {
        with_params => params: [[f32; 4]; 4],
        with_enabled => enabled: bool,
        with_uses_secondary => uses_secondary: bool,
    }

    #[must_use]
    pub const fn is_identity(&self) -> bool {
        !self.enabled
    }

    /// Returns `true` when this pass requests at least one previous frame.
    #[must_use]
    pub const fn is_temporal(&self) -> bool {
        self.history_frames > 0
    }

    #[must_use]
    pub(crate) const fn clamped_history_frames(&self) -> u8 {
        if self.history_frames > MAX_TEMPORAL_HISTORY {
            MAX_TEMPORAL_HISTORY
        } else {
            self.history_frames
        }
    }

    /// Deterministic 64-bit hash of the custom WGSL source text.
    #[must_use]
    pub fn shader_hash(&self) -> u64 {
        fnv1a_update(FNV1A_OFFSET_BASIS, self.wgsl.as_bytes())
    }

    /// Deterministic 64-bit hash of sorted compile-time defines and temporal depth (independent of
    /// insertion order and independent of runtime [`Self::params`]).
    #[must_use]
    pub fn variant_hash(&self) -> u64 {
        const INLINE_DEFINE_CAP: usize = 8;
        let base = match self.defines.as_slice() {
            [] => FNV1A_OFFSET_BASIS,
            [(k, v)] => hash_define(FNV1A_OFFSET_BASIS, k, v),
            defines if defines.len() <= INLINE_DEFINE_CAP => {
                let mut stack: [(&str, &str); INLINE_DEFINE_CAP] = [("", ""); INLINE_DEFINE_CAP];
                for (slot, (k, v)) in stack.iter_mut().zip(defines) {
                    *slot = (k.as_str(), v.as_str());
                }
                let slice = &mut stack[..defines.len()];
                rune_core::sort::small_sort_unstable_by(slice, |a, b| a < b);
                hash_defines(slice)
            }
            defines => {
                let mut sorted: Vec<(&str, &str)> =
                    defines.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
                rune_core::sort::small_sort_unstable_by(&mut sorted, |a, b| a < b);
                hash_defines(&sorted)
            }
        };
        let depth = self.clamped_history_frames();
        if depth == 0 {
            base
        } else {
            fnv1a_update(base, &[0, b't', depth])
        }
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
            Self::Primary(_) | Self::Cdl(_) | Self::Lut3d(_) | Self::Grain(_) | Self::Blur(_) => {
                false
            }
        }
    }

    /// Number of previous ingested decoded frames requested by this stage (`0..=2`, `0` when
    /// identity or non-temporal).
    #[must_use]
    pub fn history_frames(&self) -> u8 {
        match self {
            Self::Custom(c) if !c.is_identity() => c.clamped_history_frames(),
            _ => 0,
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
        Self {
            space: GradingSpace::Linear,
            stages: Vec::new(),
        }
    }

    setters! {
        with_space => space: GradingSpace,
    }

    #[must_use]
    pub fn with_stage(mut self, stage: GradeStage) -> Self {
        self.stages.push(stage);
        self
    }

    stage_builders! {
        with_primary(primary: PrimaryGrade) => Primary,
        with_cdl(cdl: AscCdl) => Cdl,
        with_lut(lut: LutStage) => Lut3d,
        with_grain(grain: FilmGrain) => Grain,
        with_blur(blur: PreviewBlur) => Blur,
        with_wipe(wipe: WipeComposite) => Wipe,
        with_custom(custom: CustomPass) => Custom,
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

    /// Maximum previous-frame history depth (`0..=MAX_TEMPORAL_HISTORY`) requested by any active
    /// stage in this chain.
    #[must_use]
    pub fn history_frames(&self) -> u8 {
        self.stages.iter().map(GradeStage::history_frames).max().unwrap_or(0)
    }

    /// Returns `true` when at least one active stage requests previous-frame history.
    #[must_use]
    pub fn is_temporal(&self) -> bool {
        self.history_frames() > 0
    }
}

#[inline]
fn hash_define(h: u64, k: &str, v: &str) -> u64 {
    let h = fnv1a_update(h, k.as_bytes());
    let h = fnv1a_update(h, b"=");
    let h = fnv1a_update(h, v.as_bytes());
    fnv1a_update(h, b";")
}

#[inline]
fn hash_defines(pairs: &[(&str, &str)]) -> u64 {
    pairs.iter().fold(FNV1A_OFFSET_BASIS, |h, &(k, v)| hash_define(h, k, v))
}

#[inline]
pub(crate) fn sanitize_finite(v: f32, default: f32) -> f32 {
    if v.is_finite() { v } else { default }
}

#[inline]
pub(crate) fn sanitize_clamped(v: f32, min: f32, max: f32, default: f32) -> f32 {
    if v.is_finite() {
        v.clamp(min, max)
    } else {
        default
    }
}

#[inline]
fn near(a: f32, b: f32) -> bool {
    a.is_finite() && (a - b).abs() <= IDENTITY_EPS
}

#[inline]
fn near3(a: [f32; 3], b: [f32; 3]) -> bool {
    near(a[0], b[0]) && near(a[1], b[1]) && near(a[2], b[2])
}
