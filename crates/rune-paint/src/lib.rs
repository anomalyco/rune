//! Resolved 128-byte device-pixel paint ABI for Rune.
//!
//! Owns [`Instance`], [`Kind`], [`LayerSpec`], [`ClipCurve`], [`Globals`], WGSL-derived [`shader_consts`],
//! fade/clip-radius packing helpers, word offsets, geometry bounds, and point-translation tables
//! with zero runtime, windowing, or GPU dependencies.

#![forbid(unsafe_code)]

mod bounds;
mod homography;
mod instance;
mod layer;
mod place;

/// Constants and ABI parameters parsed directly from `crates/rune/src/shaders/*.wgsl` by
/// `build.rs`.
#[allow(
    clippy::excessive_precision,
    reason = "the generated constants keep the digits the WGSL source wrote"
)]
pub mod shader_consts {
    include!(concat!(env!("OUT_DIR"), "/shader_consts.rs"));
}

pub use bounds::LAYER_AFFINE_PARAM;
pub use bounds::LayerTransform;
pub use bounds::affine_bounds;
pub use bounds::invert_affine_2x3;
pub use bounds::turned_bounds;
pub use bounds::unturn_point_2x3;
pub use homography::LAYER_PERSPECTIVE_PARAM;
pub use homography::PERSPECTIVE_W_EPS;
pub use homography::homography_bounds_f64;
pub use homography::homography_jacobian_2x2;
pub use homography::invert_homography_3x3;
pub use homography::mul_homography_3x3;
pub use homography::perspective_approx_affine;
pub use homography::perspective_bounds;
pub use homography::translate_homography_3x3;
pub use homography::unturn_point_3x3;
pub use instance::Globals;
pub use instance::INSTANCE_WORDS;
pub use instance::Instance;
pub use instance::KIND_BACKDROP_BLUR;
pub use instance::KIND_DASHED;
pub use instance::KIND_EFFECT;
pub use instance::KIND_GLYPH;
pub use instance::KIND_GRADIENT;
pub use instance::KIND_IMAGE;
pub use instance::KIND_INSET;
pub use instance::KIND_LAYER;
pub use instance::KIND_LAYER_END;
pub use instance::KIND_RADIAL;
pub use instance::KIND_RECT;
pub use instance::KIND_SEGMENT;
pub use instance::KIND_SHADOW;
pub use instance::KIND_TRIANGLE;
pub use instance::Kind;
pub use instance::NO_CLIP;
pub use instance::OpacityFields;
pub use instance::STOP_FADE_BIAS;
pub use instance::effect_mark;
pub use instance::f16_bits_to_f32;
pub use instance::pack_clip_radii;
pub use instance::pack_fade;
pub use instance::pack_u64_f32;
pub use instance::unpack_clip_radii;
pub use instance::unpack_fade;
pub use instance::unpack_u64_f32;
pub use instance::word;
pub use layer::ClipCurve;
pub use layer::LayerSpec;
pub use layer::MAX_LAYER_BLUR_SIGMA;
pub use layer::layer_blur_sigma;
pub use place::Points;
pub use rune_core::Blend;
pub use rune_core::BlendMode;
pub use rune_core::Color;
