//! Rune's instanced `wgpu` renderer facade, host GPU device/loss policy, CPU-first painter, and
//! background warm/prewarm orchestration.
//!
//! Window-free GPU drawing, offscreen layer composition, partial-damage tracking, shader/pipeline
//! caches, and residency accounting live in [`rune_render`]; this module wraps
//! [`rune_render_core::RendererCore`] with Rune's optional [`gpu_loss::GpuHost`] attachment and
//! `Runtime`-facing offscreen/subtree-capture entry points.


#[doc(hidden)] pub mod device;
mod facade;
#[doc(hidden)] pub mod gpu_loss;
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
#[doc(hidden)] pub use gpu_loss::DIAGNOSTIC_TEST_LOCK;
#[doc(hidden)] pub mod loss_latch;
#[doc(hidden)] pub mod offscreen;
#[cfg(target_os = "macos")]
#[doc(hidden)] pub mod prewarm;
#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
#[path = "render/warm.rs"]
#[doc(hidden)] pub mod prewarm;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub mod prewarm {
    #[doc(hidden)] pub fn start() {}
    #[doc(hidden)] pub fn discard() {}
}
#[doc(hidden)] pub mod surface_setup;
#[cfg(any(target_os = "linux", all(any(test, feature = "test-hooks"), not(target_arch = "wasm32"))))]
#[doc(hidden)] pub mod vulkan_icd;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod warm_machine;
#[doc(hidden)] pub mod warmup;

pub mod cpu_boot;
#[doc(hidden)] pub mod gpu_events;
pub mod residency {
    pub use rune_render_core::residency::*;

    #[inline]
    #[doc(hidden)] pub fn publish_frame_residency_if_enabled(
        renderer: &super::Renderer,
        window_id: u64,
        atlas: &crate::text::Atlas,
        images: &crate::pixels::ImageAtlas,
        detail: ResidencyDetail,
    ) -> Option<ResidencySample> {
        rune_render_core::residency::publish_core_frame_residency_if_enabled(
            &renderer.core,
            window_id,
            atlas,
            images,
            detail,
        )
    }
}
#[doc(hidden)] pub mod subtree_readback;
#[doc(hidden)] pub mod surface_alpha;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub mod translucency;

#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use rune_render_core::csd_corners;
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_render_core::{
    BatchBind, breaker, damaged, draw, draw::RunKind, dxbc, fill, outlines, pass,
    pass::Backdrop, uber_wgsl,
};
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_render_core::{
    element_shader, instance, metallib, pipelines, shader_check, upload, variant,
};
#[cfg(any(feature = "layer-effects", feature = "test-hooks"))]
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_render_fx as render_fx;
#[cfg(any(feature = "layer-effects", feature = "test-hooks"))]
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_render_fx::{
    RendererFxAccessExt, backdrop_blur, effect_warm, fx_wgsl, layer_blur, layers,
};
#[cfg(all(target_os = "windows", any(feature = "layer-effects", feature = "test-hooks")))]
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_render_fx::fx_passes;
#[cfg(feature = "test-hooks")]
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_render_fx::WarmRendererFxAccessExt;
#[cfg(not(any(feature = "layer-effects", feature = "test-hooks")))]
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_render_core::{backdrop_blur, effect_warm, layer_blur, layers};



