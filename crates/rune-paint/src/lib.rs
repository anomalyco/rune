//! Resolved 128-byte device-pixel paint ABI for Rune.
//!
//! Owns [`Instance`], [`Kind`], [`LayerSpec`], [`ClipCurve`], [`Globals`], WGSL-derived
//! [`shader_consts`], fade/clip-radius packing helpers, word offsets, geometry bounds,
//! point-translation tables, and GPU-free effect/backdrop/subtree PODs with zero runtime,
//! windowing, or GPU dependencies.

// Deny `unsafe_code` at the crate root; every pure submodule carries `#![forbid(unsafe_code)]`.
// The sole `#[allow(unsafe_code)]` sites in this crate are the field-sum-verified `Pod`/`Zeroable`
// implementations on `Globals` and `Instance` in `instance.rs`, `SpatialNode` in `spatial.rs`
// (via `impl_pod_zeroable!`), and `BackdropCompositeUniform` below.
#![deny(unsafe_code)]

pub mod atlas;
pub mod backdrop_math;
mod blend_draw;
mod bounds;
pub mod dither;
pub mod effects_pod;
mod f16;
mod homography;
mod instance;
mod layer;
#[doc(hidden)]
pub mod needs_gpu;
pub mod paint_shader;
mod place;
pub mod render_effect;
pub mod shader_consts;
pub mod shader_spec;
mod spatial;
pub mod subtree_capture;

pub use atlas::{
    ATLAS_SIZE, AtlasCpuResidency, COVERAGE_LCD_BGR, COVERAGE_LCD_RGB, Fill, FillDriftSource,
    GlyphAtlas, OUTLINE_MIN_ROWS, OUTLINE_WIDTH, OutlineBacking, OutlineSupport, OutlineSurface,
    QueuedFill, ResidentTileEntry, dual_source_state, is_fill_bench_recording, note_dual_source,
    with_dual_source_for_test,
};
pub use backdrop_math::{
    BACKDROP_FILTER_PARAM, BackdropCompositeUniform, BackdropFilterDraw, EffectBackdropDraw,
    EffectBackdropInput, EffectBackdropState, GapSummary, LayerStep, MAX_BACKDROP_BLURS,
    MAX_EFFECT_BACKDROP_BATCH, MIPS, Plan, PlannedEffectBackdrop, SIGMAS, SLOT, SLOTS, STEP,
    gap_touches_region, jimenez_down13, level_scissor, levels, plan_effect_backdrop_batches,
    plan_region, rects_overlap, slot_scissor, slot_unclipped_rect_px, summarize_gap,
};
pub use blend_draw::{push_blended_draw, push_blended_draw_in_clip};
pub use bounds::{
    LAYER_AFFINE_PARAM, LayerTransform, affine_bounds, invert_affine_2x3, turned_bounds,
    unturn_point_2x3,
};
pub use dither::{
    DITHER_ZERO_GATE, GRADIENT_ALPHA_DITHER, GRADIENT_RGB_DITHER, LAYER_DITHER_ALPHA_BIT,
    LAYER_DITHER_FULL_BIT, LAYER_DITHER_MASK, LayerDither, SHADOW_ALPHA_DITHER,
    can_skip_dithered_alpha_8bit, dither_alpha, dither_gradient, dither_layer, grain, pcg2d,
    zero_gate,
};
pub use effects_pod::{
    BlurCohortSlot, DropShadowEntry, LAYER_DROP_SHADOW_PARAM, LAYER_MASK_PARAM,
    LAYER_MOTION_BLUR_PARAM, LAYER_SCROLL_FADE_BLUR_PARAM, LayerDropShadowDraw, LayerMaskDraw,
    LayerMotionBlurDraw, LayerScrollFadeBlurDraw, MAX_DROP_SHADOWS, MAX_MOTION_BLUR_TAPS,
    MIN_MOTION_BLUR_PX, MIN_SCROLL_FADE_BLUR_PX, ScrollFadeBlurEdge, ScrollFadeExemptRange,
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
    KIND_SEGMENT, KIND_SHADOW, KIND_TRIANGLE, Kind, LAYER_FADE_STOPS_PARAM, NO_CLIP, OpacityFields,
    STOP_FADE_BIAS, effect_mark, pack_clip_radii, pack_fade, pack_u64_f32, unpack_clip_radii,
    unpack_fade, unpack_u64_f32, word,
};
pub use layer::{ClipCurve, LayerFilter, LayerSpec, MAX_LAYER_BLUR_SIGMA, layer_blur_sigma, layer_mip_level_count};
pub use paint_shader::{
    ColorFilter, ColorFilterStep, GradientInterpolation, GradientKind, GradientStop, LocalMatrix,
    MAX_INLINE_WGSL_BLEND_MODE, MAX_PAINT_SHADER_STOPS, PaintShader, ShaderImage, ShaderSampling,
    TileMode, normalize_gradient_stops, sample_gradient_stops,
};
pub use place::Points;
pub use render_effect::{
    BLUR_DOWNSAMPLE_SIGMA, BLUR_SIGMA_SCALE, BlurKernel, BlurPlan, BlurStyle,
    LAYER_RENDER_EFFECT_PARAM, LayerRenderEffectDraw, MAX_BLUR_DOWNSAMPLE_STEPS,
    MAX_BLUR_KERNEL_RADIUS, MAX_BLUR_KERNEL_TAPS,
    MAX_RENDER_EFFECT_SIGMA, RenderEffect, RenderEffectChain, blur_premul_f32, blur_support_radius,
    plan_blur, radius_to_sigma, sanitize_effect_sigma, sigma_to_radius,
};
pub use rune_core::{Blend, BlendMode, Color};
pub use shader_spec::{
    ELEMENT_SHADER_PRELUDE_WGSL, MAX_MASK_STOPS, MAX_MOTION_BLUR_RADIUS, MAX_SHADER_TEXTURES,
    MAX_SHADER_UNIFORM_BYTES, MAX_SHADER_UNIFORM_FLOATS, ShaderPending, ShaderSpec, ShaderStatus,
};
pub use spatial::{
    MAX_SPATIAL_NODES, SPATIAL_FLAG_EXEMPT_FADE, SPATIAL_FLAG_FRAC_CLIP, SPATIAL_FLAG_FRAC_OFFSET,
    SPATIAL_FLAG_HAS_FADE, SPATIAL_FLAG_HAS_OPACITY, SPATIAL_FLAG_HAS_ROUND_CLIP,
    SPATIAL_PARAMS_MASK, SPATIAL_PARAMS_TAG, SPATIAL_TABLE_BYTES, SpatialNode, pack_kind_spatial,
    unpack_kind_spatial, unpack_spatial_id,
};
pub use subtree_capture::{
    CACHE_TILE_SIZE, ElementShaderDraw, ElementShaderTexture, LAYER_SHADER_PARAM, LCD_MEAN_EPSILON,
    MAX_CACHE_DIM, MAX_CLAMPED_ORIGIN, MAX_TILED_CACHE_DIM, MAX_TILED_COORD, MAX_UNIT_SPAN,
    MAX_VISIBLE_TILES_PER_LAYER, MAX_WRAPPED_COORD, SubtreeCapture, TileGrid, TileKey,
    TilePlacement, UNIT_SPAN_EPS, all_visible_tiles_resident, can_tile_cache_bounds, corner_extent,
    is_promotable_unit_image, is_scissor_clip, is_unit_aligned_image, pack_tile_coord,
    premul_to_straight_rgba, straight_alpha, tiled_cache_resident,
};
#[doc(hidden)]
pub use subtree_capture::{
    CaptureTile, MAX_CAPTURE_TILES, MAX_SUBTREE_CAPTURE_BYTES, TILE_GRID_HAS_TEST_FIELDS,
    blit_capture_tile, checked_capture_bytes, plan_capture_tiles, try_alloc_capture_rgba,
};

