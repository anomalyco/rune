//! Rune's instanced `wgpu` renderer facade, host GPU device/loss policy, CPU-first painter, and
//! background warm/prewarm orchestration.
//!
//! Window-free GPU drawing, offscreen layer composition, partial-damage tracking, shader/pipeline
//! caches, and residency accounting live in [`rune_render`]; this module wraps
//! [`rune_render::RendererCore`] with Rune's optional [`gpu_loss::GpuHost`] attachment and
//! `Runtime`-facing offscreen/subtree-capture entry points.

use crate::pixels::ImageAtlas;
use crate::text::Atlas;

mod device;
mod facade;
mod gpu_loss;
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) use gpu_loss::DIAGNOSTIC_TEST_LOCK;
pub(crate) mod loss_latch;
mod offscreen;
#[cfg(target_os = "macos")]
mod prewarm;
#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
#[path = "render/warm.rs"]
mod prewarm;
#[cfg(target_arch = "wasm32")]
mod prewarm {
    pub(super) fn start() {}
    pub(super) fn discard() {}
}
mod surface_setup;
#[cfg(any(target_os = "linux", all(test, not(target_arch = "wasm32"))))]
mod vulkan_icd;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod warm_machine;
pub(crate) mod warmup;

pub mod cpu_boot;
pub(crate) mod gpu_events;
pub mod residency {
    pub use rune_render::residency::*;

    #[inline]
    pub(crate) fn publish_frame_residency_if_enabled(
        renderer: &super::Renderer,
        window_id: u64,
        atlas: &crate::text::Atlas,
        images: &crate::pixels::ImageAtlas,
        detail: ResidencyDetail,
    ) -> Option<ResidencySample> {
        rune_render::residency::publish_core_frame_residency_if_enabled(
            &renderer.core,
            window_id,
            atlas,
            images,
            detail,
        )
    }
}
pub(crate) mod subtree_readback;
pub(crate) mod surface_alpha;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) mod translucency;

#[cfg(not(target_arch = "wasm32"))]
pub(crate) use rune_render::csd_corners;
#[cfg(test)]
#[allow(unused_imports)]
pub(crate) use rune_render::{
    BatchBind, breaker, damaged, draw, draw::RunKind, dxbc, effect_warm, fill, outlines, pass,
    pass::Backdrop, uber_wgsl,
};
#[allow(unused_imports)]
pub(crate) use rune_render::{
    backdrop_blur, element_shader, instance, layer_blur, layers, metallib, pipelines, pose,
    shader_check, upload, variant,
};

#[cfg(test)]
mod abi_tests;
#[cfg(test)]
mod backdrop_tests;
#[cfg(test)]
mod draw_rect_fast_tests;
#[cfg(test)]
mod draw_tests;
#[cfg(test)]
mod draw_triangle_pinned_tests;
#[cfg(test)]
mod external_gpu_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod block_image_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod image_p3_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod image_plain_view_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod image_scaled_tests;
#[cfg(test)]
mod image_tests;
#[cfg(all(test, not(target_arch = "wasm32"), feature = "png"))]
mod image_residency_tests;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod image_upload_offthread_tests;
#[cfg(all(test, feature = "media"))]
#[path = "render/native_surface_tests.rs"]
mod native_surface;
#[cfg(test)]
mod opacity_tests;
#[cfg(test)]
mod prewarm_tests;
#[cfg(test)]
mod residency_tests;
#[cfg(test)]
#[path = "render/test_suites.rs"]
pub(crate) mod test_suites;
#[cfg(test)]
mod vs_clip_tests;
#[cfg(test)]
#[path = "render/warm_tests.rs"]
mod warm_tests;

#[cfg(test)]
pub(crate) use prewarm_tests::lock_prewarm_for_test;

pub use device::{
    Gpu, clear_gpu_adapter_selector, gpu_adapters, prewarm_gpu, prewarm_gpu_on,
    set_gpu_adapter_selector, set_gpu_experimental_features, set_gpu_limits,
    set_gpu_memory_policy, set_gpu_power_preference, set_pipeline_cache,
};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use device::{cancel_prewarm, prewarm_gpu_for, reopen_prewarm, shutdown_prewarm};
#[cfg(target_os = "linux")]
pub(crate) use device::set_linux_display_handle;
pub(crate) use device::{choose_gpu_backend, discard_prewarm};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use gpu_loss::RecoverWake;
pub use loss_latch::GpuLossPolicy;
pub use offscreen::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, write_png};
pub(crate) use subtree_readback::SubtreeCapture;
pub(crate) use surface_setup::SurfaceSetupError;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use surface_setup::format_window_setup_error;
#[cfg(target_os = "windows")]
pub(crate) use surface_setup::with_wine_hwnd_hint;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use warm_machine::ShutdownOutcome;
#[cfg(target_os = "linux")]
pub(crate) use warm_machine::WarmOutcome;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use warmup::{live_surface_gpu, park_gpu, surface_gpu};
pub use warmup::{prewarm_gpu_with, shutdown_gpu, warm_gpu, warm_gpu_cache, warm_gpu_with};
#[cfg(target_os = "linux")]
pub(crate) use warmup::{warm_gpu_made, warm_gpu_then};

