//! Ordered `Rgba16Float` GPU video grading and compositing pass chain.
//!
//! Runs Primary color correction (lift/gamma/gain/exposure/contrast/saturation/temperature/tint),
//! ASC CDL v1.2, 3D LUTs (`.cube` with trilinear or tetrahedral interpolation), deterministic
//! film grain, separable 2-pass Gaussian preview blur, A/B wipe/split/blend/difference
//! compositing, and custom WGSL passes directly over decoded video surfaces without CPU readback.
//!
//! Intermediate ping-pong targets default to `Rgba16Float` (avoiding 8-bit banding and preserving
//! extended-range HDR highlights) with bounded byte-budget pooling, automatic fallback to
//! `Rgba8Unorm` on constrained backends, uniform-invariant `(shader_hash, variant_hash, format)`
//! pipeline caching, and a pure-Rust CPU reference evaluator for deterministic parity testing.

#![forbid(unsafe_code)]

pub mod config;
pub mod cpu;
mod dxbc_archive;
pub mod lut;
pub mod params;
pub mod pool;
pub mod runner;
pub mod shader;
mod spv_archive;
mod uniforms;

#[cfg(test)]
mod cpu_tests;
#[cfg(test)]
mod dxbc_archive_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod gpu_tests;
#[cfg(test)]
mod lut_tests;
#[cfg(test)]
mod pool_tests;
#[cfg(test)]
mod spv_archive_tests;

pub use config::{DEFAULT_MAX_CACHED_LUTS, GradeConfig, GradeError, choose_intermediate_format};
pub use cpu::{
    RgbaImageF32, eval_blur_separable, eval_cdl, eval_grain_pixel, eval_lut, eval_primary,
    eval_wipe_pixel, evaluate_chain,
};
pub use lut::{
    Lut3d, LutError, LutInterpolation, MAX_CUBE_BYTES, MAX_LUT_SIZE, MIN_LUT_SIZE,
};
pub use params::{
    AscCdl, CustomPass, DEFAULT_CONTRAST_PIVOT, FilmGrain, GradeChain, GradeStage, GradingSpace,
    LutStage, MAX_BLUR_RADIUS, MAX_TEMPORAL_HISTORY, PreviewBlur, PrimaryGrade, WipeComposite,
    WipeMode,
};
pub use pool::{
    DEFAULT_MAX_IDLE_FRAMES, DEFAULT_TARGET_POOL_BUDGET, TargetPool, TargetPoolStats,
    target_byte_size,
};
pub use runner::{GradeInput, GradeOutput, GradePassReport, GradeRunner, GradeTemporalInput};
pub use shader::{BuiltInPass, DEFAULT_MAX_PIPELINES, PipelineCacheStats, PipelineKey};