pub use device::{
    Gpu, clear_gpu_adapter_selector, gpu_adapters, prewarm_gpu, prewarm_gpu_on,
    set_gpu_adapter_selector, set_gpu_experimental_features, set_gpu_limits,
    set_gpu_memory_policy, set_gpu_power_preference, set_pipeline_cache,
};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use device::{cancel_prewarm, prewarm_gpu_for, reopen_prewarm, shutdown_prewarm};
#[cfg(target_os = "linux")]
#[doc(hidden)] pub use device::set_linux_display_handle;
#[doc(hidden)] pub use device::choose_gpu_backend;
#[cfg_attr(target_arch = "wasm32", allow(unused_imports))]
#[doc(hidden)] pub use device::discard_prewarm;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use gpu_loss::RecoverWake;
pub use loss_latch::GpuLossPolicy;
pub use offscreen::{
    OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen, OffscreenFrame, OffscreenFrameReport,
    write_png,
};
#[cfg(not(target_arch = "wasm32"))]
pub use offscreen::OffscreenTimer;
#[doc(hidden)] pub use subtree_readback::SubtreeCapture;
#[cfg_attr(target_arch = "wasm32", allow(unused_imports))]
#[doc(hidden)] pub use surface_setup::SurfaceSetupError;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use surface_setup::format_window_setup_error;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use surface_setup::with_wine_hwnd_hint;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use warm_machine::ShutdownOutcome;
#[cfg(target_os = "linux")]
#[doc(hidden)] pub use warm_machine::WarmOutcome;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use warmup::{live_surface_gpu, park_gpu, surface_gpu};
pub use warmup::{prewarm_gpu_with, shutdown_gpu, warm_gpu, warm_gpu_cache, warm_gpu_with};
#[cfg(target_os = "linux")]
#[doc(hidden)] pub use warmup::{warm_gpu_made, warm_gpu_then};