pub use rune_core::{Blend, BlendMode};
#[cfg(test)]
pub(crate) use rune_render::{ATLAS_PAGE0_START_ROWS, ATLAS_START_ROWS};
pub use rune_render::CLIP_WGSL;
#[cfg(any(feature = "cpu-boot", test))]
pub(crate) use rune_render::CONTINUOUS_K;
#[doc(hidden)]
pub use rune_render::DXBC_PINNED_KINDS;
#[doc(hidden)]
pub use rune_render::variant::{DXBC_PINNED, pinned_spec_wgsl_blake3};
pub use rune_render::ELEMENT_SHADER_PRELUDE_WGSL;
pub use cpu_boot::{
    CpuBackdrop, CpuEffectHook, CpuEffectSite, CpuEffectTarget, CpuPixelFormat,
};
pub use rune_render::EffectBackdropHook;
pub use rune_render::EffectHook;
pub use rune_render::EffectPhase;
pub use rune_render::EffectSite;
#[doc(hidden)]
pub use rune_render::FillDrift;
pub use rune_render::LayerStats;
#[doc(hidden)]
pub use rune_render::BackdropFilterDraw;
#[doc(hidden)]
pub use rune_render::EffectBackdropDraw;
pub use rune_render::MAX_BACKDROP_BLURS;
#[doc(hidden)]
pub use rune_render::PINNED_KINDS;
pub use rune_render::PrewarmEffects;
pub use rune_render::RenderTier;
pub use rune_render::RendererKind;
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, target_vendor = "apple")), allow(unused_imports))]
pub(crate) use rune_render::backdrop_blur_visible;
#[doc(hidden)]
pub use rune_render::builtin_wgsl_hash;
pub(crate) use rune_render::corner_extent;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use rune_render::{
    CopyRingTarget, ScrollBlit, damage_restore_via_copy, damage_supports_scroll_blit,
    scroll_blit_fits,
};
#[cfg(any(target_os = "android", target_os = "linux"))]
pub(crate) use rune_render::flush_pipeline_cache_async;
pub(crate) use rune_render::PaintSurfaceDraw;
#[cfg(all(feature = "media", any(target_os = "windows", test)))]
#[cfg_attr(not(target_os = "windows"), allow(unused_imports))]
pub(crate) use rune_render::isolated_surfaces;
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use rune_render::loop_pixel_check_failed;
#[doc(hidden)]
pub use rune_render::make_layer_blur;
#[doc(hidden)]
pub use rune_render::make_straight_alpha;
pub(crate) use rune_render::occluder_opaque_box_max_area;
#[doc(hidden)]
pub use rune_render::pinned_wgsl_blake3;
#[doc(hidden)]
pub use rune_render::precompiled_misses;
#[cfg(feature = "frame-profile")]
pub(crate) use rune_render::report_pinned;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use rune_render::draw::compact_glyph::glyph_compact_abi_hash;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use rune_render::backdrop_blur::filter::backdrop_filter_composite_abi_hash;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use rune_render::backdrop_blur::filter_composite_wgsl;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use rune_render::layers::affine::source as affine_layer_wgsl;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use rune_render::layers::blur_atlas::blur_atlas_abi_hash;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use rune_render::layers::mask::{layer_mask_abi_hash, source as layer_mask_wgsl};
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use rune_render::layers::cutout::{cutout_abi_hash, source as cutout_wgsl};
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use rune_render::layers::drop_shadow::{
    ALPHA_BLUR_WGSL as drop_shadow_alpha_blur_wgsl,
    composite_source as drop_shadow_composite_wgsl,
    drop_shadow_alpha_blur_abi_hash,
    drop_shadow_composite_abi_hash,
};
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use rune_render::layers::motion_blur::{motion_blur_abi_hash, source as motion_blur_wgsl};
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use rune_render::layers::scroll_fade_blur::{
    composite_source as scroll_fade_blur_composite_wgsl,
    pass1_source as scroll_fade_blur_pass1_wgsl,
    scroll_fade_blur_composite_abi_hash,
    scroll_fade_blur_pass1_abi_hash,
};
pub(crate) use rune_render::BlurCohortSlot;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use rune_render::uber_shader_identity;
#[cfg(any(target_os = "android", target_os = "linux"))]
#[allow(unused_imports)]
pub(crate) use rune_render::vulkan_shader_fingerprint;
#[cfg(target_arch = "wasm32")]
pub(crate) use rune_render::without_pipeline_cache;
pub use rune_render::{
    COMPACT_GLYPH_BYTES, COMPACT_GLYPH_VERTEX_ATTRS, COMPACT_MAX_STYLES,
    COMPACT_STYLE_BLOCK_BYTES, COMPACT_STYLE_ENTRY_BYTES, ClipCurve, CompactGlyphInstance,
    CompactGlyphRun, CompactGlyphStyle, GLYPH_PACK_SAVED_BYTES_PER_GLYPH, GlyphPackReasonBucket,
    GlyphPackRejectReasons, GlyphPackStats, GpuResourceBytes, GpuResourceClass, GpuResourceKind,
    GpuResourceUsage, Instance, KIND_BACKDROP_BLUR, KIND_DASHED, KIND_EFFECT, KIND_GLYPH,
    KIND_GRADIENT, KIND_IMAGE, KIND_INSET, KIND_LAYER, KIND_LAYER_END, KIND_RADIAL, KIND_RECT,
    KIND_SEGMENT, KIND_SHADOW, KIND_TRIANGLE, Kind, LayerSpec, LedgerSummary, LogicalGlyphStats,
    MIN_COMPACT_GLYPH_RUN, MemoryDomain, NO_CLIP, OwnerResidency, ResidencyLedger, ResourceOwner,
    SharedAllocation, SharedHandleKey, SplitFailure, UploadPrefixRejectReasons, UploadPrefixStats,
    WIDE_INSTANCE_BYTES, WindowResidency, classify_logical_instances, mip_chain_bytes,
    pack_clip_radii, pack_fade, residency_ledger_snapshot, residency_tracking_enabled,
    set_residency_tracking, texture_logical_bytes, unpack_clip_radii, unpack_fade,
    window_residency_snapshot,
};
#[allow(unused_imports)]
pub(crate) use rune_render::{
    BACKDROP_FILTER_PARAM, BackdropCompositeUniform, DropShadowEntry, ElementShaderDraw, ElementShaderTexture, Globals, INSTANCE_WORDS, KeptDraw, LAYER_DROP_SHADOW_PARAM, LAYER_FADE_STOPS_PARAM, LAYER_MASK_PARAM, MAX_DROP_SHADOWS, MAX_SHADER_TEXTURES,
    LAYER_MOTION_BLUR_PARAM, LAYER_SCROLL_FADE_BLUR_PARAM, LAYER_SHADER_PARAM, LayerDropShadowDraw, LayerMaskDraw,
    LayerMotionBlurDraw, LayerScrollFadeBlurDraw, LayerTransform, MAX_CACHE_DIM, MAX_RECTS,
    MIN_SCROLL_FADE_BLUR_PX, STOP_FADE_BIAS, ScrollFadeBlurEdge, ScrollFadeExemptRange,
    ShaderError, UploadPrefixProof, affine_bounds, can_tile_cache_bounds, effect_mark, end_layer,
    f16_bits_to_f32,
    homography_bounds_f64, homography_jacobian_2x2, invert_affine_2x3, invert_homography_3x3,
    mul_homography_3x3, note_pipeline_compiled, pack_u64_f32, perspective_approx_affine,
    perspective_bounds, shader_consts, supports_clear, tiled_cache_resident, unpack_u64_f32,
    unturn_point_2x3, unturn_point_3x3, wgpu_pipeline_cache, word,
};
#[cfg(test)]
pub(crate) use rune_render::{
    LAYER_AFFINE_PARAM, LAYER_PERSPECTIVE_PARAM, blend_mode_state, blend_state,
    translate_homography_3x3,
};