const _: () = {
    const fn assert_pod<T: bytemuck::Pod>() {}
    assert_pod::<[f32; 4]>();
    const fn _check_fields(v: &BackdropCompositeUniform) {
        let BackdropCompositeUniform {
            place,
            r_row,
            g_row,
            b_row,
            a_row,
            bias,
        } = v;
        let _: &[f32; 4] = place;
        let _: &[f32; 4] = r_row;
        let _: &[f32; 4] = g_row;
        let _: &[f32; 4] = b_row;
        let _: &[f32; 4] = a_row;
        let _: &[f32; 4] = bias;
    }
    let _ = _check_fields;
    assert!(
        core::mem::size_of::<BackdropCompositeUniform>() == 6 * core::mem::size_of::<[f32; 4]>()
    );
};
// SAFETY: `BackdropCompositeUniform` is `#[repr(C)]`, every field is exhaustively matched as
// `[f32; 4]` (`bytemuck::Pod` / `Zeroable`), and `size_of` equals `6 * size_of::<[f32; 4]>()`,
// so there are zero implicit padding bytes.
#[allow(unsafe_code)]
unsafe impl bytemuck::Zeroable for BackdropCompositeUniform {}
// SAFETY: Every bit pattern is valid for `[f32; 4]` and zero padding bytes exist.
#[allow(unsafe_code)]
unsafe impl bytemuck::Pod for BackdropCompositeUniform {}

#[cfg(test)]
mod backdrop_math_tests;
#[cfg(test)]
mod dither_tests;
#[cfg(test)]
mod f16_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod shader_consts_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod shader_sources_tests;