pub use rune_core::{Blend, BlendMode};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use rune_render_core::{ATLAS_PAGE0_START_ROWS, ATLAS_START_ROWS};
pub use rune_render_core::CLIP_WGSL;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use rune_render_core::CONTINUOUS_K;
#[doc(hidden)]
pub use rune_render_core::DXBC_PINNED_KINDS;
#[doc(hidden)]
pub use rune_render_core::variant::{DXBC_PINNED, pinned_spec_wgsl_blake3};
pub use rune_render_core::ELEMENT_SHADER_PRELUDE_WGSL;
pub use cpu_boot::{
    CpuBackdrop, CpuEffectHook, CpuEffectSite, CpuEffectTarget, CpuPixelFormat,
};
pub use rune_render_core::EffectBackdropHook;
pub use rune_render_core::EffectHook;
pub use rune_render_core::EffectPhase;
pub use rune_render_core::EffectSite;
#[doc(hidden)]
pub use rune_render_core::FillDrift;
pub use rune_render_core::LayerStats;
#[doc(hidden)]
pub use rune_render_core::BackdropFilterDraw;
#[doc(hidden)]
pub use rune_render_core::EffectBackdropDraw;
pub use rune_render_core::MAX_BACKDROP_BLURS;
#[doc(hidden)]
pub use rune_render_core::PINNED_KINDS;
pub use rune_render_core::PrewarmEffects;
pub use rune_render_core::BackdropBlurBatching;
pub use rune_render_core::BlurPolicy;
pub use rune_render_core::RenderTier;
pub use rune_render_core::RendererKind;
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(test, feature = "test-hooks", target_vendor = "apple")), allow(unused_imports))]
#[doc(hidden)] pub use rune_render_core::backdrop_blur_visible;
#[doc(hidden)]
pub use rune_render_core::builtin_wgsl_hash;
#[doc(hidden)] pub use rune_render_core::corner_extent;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use rune_render_core::{
    CopyRingTarget, ScrollBlit, damage_restore_via_copy, damage_supports_scroll_blit,
    scroll_blit_fits,
};
#[cfg(any(target_os = "android", target_os = "linux", target_os = "windows"))]
#[doc(hidden)] pub use rune_render_core::flush_pipeline_cache_async;
#[cfg(feature = "native-surface")]
#[doc(hidden)] pub type PaintSurfaceDraw = crate::native_surface::SurfaceDraw;
#[cfg(not(feature = "native-surface"))]
#[doc(hidden)] pub use rune_render_core::PaintSurfaceDraw;
#[cfg(all(feature = "media", any(target_os = "windows", test, feature = "test-hooks")))]
#[cfg_attr(not(target_os = "windows"), allow(unused_imports))]
#[doc(hidden)] pub use layers::isolated_surfaces;
#[allow(unused_imports)]
#[doc(hidden)] pub use layers::{can_tile_cache_bounds, tiled_cache_resident};
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub use rune_render_core::loop_pixel_check_failed;
#[doc(hidden)]
pub use rune_render_core::make_layer_blur;
#[doc(hidden)]
pub use rune_render_core::make_straight_alpha;
#[cfg(any(feature = "partial-damage", test, feature = "test-hooks"))]
#[doc(hidden)] pub use rune_render_core::occluder_opaque_box_max_area;
#[doc(hidden)]
pub use rune_render_core::pinned_wgsl_blake3;
#[doc(hidden)]
pub use rune_render_core::precompiled_misses;
#[cfg(feature = "frame-profile")]
#[doc(hidden)] pub use rune_render_core::report_pinned;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use rune_render_core::draw::compact_glyph::glyph_compact_abi_hash;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use backdrop_blur::filter::backdrop_filter_composite_abi_hash;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use backdrop_blur::filter_composite_wgsl;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use layers::affine::source as affine_layer_wgsl;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use layers::blur_atlas::blur_atlas_abi_hash;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use layers::mask::{layer_mask_abi_hash, source as layer_mask_wgsl};
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use layers::cutout::{cutout_abi_hash, source as cutout_wgsl};
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use layers::drop_shadow::{
    ALPHA_BLUR_WGSL as drop_shadow_alpha_blur_wgsl,
    composite_source as drop_shadow_composite_wgsl,
    drop_shadow_alpha_blur_abi_hash,
    drop_shadow_composite_abi_hash,
};
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use layers::motion_blur::{motion_blur_abi_hash, source as motion_blur_wgsl};
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use layers::scroll_fade_blur::{
    composite_source as scroll_fade_blur_composite_wgsl,
    pass1_source as scroll_fade_blur_pass1_wgsl,
    scroll_fade_blur_composite_abi_hash,
    scroll_fade_blur_pass1_abi_hash,
};
#[doc(hidden)] pub use rune_render_core::BlurCohortSlot;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub use rune_render_core::uber_shader_identity;
#[cfg(any(target_os = "android", target_os = "linux", target_os = "windows"))]
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_render_core::vulkan_shader_fingerprint;
#[cfg(target_arch = "wasm32")]
#[doc(hidden)] pub use rune_render_core::without_pipeline_cache;
pub use rune_render_core::{
    COMPACT_GLYPH_BYTES, COMPACT_GLYPH_VERTEX_ATTRS, COMPACT_MAX_STYLES,
    COMPACT_STYLE_BLOCK_BYTES, COMPACT_STYLE_ENTRY_BYTES, ClipCurve, CompactGlyphInstance,
    CompactGlyphRun, CompactGlyphStyle, ExternalSubmitGuard, GLYPH_PACK_SAVED_BYTES_PER_GLYPH, GlyphPackReasonBucket,
    GlyphPackRejectReasons, GlyphPackStats, GpuResourceBytes, GpuResourceClass, GpuResourceKind,
    GpuResourceUsage, Instance, KIND_BACKDROP_BLUR, KIND_DASHED, KIND_EFFECT, KIND_GLYPH,
    KIND_GRADIENT, KIND_IMAGE, KIND_INSET, KIND_LAYER, KIND_LAYER_END, KIND_RADIAL, KIND_RECT,
    KIND_SEGMENT, KIND_SHADOW, KIND_TRIANGLE, Kind, LayerFilter, LayerSpec, LedgerSummary, LogicalGlyphStats,
    MAX_SPATIAL_NODES, MIN_COMPACT_GLYPH_RUN, MemoryDomain, NO_CLIP, OwnerResidency, ResidencyLedger, ResourceOwner,
    SharedAllocation, SharedHandleKey, SpatialNode, SplitFailure, UploadPrefixRejectReasons, UploadPrefixStats,
    WIDE_INSTANCE_BYTES, WindowResidency, classify_logical_instances, layer_mip_level_count, mip_chain_bytes,
    pack_clip_radii, pack_fade, push_blended_draw, push_blended_draw_in_clip,
    residency_ledger_snapshot, residency_tracking_enabled,
    set_residency_tracking, texture_logical_bytes, unpack_clip_radii, unpack_fade,
    window_residency_snapshot,
};
#[allow(unused_imports)]
#[doc(hidden)] pub use rune_render_core::{
    BACKDROP_FILTER_PARAM, BackdropCompositeUniform, DropShadowEntry, ElementShaderDraw, ElementShaderTexture, Globals, INSTANCE_WORDS, KeptDraw, LAYER_DROP_SHADOW_PARAM, LAYER_FADE_STOPS_PARAM, LAYER_MASK_PARAM, MAX_DROP_SHADOWS, MAX_SHADER_TEXTURES,
    LAYER_MOTION_BLUR_PARAM, LAYER_RENDER_EFFECT_PARAM, LAYER_SCROLL_FADE_BLUR_PARAM, LAYER_SHADER_PARAM, LayerDropShadowDraw, LayerMaskDraw, LayerRenderEffectDraw,
    LayerMotionBlurDraw, LayerScrollFadeBlurDraw, LayerTransform, MAX_CACHE_DIM, MAX_RECTS,
    MIN_SCROLL_FADE_BLUR_PX, STOP_FADE_BIAS, ScrollFadeBlurEdge, ScrollFadeExemptRange,
    DrawChunkRef, ShaderError, UploadPrefixProof, affine_bounds, effect_mark,
    f16_bits_to_f32,
    homography_bounds_f64, homography_jacobian_2x2, invert_affine_2x3, invert_homography_3x3,
    mul_homography_3x3, note_pipeline_compiled, pack_u64_f32, perspective_approx_affine,
    perspective_bounds, shader_consts, supports_clear, unpack_u64_f32,
    unturn_point_2x3, unturn_point_3x3, wgpu_pipeline_cache, word,
};
#[cfg(feature = "native-surface")]
#[inline]
#[doc(hidden)] pub fn end_layer(
    instances: &mut Vec<Instance>,
    surfaces: &mut [PaintSurfaceDraw],
    marks: &mut Vec<u32>,
    start: usize,
    surface_start: usize,
) {
    rune_render_core::instance::end_layer_generic(instances, surfaces, marks, start, surface_start);
}
#[cfg(not(feature = "native-surface"))]
#[doc(hidden)] pub use rune_render_core::end_layer;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use rune_render_core::{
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
#[doc(hidden)] pub fn render_tier_for_adapter(info: &rune_gpu::AdapterInfo) -> RenderTier {
    #[cfg(not(target_arch = "wasm32"))]
    let software = crate::gpu::pick::is_software_info(info);
    #[cfg(target_arch = "wasm32")]
    let software = crate::gpu::fallback::is_software_adapter(info)
        || crate::gpu::present_policy::is_dx12_warp(info);
    RenderTier::for_gpu(software)
}