/// Native Metal backend interop for wrapping caller-owned textures and encoding GPU event waits
/// and signals without depending directly on `rune-gpu`.
#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
pub mod metal {
    pub use crate::gpu::metal::{
        Obj, Owner, raw_device, signal_event_on_finish, texture_from_raw, wait_for_event,
    };
}

/// Classifies an attached GPU adapter into [`RenderTier::HardwareGpu`] or
/// [`RenderTier::SoftwareGpu`] using its actual adapter identity (never OS heuristics or
/// remote-session transport).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn render_tier_for_adapter(info: &rune_gpu::AdapterInfo) -> RenderTier {
    #[cfg(not(target_arch = "wasm32"))]
    let software = crate::gpu::pick::is_software_info(info);
    #[cfg(target_arch = "wasm32")]
    let software = crate::gpu::fallback::is_software_adapter(info)
        || crate::gpu::present_policy::is_dx12_warp(info);
    RenderTier::for_gpu(software)
}

/// Registers cold host services (post-compile glibc heap trim, worker CPU clocks, or browser
/// WebGPU JS error scopes) into [`rune_render`] once per process.
pub(crate) fn ensure_host_services() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        #[cfg(not(target_arch = "wasm32"))]
        rune_render::register_native_host_services(rune_render::NativeHostServices {
            post_compile_trim: crate::window::rest::maybe_trim_heap_post_compile,
            #[cfg(any(unix, windows))]
            thread_cpu: crate::frame::host_clock::thread_cpu,
            #[cfg(not(any(unix, windows)))]
            thread_cpu: || None,
            #[cfg(any(unix, windows))]
            cpu_ns: crate::frame::host_clock::cpu_ns,
            #[cfg(not(any(unix, windows)))]
            cpu_ns: |_| None,
            #[cfg(target_os = "windows")]
            calibrate_cpu_clock: || {
                let _ = crate::frame::host_clock::cycles_per_ns_waiting();
            },
        });
        #[cfg(target_arch = "wasm32")]
        rune_render::register_web_host_services(rune_render::WebHostServices {
            push_scopes: crate::platform::web::health::push_owned_scopes,
            device_summary: crate::platform::web::health::summary,
        });
    });
}

