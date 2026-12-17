//! Constants and ABI parameters derived from `shaders/*.wgsl`.
//!
//! Checked in directly so clean builds compile zero WGSL parser code; `shader_consts_tests`
//! parses `shaders/*.wgsl` and enforces byte-for-byte parity in `cargo test -p rune-paint --lib`.

#![forbid(unsafe_code)]
#![allow(
    clippy::excessive_precision,
    reason = "the checked-in constants keep the digits the WGSL source wrote"
)]

pub const CONTINUOUS_K: f32 = 1.52866483_f32;
pub const CONTINUOUS_PI: f32 = core::f32::consts::PI;
pub const CONTINUOUS_POLY: [f32; 4] = [1.14602295_f32, -0.37573161_f32, 0.30796609_f32, -0.07724354_f32];
pub const CLIP_RADII_MIXED_TAG: u32 = 0x60000000;
pub const CLIP_RADII_COARSE_BIT: u32 = 0x10000000;
pub const CLIP_RADII_CONTINUOUS_BIT: u32 = 0x80000000;
pub const CLIP_RADII_FINE_STEP: f32 = 0.5_f32;
pub const CLIP_RADII_COARSE_STEP: f32 = 2.0_f32;
pub const CLIP_RADII_LANE_MASK: u32 = 0x7f;
pub const CLIP_RADII_LANE_BITS: u32 = 7;
pub const SHADOW_INSIDE: f32 = 0.99863125_f32;
pub const PINNED_KIND: f32 = -1.0_f32;
pub const PINNED_KIND_OFF_DECL: &str = "const PINNED_KIND: f32 = -1.0;";
pub const FS_ENTRY_DECL: &str = "@fragment\nfn fs(i: Out) -> @location(0) vec4<f32> {";
pub const ATTR_RECT_LOC: u32 = 0;
pub const ATTR_RADII_LOC: u32 = 1;
pub const ATTR_FILL_LOC: u32 = 2;
pub const ATTR_BORDER_LOC: u32 = 3;
pub const ATTR_PARAMS_LOC: u32 = 4;
pub const ATTR_UV_LOC: u32 = 5;
pub const ATTR_CLIP_LOC: u32 = 6;
pub const ATTR_FADE_LOC: u32 = 7;
pub const UBER_ATTR_COUNT: usize = 8;
pub const KIND_RECT_U8: u8 = 0;
pub const KIND_SHADOW_U8: u8 = 1;
pub const KIND_GLYPH_U8: u8 = 2;
pub const KIND_INSET_U8: u8 = 3;
pub const KIND_GRADIENT_U8: u8 = 4;
pub const KIND_SEGMENT_U8: u8 = 5;
pub const KIND_TRIANGLE_U8: u8 = 6;
pub const KIND_IMAGE_U8: u8 = 7;
pub const KIND_LAYER_U8: u8 = 8;
pub const KIND_LAYER_END_U8: u8 = 9;
pub const KIND_DASHED_U8: u8 = 10;
pub const KIND_RADIAL_U8: u8 = 11;
pub const UBER_MAX_KIND_THRESHOLD: f32 = 11.5_f32;
pub const GROW_RECT_PAD: f32 = 1.0_f32;
pub const GROW_RECT_SOFT: f32 = 2.0_f32;
pub const GROW_SHADOW_SIGMA: f32 = 3.0_f32;
pub const GROW_SHADOW_PAD: f32 = 1.0_f32;
pub const GROW_GLYPH: f32 = 0.0_f32;
pub const GROW_FLAT: f32 = 1.0_f32;
pub const ERF_POLY: [f32; 3] = [0.278393_f32, 0.230389_f32, 0.078108_f32];
pub const SHADOW_INSIDE_SIGMA: f32 = 6.0_f32;
pub const SHADOW_WINDOW_SIGMA: f32 = 3.0_f32;
pub const SHADOW_SAMPLES: usize = 4;
pub const SHADOW_MIN_SIGMA: f32 = 0.01_f32;
pub const SEGMENT_MIN_LEN: f32 = 1e-4_f32;
pub const EDGE_EPSILON: f32 = 1e-6_f32;
pub const TRIANGLE_AA_AB: u32 = 1;
pub const TRIANGLE_AA_BC: u32 = 2;
pub const TRIANGLE_AA_CA: u32 = 4;
pub const QUARTER_TURN: f32 = 1.5707964_f32;
pub const DASH_MIN_TOTAL: f32 = 0.001_f32;
pub const SOFT_MIN: f32 = 0.5_f32;
pub const OPACITY_EPSILON: f32 = 1e-6_f32;
pub const OPAQUE_HIDE_THRESHOLD: f32 = 0.999_f32;
pub const LAYER_ADDITIVE_PARAM: f32 = 1.0_f32;
pub const INSET_SHARP_SIGMA: f32 = 0.3_f32;
pub const RADIAL_OPEN_THRESHOLD: f32 = 1.5_f32;
pub const RADIAL_OPEN_OFFSET: f32 = 2.0_f32;
pub const RADIAL_STOP_EPSILON: f32 = 1e-6_f32;
pub const FLAG_ON_THRESHOLD: f32 = 0.5_f32;
pub const IMAGE_FLAG_PREMULTIPLIED: u32 = 1;
pub const IMAGE_FLAG_TINT: u32 = 2;
pub const IMAGE_FLAG_NEAREST: u32 = 4;
pub const IMAGE_FLAG_DISPLAY_P3: u32 = 8;
pub const IMAGE_FLAG_LINEAR: u32 = 16;
pub const IMAGE_FLAG_BT2020: u32 = 32;
pub const IMAGE_FLAG_INVERT: u32 = 64;
pub const IMAGE_FLAG_OPAQUE: u32 = 128;
pub const IMAGE_WRAP_EXTEND: u32 = 2;
pub const IMAGE_WRAP_REPEAT: u32 = 3;
pub const IMAGE_WRAP_MIRROR: u32 = 4;
pub const OUTLINE_HINT_REACH: f32 = 1.5_f32;
pub const OUTLINE_SUBPIXEL: bool = false;
pub const OUTLINE_SUBPIXEL_OFF_DECL: &str = "const OUTLINE_SUBPIXEL: bool = false;";
pub const OUTLINE_TEX_WIDTH: u32 = 1024;
pub const OUTLINE_MODE_SLUG: u32 = 1;
pub const OUTLINE_MODE_RGB: u32 = 2;
pub const OUTLINE_MODE_BGR: u32 = 4;
pub const OUTLINE_MODE_SUBPIXEL_MASK: u32 = 3;
pub const OUTLINE_SUBPIXEL_STRIDE: f32 = 3.0_f32;
pub const LAYER_BLUR_TAPS: usize = 128;
pub const LAYER_BLUR_OVERRIDE_MODE: &str = "MODE";
pub const LAYER_BLUR_OVERRIDE_ADDITIVE: &str = "ADDITIVE";
pub const LAYER_BLUR_MODE_BLUR: u32 = 0;
pub const LAYER_BLUR_MODE_PREFILTER: u32 = 2;
pub const LAYER_BLUR_MODE_RECONSTRUCT: u32 = 3;
pub const BACKDROP_DOWN_INNER_WEIGHT: f32 = 0.125_f32;
pub const BACKDROP_DOWN_OUTER_WEIGHT: f32 = 0.03125_f32;
pub const BACKDROP_UP_CENTER_WEIGHT: f32 = 4.0_f32;
pub const BACKDROP_UP_AXIAL_WEIGHT: f32 = 2.0_f32;
pub const BACKDROP_UP_DIVISOR: f32 = 16.0_f32;
pub const BACKDROP_COMPOSITE_GROW: f32 = 1.0_f32;