/// Registers cold host services (post-compile glibc heap trim, worker CPU clocks, the Windows
/// accessibility screen-reader probe, or browser WebGPU JS error scopes) once per process.
#[doc(hidden)] pub fn ensure_host_services() {
    static INIT: std::sync::Once = std::sync::Once::new();
    INIT.call_once(|| {
        #[cfg(any(feature = "layer-effects", feature = "test-hooks"))]
        rune_render_fx::install_fx_bootstrap();
        #[cfg(not(target_arch = "wasm32"))]
        rune_render_core::register_native_host_services(rune_render_core::NativeHostServices {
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
        #[cfg(all(target_os = "windows", feature = "accessibility"))]
        crate::a11y_host::register_screen_reader_probe(crate::platform::win32::screen_reader);
        #[cfg(target_arch = "wasm32")]
        rune_render_core::register_web_host_services(rune_render_core::WebHostServices {
            push_scopes: crate::platform::target_hooks::web_push_owned_scopes,
            device_summary: crate::platform::target_hooks::web_device_summary,
        });
    });
}

/// Instanced `wgpu` UI renderer with lazy bounded group layers, partial-damage tracking, and
/// optional Rune host attachment.
///
/// Both fields live behind `Box` so moving `Renderer` by value through window and surface setup
/// paths (such as `Host::create_gpu`) stays two pointers wide even in unoptimized builds.
pub struct Renderer {
    #[doc(hidden)] pub core: Box<rune_render_core::RendererCore>,
    /// Host GPU instance, adapter, and callback state attached once per renderer setup.
    #[doc(hidden)] pub gpu_host: Option<Box<gpu_loss::GpuHost>>,
}

const _: () = assert!(std::mem::size_of::<Renderer>() == 2 * std::mem::size_of::<usize>());
const _: () = assert!(std::mem::size_of::<Option<Renderer>>() == 2 * std::mem::size_of::<usize>());

impl Renderer {
    #[doc(hidden)]
    #[inline(always)]
    pub fn web_effect_warm_context(&self) -> effect_warm::WebEffectWarmContext {
        #[cfg(any(feature = "layer-effects", feature = "test-hooks"))]
        {
            <rune_render_core::RendererCore as rune_render_fx::RendererFxAccessExt>::web_effect_warm_context(
                &self.core,
            )
        }
        #[cfg(not(any(feature = "layer-effects", feature = "test-hooks")))]
        {
            effect_warm::WebEffectWarmContext
        }
    }

    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    #[inline]
    pub fn layers_fx(&self) -> &rune_render_fx::layers::Layers {
        <rune_render_core::RendererCore as rune_render_fx::RendererFxAccessExt>::layers_fx(&self.core)
    }

    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    #[inline]
    pub fn layers_fx_mut(&mut self) -> &mut rune_render_fx::layers::Layers {
        <rune_render_core::RendererCore as rune_render_fx::RendererFxAccessExt>::layers_fx_mut(
            &mut self.core,
        )
    }

    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    #[inline]
    pub fn backdrop_blur_fx(&self) -> Option<&rune_render_fx::backdrop_blur::BackdropBlur> {
        <rune_render_core::RendererCore as rune_render_fx::RendererFxAccessExt>::backdrop_blur_fx(
            &self.core,
        )
    }

    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    #[inline]
    pub fn backdrop_blur_fx_mut(&mut self) -> Option<&mut rune_render_fx::backdrop_blur::BackdropBlur> {
        <rune_render_core::RendererCore as rune_render_fx::RendererFxAccessExt>::backdrop_blur_fx_mut(
            &mut self.core,
        )
    }

    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    #[inline]
    pub fn effect_warm_fx(&self) -> &rune_render_fx::effect_warm::EffectWarm {
        <rune_render_core::RendererCore as rune_render_fx::RendererFxAccessExt>::effect_warm_fx(
            &self.core,
        )
    }

    #[cfg(feature = "test-hooks")]
    #[doc(hidden)]
    #[inline]
    pub fn effect_warm_fx_mut(&mut self) -> &mut rune_render_fx::effect_warm::EffectWarm {
        <rune_render_core::RendererCore as rune_render_fx::RendererFxAccessExt>::effect_warm_fx_mut(
            &mut self.core,
        )
    }
}

impl std::ops::Deref for Renderer {
    type Target = rune_render_core::RendererCore;
    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.core
    }
}

impl std::ops::DerefMut for Renderer {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.core
    }
}

#[doc(hidden)] pub mod runtime_hooks;