/// Instanced `wgpu` UI renderer with lazy bounded group layers, partial-damage tracking, and
/// optional Rune host attachment.
pub struct Renderer {
    pub(crate) core: rune_render::RendererCore,
    /// Host GPU instance, adapter, and callback state attached once per renderer setup.
    pub(self) gpu_host: Option<gpu_loss::GpuHost>,
}

impl Renderer {
    #[doc(hidden)]
    pub fn make_compact_glyph_unfaded(&self, device: &rune_gpu::Device) {
        self.core.make_compact_glyph_unfaded(device);
    }

    #[doc(hidden)]
    pub fn make_compact_glyph_lcd_unfaded(&self, device: &rune_gpu::Device) {
        self.core.make_compact_glyph_lcd_unfaded(device);
    }

    #[doc(hidden)]
    pub fn make_compact_glyph_lcd_gray(&self, device: &rune_gpu::Device) {
        self.core.make_compact_glyph_lcd_gray(device);
    }

    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn make_image_fast(&self, device: &rune_gpu::Device) {
        self.core.make_image_fast(device);
    }

    #[doc(hidden)]
    pub fn make_backdrop_filter_composite(&self, device: &rune_gpu::Device) {
        self.core.make_backdrop_filter_composite(device);
    }

    #[doc(hidden)]
    pub fn make_affine_layer(&self, device: &rune_gpu::Device) {
        self.core.make_affine_layer(device);
    }

    #[doc(hidden)]
    pub fn make_layer_mask(&self, device: &rune_gpu::Device) {
        self.core.make_layer_mask(device);
    }

    #[doc(hidden)]
    pub fn make_scroll_fade_blur_pass1(&self, device: &rune_gpu::Device) {
        self.core.make_scroll_fade_blur_pass1(device);
    }

    #[doc(hidden)]
    pub fn make_scroll_fade_blur_composite(&self, device: &rune_gpu::Device) {
        self.core.make_scroll_fade_blur_composite(device);
    }

    #[doc(hidden)]
    pub fn make_drop_shadow_alpha_blur(&self, device: &rune_gpu::Device) {
        self.core.make_drop_shadow_alpha_blur(device);
    }

    #[doc(hidden)]
    pub fn make_drop_shadow_composite(&self, device: &rune_gpu::Device) {
        self.core.make_drop_shadow_composite(device);
    }

    #[doc(hidden)]
    pub fn make_cutout(&self, device: &rune_gpu::Device) {
        self.core.make_cutout(device);
    }

    #[doc(hidden)]
    pub fn make_motion_blur(&self, device: &rune_gpu::Device) {
        self.core.make_motion_blur(device);
    }
}

#[cfg(test)]
impl std::ops::Deref for Renderer {
    type Target = rune_render::RendererCore;
    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

#[cfg(test)]
impl std::ops::DerefMut for Renderer {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.core
    }
}
