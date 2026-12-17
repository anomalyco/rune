//! Lazy GPU composite pipeline for directional and affine shutter motion-blurred isolated layers
//! (`El::motion_blur`, `El::live_motion_blur`, `El::live_motion_blur_affine`).
//!
//! Runs directly on the layer's composite quad without touching `shader.wgsl` (so precompiled
//! Metal `.metallib` and DX12 `.dxbc` uber blobs remain fresh) and without allocating an extra
//! scratch texture or render pass. The subtree renders sharp into its tightly bounded layer
//! target; composition expands the quad by the clamped smear reach and integrates premultiplied
//! RGBA along each pixel's affine velocity field `v(p) = linear · (p - pivot) + offset`.

pub(crate) mod gpu;
mod wgsl;

use std::mem::{offset_of, size_of};

use rune_core::BlendMode;

pub use gpu::bind_entries;
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
pub use gpu::motion_blur_abi_hash;
pub(crate) use gpu::compile_wgsl_now;
pub use wgsl::{WGSL, source};

pub use rune_paint::MAX_MOTION_BLUR_RADIUS;
pub use rune_paint::effects_pod::{
    LAYER_MOTION_BLUR_PARAM, LayerMotionBlurDraw, MAX_MOTION_BLUR_TAPS, MIN_MOTION_BLUR_PX,
};

/// GPU uniform block matching `MotionBlurUniforms` in [`WGSL`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MotionBlurUniforms {
    /// `[pivot_x, pivot_y, offset_x, offset_y]` in device pixels.
    pub pivot_offset: [f32; 4],
    /// Row-major 2×2 affine velocity linear term `[a, b, c, d]` (dimensionless over shutter).
    pub linear: [f32; 4],
    /// `[reach_x, reach_y, max_radius, smooth_shutter (0.0 or 1.0)]`.
    pub bounds_meta: [f32; 4],
}

impl MotionBlurUniforms {
    /// Packs `draw` into its 48-byte GPU uniform block.
    pub fn from_draw(draw: &LayerMotionBlurDraw) -> Self {
        Self {
            pivot_offset: [draw.pivot[0], draw.pivot[1], draw.offset[0], draw.offset[1]],
            linear: draw.linear,
            bounds_meta: [
                draw.reach_px[0],
                draw.reach_px[1],
                draw.max_radius,
                if draw.smooth_shutter { 1.0 } else { 0.0 },
            ],
        }
    }
}

const _: () = {
    assert!(size_of::<MotionBlurUniforms>() == 48);
    assert!(offset_of!(MotionBlurUniforms, pivot_offset) == 0);
    assert!(offset_of!(MotionBlurUniforms, linear) == 16);
    assert!(offset_of!(MotionBlurUniforms, bounds_meta) == 32);
};
crate::pod::impl_pod_zeroable!(MotionBlurUniforms { pivot_offset: [f32; 4], linear: [f32; 4], bounds_meta: [f32; 4] });

/// Lazily compiled per-`(format, blend)` composite pipelines and dynamic-offset uniform slab for
/// shutter motion-blurred layers.
pub struct MotionBlurPipelines {
    uber_key: Option<crate::pipelines::cache::UberKey>,
    layout: rune_gpu::PipelineLayout,
    mb_layout: rune_gpu::BindGroupLayout,
    shader: Option<crate::dxbc::Shaders>,
    #[cfg(target_os = "windows")]
    shaders_precompiled: bool,
    #[cfg(all(target_os = "windows", any(test, feature = "test-hooks")))]
    last_built_precompiled: bool,
    entries: Vec<(rune_gpu::TextureFormat, BlendMode, rune_gpu::RenderPipeline)>,
    stride: u32,
    capacity: usize,
    uniforms: rune_staging::OwnedBuffer,
    pub bind_group: rune_gpu::BindGroup,
}
