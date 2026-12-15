//! Error types and runtime configuration for the GPU grading and compositing pass chain.

use super::pool::DEFAULT_TARGET_POOL_BUDGET;
use super::shader::DEFAULT_MAX_PIPELINES;
use std::fmt;

/// Default maximum number of 3D LUT GPU textures kept resident in [`super::GradeRunner`].
pub const DEFAULT_MAX_CACHED_LUTS: usize = 16;

/// Errors returned by CPU or GPU grading execution.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GradeError {
    /// Target or input dimensions had zero width or zero height.
    ZeroDimensions,
    /// A stage (such as [`super::WipeComposite`]) requires a secondary input that was not provided.
    MissingSecondaryInput,
    /// Secondary or buffer dimensions did not match expected dimensions.
    DimensionMismatch { expected: [u32; 2], actual: [u32; 2] },
    /// Required intermediate targets for a frame exceed [`super::TargetPool::budget_bytes`].
    PoolBudgetExceeded { required: u64, budget: u64 },
    /// A [`super::CustomPass`] had invalid WGSL define syntax.
    InvalidCustomShader(String),
    /// A stage cannot run in the pure-Rust CPU evaluator.
    UnsupportedOnCpu(&'static str),
    /// Importing a [`crate::native_surface::NativeSurface`] or binding an external texture failed.
    ExternalTextureFailed(String),
}

impl fmt::Display for GradeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ZeroDimensions => write!(f, "grading dimensions must be non-zero"),
            Self::MissingSecondaryInput => {
                write!(f, "grading chain requires a secondary comparison input")
            }
            Self::DimensionMismatch { expected, actual } => write!(
                f,
                "dimension mismatch: expected {}x{}, got {}x{}",
                expected[0], expected[1], actual[0], actual[1]
            ),
            Self::PoolBudgetExceeded { required, budget } => write!(
                f,
                "intermediate target pool budget exceeded (need {required} bytes, budget {budget})"
            ),
            Self::InvalidCustomShader(msg) => write!(f, "invalid custom grading shader: {msg}"),
            Self::UnsupportedOnCpu(what) => write!(f, "{what} is unsupported on CPU evaluator"),
            Self::ExternalTextureFailed(msg) => write!(f, "surface import failed: {msg}"),
        }
    }
}

impl std::error::Error for GradeError {}

/// Runtime configuration for [`super::GradeRunner`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GradeConfig {
    /// Texture format used for ping-pong intermediate render targets (`Rgba16Float` by default,
    /// or `Rgba8Unorm` on downlevel devices lacking filterable half-float render targets).
    pub intermediate_format: rune_gpu::TextureFormat,
    /// Texture format used when uploading 3D LUTs (`Rgba16Float` by default, or `Rgba8Unorm`
    /// fallback).
    pub lut_format: rune_gpu::TextureFormat,
    /// Byte budget for pooled intermediate render targets.
    pub pool_budget_bytes: u64,
    /// Maximum compiled pipelines retained in the LRU cache.
    pub max_cached_pipelines: usize,
    /// Maximum uploaded 3D LUT textures retained in the LRU cache.
    pub max_cached_luts: usize,
}

impl Default for GradeConfig {
    fn default() -> Self {
        Self {
            intermediate_format: rune_gpu::TextureFormat::Rgba16Float,
            lut_format: rune_gpu::TextureFormat::Rgba16Float,
            pool_budget_bytes: DEFAULT_TARGET_POOL_BUDGET,
            max_cached_pipelines: DEFAULT_MAX_PIPELINES,
            max_cached_luts: DEFAULT_MAX_CACHED_LUTS,
        }
    }
}

impl GradeConfig {
    /// Selects `Rgba16Float` when `adapter` supports filterable half-float render attachments,
    /// falling back cleanly to `Rgba8Unorm` on constrained/downlevel backends.
    #[must_use]
    pub fn for_adapter(adapter: &rune_gpu::Adapter) -> Self {
        let format = choose_intermediate_format(adapter);
        Self { intermediate_format: format, lut_format: format, ..Self::default() }
    }

    #[must_use]
    pub const fn with_intermediate_format(mut self, format: rune_gpu::TextureFormat) -> Self {
        self.intermediate_format = format;
        self
    }

    #[must_use]
    pub const fn with_lut_format(mut self, format: rune_gpu::TextureFormat) -> Self {
        self.lut_format = format;
        self
    }

    #[must_use]
    pub const fn with_pool_budget_bytes(mut self, bytes: u64) -> Self {
        self.pool_budget_bytes = bytes;
        self
    }

    #[must_use]
    pub const fn with_max_cached_pipelines(mut self, max: usize) -> Self {
        self.max_cached_pipelines = max;
        self
    }

    #[must_use]
    pub const fn with_max_cached_luts(mut self, max: usize) -> Self {
        self.max_cached_luts = max;
        self
    }
}

/// Inspects `adapter` and returns `Rgba16Float` when filterable + renderable, else `Rgba8Unorm`.
#[must_use]
pub fn choose_intermediate_format(adapter: &rune_gpu::Adapter) -> rune_gpu::TextureFormat {
    let ff = adapter.get_texture_format_features(rune_gpu::TextureFormat::Rgba16Float);
    let required_usages =
        rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::TEXTURE_BINDING;
    if ff.allowed_usages.contains(required_usages)
        && ff.flags.contains(rune_gpu::TextureFormatFeatureFlags::FILTERABLE)
    {
        rune_gpu::TextureFormat::Rgba16Float
    } else {
        rune_gpu::TextureFormat::Rgba8Unorm
    }
}