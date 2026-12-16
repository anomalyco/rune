//! Resolved 128-byte device-pixel paint ABI for Rune.
//!
//! Owns [`Instance`], [`Kind`], [`LayerSpec`], [`ClipCurve`], [`Globals`], WGSL-derived [`shader_consts`],
//! fade/clip-radius packing helpers, word offsets, geometry bounds, and point-translation tables
//! with zero runtime, windowing, or GPU dependencies.

// Deny `unsafe_code` at the crate root; every pure submodule carries `#![forbid(unsafe_code)]`.
// The sole `#[allow(unsafe_code)]` in this crate is the field-sum-verified `Pod`/`Zeroable`
// implementation on `Globals` and `Instance` in `instance.rs`.
#![deny(unsafe_code)]

pub mod atlas;
mod bounds;
pub mod dither;
mod f16;
mod homography;
mod instance;
mod layer;
#[doc(hidden)]
pub mod needs_gpu;
mod place;
pub mod shader_consts;
pub mod shader_spec;

pub use atlas::{
    ATLAS_SIZE, AtlasCpuResidency, COVERAGE_LCD_BGR, COVERAGE_LCD_RGB, Fill, FillDriftSource,
    GlyphAtlas, OUTLINE_MIN_ROWS, OUTLINE_WIDTH, OutlineBacking, OutlineSupport, OutlineSurface,
    QueuedFill, ResidentTileEntry, dual_source_state, is_fill_bench_recording, note_dual_source,
    with_dual_source_for_test,
};
pub use bounds::{
    LAYER_AFFINE_PARAM, LayerTransform, affine_bounds, invert_affine_2x3, turned_bounds,
    unturn_point_2x3,
};
pub use dither::{
    DITHER_ZERO_GATE, GRADIENT_ALPHA_DITHER, GRADIENT_RGB_DITHER, SHADOW_ALPHA_DITHER,
    can_skip_dithered_alpha_8bit, dither_alpha, dither_gradient, grain, pcg2d, zero_gate,
};
pub use f16::{f16_bits_to_f32, f32_to_f16_bits};
pub use homography::{
    LAYER_PERSPECTIVE_PARAM, PERSPECTIVE_W_EPS, homography_bounds_f64, homography_jacobian_2x2,
    invert_homography_3x3, mul_homography_3x3, perspective_approx_affine, perspective_bounds,
    translate_homography_3x3, unturn_point_3x3,
};
pub use instance::{
    Globals, INSTANCE_WORDS, Instance, KIND_BACKDROP_BLUR, KIND_DASHED, KIND_EFFECT, KIND_GLYPH,
    KIND_GRADIENT, KIND_IMAGE, KIND_INSET, KIND_LAYER, KIND_LAYER_END, KIND_RADIAL, KIND_RECT,
    KIND_SEGMENT, KIND_SHADOW, KIND_TRIANGLE, Kind, LAYER_FADE_STOPS_PARAM, NO_CLIP, OpacityFields, STOP_FADE_BIAS,
    effect_mark, pack_clip_radii, pack_fade, pack_u64_f32, unpack_clip_radii,
    unpack_fade, unpack_u64_f32, word,
};
pub use layer::{ClipCurve, LayerSpec, MAX_LAYER_BLUR_SIGMA, layer_blur_sigma};
pub use place::Points;
pub use rune_core::{Blend, BlendMode, Color};
pub use shader_spec::{
    ELEMENT_SHADER_PRELUDE_WGSL, MAX_MASK_STOPS, MAX_MOTION_BLUR_RADIUS, MAX_SHADER_TEXTURES,
    MAX_SHADER_UNIFORM_BYTES, MAX_SHADER_UNIFORM_FLOATS, ShaderPending, ShaderSpec, ShaderStatus,
};

#[cfg(test)]
mod dither_tests;
#[cfg(test)]
mod f16_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod shader_consts_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod shader_sources_tests;
