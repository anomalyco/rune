//! Window-free instanced `wgpu` renderer, offscreen layer compositor, partial-damage tracker,
//! built-in shaders/pipelines, and GPU residency accounting for Rune.

use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use rune_core::{Blend, BlendMode};
#[doc(hidden)]
pub use rune_image::pixels::ImageAtlas;
#[doc(hidden)]
pub use rune_paint::atlas::{ATLAS_SIZE, GlyphAtlas, OutlineSurface};

#[doc(hidden)]
pub mod backdrop_blur {
    /// Rust-heap breakdown gauge tracking CPU-side `BackdropBlur` vectors.
    pub static BACKDROP_BLUR_CPU_GAUGE: procwatch::Gauge =
        procwatch::Gauge::heap("rune.render.backdrop_blur_cpu");

    pub use rune_paint::backdrop_math::{
        LayerStep, MAX_BACKDROP_BLURS, MIPS, Plan, SIGMAS, SLOT, SLOTS, STEP, jimenez_down13,
        level_scissor, levels, plan_region,
    };

    pub type BackdropBlur = Box<dyn crate::layers_core::BackdropBlurBackend>;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct BackdropPrefixSig;

    pub struct WarmedBackdropBlur {
        pub format: rune_gpu::TextureFormat,
    }

    pub mod filter {
        pub use rune_paint::backdrop_math::{
            BACKDROP_FILTER_PARAM, BackdropCompositeUniform, BackdropFilterDraw,
        };

        pub const FILTER_COMPOSITE_WGSL: &str = "";

        #[inline]
        pub fn filter_composite_wgsl() -> String {
            String::new()
        }

        #[inline]
        pub const fn backdrop_filter_composite_abi_hash() -> u64 {
            0x418b_8d02_604a_3849
        }
    }

    #[allow(dead_code)]
    pub mod hooks {
        #[inline]
        pub fn register_backdrop_blur() {
            crate::layers_core::fx_hooks::register_backdrop_blur();
        }
    }

    pub use filter::{
        BACKDROP_FILTER_PARAM, BackdropCompositeUniform, BackdropFilterDraw, FILTER_COMPOSITE_WGSL,
        filter_composite_wgsl,
    };
    pub use hooks::register_backdrop_blur;
}
mod blend;
#[doc(hidden)]
pub mod pod;
#[doc(hidden)]
pub mod breaker;
#[doc(hidden)]
pub mod build_obs;
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub mod csd_corners;
#[cfg(any(feature = "partial-damage", test))]
#[doc(hidden)]
pub mod damaged;
#[cfg(not(any(feature = "partial-damage", test)))]
#[doc(hidden)]
#[path = "damaged_stub.rs"]
pub mod damaged;
#[doc(hidden)]
pub mod draw;
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub mod dxbc;
#[cfg(not(target_os = "windows"))]
#[doc(hidden)]
#[path = "dxbc/stub.rs"]
pub mod dxbc;
#[doc(hidden)]
pub mod effect_backdrop {
    use crate::Instance;
    use crate::backdrop_blur::LayerStep;
    pub use rune_paint::backdrop_math::{
        EffectBackdropDraw, EffectBackdropInput, EffectBackdropState, MAX_EFFECT_BACKDROP_BATCH,
        PlannedEffectBackdrop, slot_scissor, slot_unclipped_rect_px,
    };

    pub fn plan_effect_backdrop_batches(
        inputs: &[EffectBackdropInput],
        _instances: &[Instance],
        _surfaces: &[u32],
        _layer_at: impl Fn(u32) -> Option<LayerStep>,
    ) -> Vec<Vec<usize>> {
        let mut order: Vec<usize> = (0..inputs.len()).collect();
        rune_core::sort::small_sort_unstable_by(&mut order, |&a, &b| (inputs[a].at, a) < (inputs[b].at, b));
        order.into_iter().map(|i| vec![i]).collect()
    }
}
#[cfg(test)]
mod effect_backdrop_tests;
#[doc(hidden)]
pub mod effect_warm {
    pub use crate::layers_core::PrewarmEffects;
    pub use crate::layers_core::prewarm as set;

    pub type EffectWarm = crate::layers_core::EffectWarmSlot;

    pub const WEB_ASYNC_DEFAULT: PrewarmEffects = PrewarmEffects::ISOLATION
        .with(PrewarmEffects::BACKDROP_BLUR)
        .with(PrewarmEffects::LAYER_BLUR);

    #[inline]
    pub const fn resolve_web_prewarm_effects(
        requested: PrewarmEffects,
        explicit: bool,
    ) -> PrewarmEffects {
        if explicit || !requested.is_empty() {
            requested
        } else {
            WEB_ASYNC_DEFAULT
        }
    }

    #[derive(Clone, Default)]
    pub struct WebEffectWarmContext;

    #[allow(dead_code)]
    impl WebEffectWarmContext {
        #[inline]
        pub fn is_isolation_cached(&self, _: &crate::pipelines::cache::DevicePipelineCache) -> bool {
            true
        }
        #[inline]
        pub fn is_plus_lighter_cached(
            &self,
            _: &crate::pipelines::cache::DevicePipelineCache,
        ) -> bool {
            true
        }
        #[inline]
        pub fn is_backdrop_blur_cached(
            &self,
            _: &crate::pipelines::cache::DevicePipelineCache,
        ) -> bool {
            true
        }
        #[inline]
        pub fn is_layer_blur_cached(
            &self,
            _: &crate::pipelines::cache::DevicePipelineCache,
        ) -> bool {
            true
        }
        #[inline]
        pub fn is_blur_atlas_cached(
            &self,
            _: &crate::pipelines::cache::DevicePipelineCache,
        ) -> bool {
            true
        }
        #[inline]
        pub fn prewarm_isolation(&self, _: &rune_gpu::Device) {}
        #[inline]
        pub fn prewarm_plus_lighter(&self, _: &rune_gpu::Device) {}
        #[inline]
        pub fn prewarm_backdrop_blur(&self, _: &rune_gpu::Device) {}
        #[inline]
        pub fn prewarm_layer_blur(&self, _: &rune_gpu::Device) {}
        #[inline]
        pub fn prewarm_blur_atlas(&self, _: &rune_gpu::Device) {}
        #[inline]
        pub fn prewarm_effects(&self, _: &rune_gpu::Device, _: PrewarmEffects) {}
    }

    #[allow(dead_code)]
    pub mod hooks {
        use super::PrewarmEffects;

        #[inline]
        pub fn register_effect_warm() {
            crate::layers_core::fx_hooks::register_effect_warm();
        }

        #[inline]
        pub fn register_for_effects(effects: PrewarmEffects) {
            if effects.is_empty() {
                return;
            }
            register_effect_warm();
            if effects.contains(PrewarmEffects::BACKDROP_BLUR) {
                crate::backdrop_blur::register_backdrop_blur();
            }
            let layer = effects.without(PrewarmEffects::BACKDROP_BLUR);
            if !layer.is_empty() {
                let shader_layer = layer
                    .without(PrewarmEffects::ISOLATION)
                    .without(PrewarmEffects::PLUS_LIGHTER);
                if shader_layer.is_empty() {
                    crate::layers::register_layer_isolation();
                } else {
                    crate::layers::register_layer_effects();
                }
            }
        }
    }

    pub use hooks::{register_effect_warm, register_for_effects};
}
#[doc(hidden)]
pub mod element_shader;
#[doc(hidden)]
pub mod fill;
#[doc(hidden)]
pub mod first_use;
#[cfg(feature = "frame-profile")]
mod frame_profile;
#[doc(hidden)]
pub mod gpu_timer;
#[cfg(test)]
mod gpu_timer_tests;
#[doc(hidden)]
pub mod hash_bits;
#[doc(hidden)]
pub mod host;
#[doc(hidden)]
pub mod instance;
#[doc(hidden)]
pub mod layer_blur {
    pub use rune_paint::{MAX_LAYER_BLUR_SIGMA as MAX_SIGMA, layer_blur_sigma as sigma};

    #[derive(Clone, Debug, Default)]
    pub struct Pipeline;
}
#[doc(hidden)]
pub use layers_core::compat as layers;
#[doc(hidden)]
pub mod layers_core;
#[doc(hidden)]
pub mod metallib;
#[doc(hidden)]
pub mod offscreen;
#[doc(hidden)]
pub mod outlines;
#[doc(hidden)]
pub mod pass;
#[doc(hidden)]
pub mod pipelines;
#[cfg(all(not(target_arch = "wasm32"), any(feature = "partial-damage", test)))]
#[doc(hidden)]
pub mod pixel_check;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub mod precompiled_check;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub mod wgsl_const;
#[cfg(test)]
mod precompiled_check_tests;
#[doc(hidden)]
pub mod renderer_kind;
pub mod residency;
#[doc(hidden)]
pub mod scaled;
#[doc(hidden)]
pub mod shader_check;
#[doc(hidden)]
pub mod surface_alpha;
#[cfg(feature = "media")]
#[doc(hidden)]
pub mod surface_hooks;
#[doc(hidden)]
pub mod uber_wgsl;
#[cfg(test)]
#[cfg(not(target_arch = "wasm32"))]
mod uber_wgsl_gen_tests;
#[doc(hidden)]
pub mod upload;
#[doc(hidden)]
pub mod variant;
#[doc(hidden)]
pub mod warm;
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub mod wgsl_minify;
#[cfg(target_os = "macos")]
#[doc(hidden)]
pub mod windfoil_metallib;



#[doc(hidden)]
pub use draw::RunKind;
#[cfg(feature = "frame-profile")]
pub(crate) use frame_profile::{PINNED_DRAWN, glyph_pack_env_enabled, record_glyph_pack_report};
#[cfg(feature = "frame-profile")]
#[doc(hidden)]
pub use frame_profile::pinned_forced;
#[doc(hidden)]
pub use pass::{ActivePass, Backdrop};

pub use Renderer as RendererCore;
pub use backdrop_blur::{BACKDROP_FILTER_PARAM, BackdropCompositeUniform, BackdropFilterDraw, MAX_BACKDROP_BLURS};
pub use layers::blur_atlas::BlurCohortSlot;
pub use blend::{blend_mode_state, blend_state};
pub use damaged::KeptDraw;
pub use damaged::MAX_RECTS;
pub use damaged::{CopyPlan, CopyRing, CopyRingTarget, ScrollBlit, scroll_blit_fits};
#[cfg(not(target_arch = "wasm32"))]
pub use damaged::restore_via_copy as damage_restore_via_copy;
#[cfg(not(target_arch = "wasm32"))]
pub use damaged::supports_scroll_blit as damage_supports_scroll_blit;
pub use damaged::supports_clear;
pub use draw::{
    COMPACT_GLYPH_BYTES, COMPACT_GLYPH_VERTEX_ATTRS, COMPACT_MAX_STYLES,
    COMPACT_STYLE_BLOCK_BYTES, COMPACT_STYLE_ENTRY_BYTES, CompactGlyphInstance, CompactGlyphRun,
    CompactGlyphStyle, ExternalSubmitGuard, GLYPH_PACK_SAVED_BYTES_PER_GLYPH, GlyphPackReasonBucket,
    GlyphPackRejectReasons, GlyphPackStats, LogicalGlyphStats, MIN_COMPACT_GLYPH_RUN,
    WIDE_INSTANCE_BYTES, classify_logical_instances,
};
pub use effect_backdrop::{EffectBackdropDraw, MAX_EFFECT_BACKDROP_BATCH};
pub use effect_warm::PrewarmEffects;
#[cfg(feature = "frame-profile")]
#[doc(hidden)]
pub use frame_profile::report_pinned;
pub use element_shader::{
    ELEMENT_SHADER_PRELUDE_WGSL, ElementShaderDraw, ElementShaderTexture, LAYER_SHADER_PARAM,
    MAX_SHADER_TEXTURES, MAX_SHADER_UNIFORM_BYTES, MAX_SHADER_UNIFORM_FLOATS, ShaderPending,
    ShaderSpec, ShaderStatus,
};
#[doc(hidden)]
pub use fill::FillDrift;
pub use first_use::{builtin_wgsl_hash, make_layer_blur, make_straight_alpha, precompiled_misses};
pub use gpu_timer::{
    CompletedTimestamps, FrameDrawStats, GPU_TIMER_SLOTS, GpuTimestampSample, SlotEffect,
    SlotEvent, SlotPhase, step_slot, ticks_to_gpu_us,
};
pub use host::{DeviceKey, HostDeviceHooks};
#[doc(hidden)]
pub use upload::PlainSubmitPinGuard;
#[cfg(not(target_arch = "wasm32"))]
pub use host::{NativeHostServices, register_native_host_services};
#[cfg(target_arch = "wasm32")]
pub use host::{WebHostServices, WebScopes, register_web_host_services};
#[cfg(feature = "media")]
#[doc(hidden)]
pub use surface_hooks::{
    ErasedSurfaceDraw, SurfaceBackendHooks, SurfaceBuildingBackend, SurfaceDrawList,
    SurfaceImporterBackend, SurfaceRendererBackend, register_surface_backend_hooks,
};
pub use instance::{
    ClipCurve, Globals, INSTANCE_WORDS, Instance, KIND_BACKDROP_BLUR, KIND_DASHED, KIND_EFFECT,
    KIND_GLYPH, KIND_GRADIENT, KIND_IMAGE, KIND_INSET, KIND_LAYER, KIND_LAYER_END, KIND_RADIAL,
    KIND_RECT, KIND_SEGMENT, KIND_SHADOW, KIND_TRIANGLE, Kind, LayerFilter, LayerSpec, LayerTransform, NO_CLIP,
    LAYER_FADE_STOPS_PARAM, STOP_FADE_BIAS, affine_bounds, effect_mark, end_layer, f16_bits_to_f32, homography_bounds_f64,
    homography_jacobian_2x2, invert_affine_2x3, invert_homography_3x3, layer_mip_level_count, mul_homography_3x3,
    pack_clip_radii, pack_fade, pack_u64_f32, perspective_approx_affine, perspective_bounds,
    push_blended_draw, push_blended_draw_in_clip,
    shader_consts, unpack_clip_radii, unpack_fade, unpack_u64_f32, unturn_point_2x3,
    unturn_point_3x3, word,
};
#[cfg(any(test, feature = "test-hooks"))]
pub use instance::{LAYER_AFFINE_PARAM, LAYER_PERSPECTIVE_PARAM, translate_homography_3x3};
#[doc(hidden)]
pub use instance::PaintSurfaceDraw;
#[cfg(all(feature = "media", any(target_os = "windows", test, feature = "test-hooks")))]
pub use layers::isolated_surfaces;
pub use layers::drop_shadow::{DropShadowEntry, LAYER_DROP_SHADOW_PARAM, LayerDropShadowDraw, MAX_DROP_SHADOWS};
pub use rune_paint::{LAYER_RENDER_EFFECT_PARAM, LayerRenderEffectDraw};
pub use layers::mask::{LAYER_MASK_PARAM, LayerMaskDraw, MAX_MASK_STOPS};
pub use layers::motion_blur::{LAYER_MOTION_BLUR_PARAM, LayerMotionBlurDraw, MAX_MOTION_BLUR_RADIUS};
pub use layers::scroll_fade_blur::{LAYER_SCROLL_FADE_BLUR_PARAM, LayerScrollFadeBlurDraw, MIN_SCROLL_FADE_BLUR_PX, ScrollFadeBlurEdge, ScrollFadeExemptRange};
pub use layers::{LayerStats, MAX_CACHE_DIM, can_tile_cache_bounds, tiled_cache_resident};
pub use offscreen::{OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Offscreen};
pub use pass::SplitFailure;
pub use pass::blit::should_prefer_blit as should_prefer_backdrop_blit;
#[cfg(target_arch = "wasm32")]
pub use pipelines::cache::evict_by_id;
#[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
pub use pipelines::cache::flush_pipeline_cache_async;
#[cfg(any(target_arch = "wasm32", test, feature = "test-hooks"))]
pub use pipelines::cache::without_cache as without_pipeline_cache;
pub use pipelines::cache::{
    DeviceId, DevicePipelineGuard, WeakCache, note_pipeline_compiled, wgpu_pipeline_cache,
};
#[cfg(target_os = "android")]
pub use pipelines::vulkan_cache::{
    set_android_vulkan_cache_dir, validate_cache_dir as validate_vulkan_cache_dir,
};
pub use pipelines::{choose_pipeline_cache, pipeline_cache_enabled};
pub use renderer_kind::{BackdropBlurBatching, BlurPolicy, RenderTier, RendererKind};
pub use residency::{
    GpuResourceBytes, GpuResourceClass, GpuResourceKind, GpuResourceUsage, LedgerSummary,
    MemoryDomain, OwnerResidency, ResidencyLedger, ResourceOwner, SharedAllocation,
    SharedHandleKey, WindowResidency, mip_chain_bytes, residency_ledger_snapshot,
    residency_tracking_enabled, set_residency_tracking, texture_logical_bytes,
    window_residency_snapshot,
};
pub use scaled::{EffectSlot, ScaledPaint, ScaledPaintParts, SubtreeCapture, SubtreePaint, effect_slots_in};
pub use rune_paint::{
    MAX_SPATIAL_NODES, SPATIAL_FLAG_EXEMPT_FADE, SPATIAL_FLAG_FRAC_CLIP, SPATIAL_FLAG_FRAC_OFFSET,
    SPATIAL_FLAG_HAS_FADE, SPATIAL_FLAG_HAS_OPACITY, SPATIAL_FLAG_HAS_ROUND_CLIP,
    SPATIAL_PARAMS_MASK, SPATIAL_PARAMS_TAG, SPATIAL_TABLE_BYTES, SpatialNode, pack_kind_spatial,
    unpack_spatial_id,
};
pub use shader_check::{ShaderError, ShaderErrorKind};
#[cfg(any(target_os = "android", target_os = "linux", target_os = "windows"))]
pub use uber_wgsl::{vulkan_shader_fingerprint, vulkan_uber_shader_fingerprint};
#[doc(hidden)]
pub use upload::{DrawChunkRef, UploadPrefixProof};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub use upload::worker::{
    clear_half_write_hook, evict_all_resident, install_half_write_hook,
    set_resident_budget_for_test,
};
#[cfg(any(test, feature = "test-hooks"))]
pub use upload::worker::{ImageUploadThreadCounters, take_image_upload_thread_counters};
#[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
pub use upload::worker::upload_encoders_submitted;
#[cfg(not(target_arch = "wasm32"))]
pub use upload::worker::evict_image_uploader_by_key;
pub use upload::worker::ImageUploadGuard;
pub use upload::{
    UploadPrefixRejectReasons, UploadPrefixStats, is_unit_aligned_image,
    occluder_opaque_box_max_area,
};
pub use warm::WarmRenderer;

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub fn backdrop_blur_visible(instance: &Instance, viewport: (u32, u32)) -> bool {
    backdrop_blur::plan_region(instance, viewport).is_some()
}

/// Minimum rows a glyph atlas page texture starts or shrinks to (512 KiB): secondary pages
/// start here, `FillPass` pre-builds projections from here up to `ATLAS_SIZE`, and hidden empty
/// atlas shrinks reclaim page 0 down to this floor.
pub const ATLAS_START_ROWS: u32 = 256;

/// Initial rows for glyph atlas page 0 on the GPU (`256` rows = `512 KiB`, matching
/// [`ATLAS_START_ROWS`]). Power-of-two growth (`256 -> 512 -> 1024 -> 2048`) expands page 0 on
/// demand when dense views fill more rows, saving `1.5 MiB` of upfront Frame-1 VRAM and reducing
/// first-frame allocation cost across desktop, mobile, and web targets.
pub const ATLAS_PAGE0_START_ROWS: u32 = ATLAS_START_ROWS;

/// `RUNE_LOOP_CHECK=2` found a picture that differed from the whole frame's (`pixel_check`), so
/// the process's exit code is 3.
#[cfg(not(target_arch = "wasm32"))]
pub fn loop_pixel_check_failed() -> bool {
    #[cfg(any(feature = "partial-damage", test))]
    {
        pixel_check::failed()
    }
    #[cfg(not(any(feature = "partial-damage", test)))]
    {
        false
    }
}

/// The kinds the frame pass has a pipeline of its own for (`regen_dxbc` compiles each).
#[doc(hidden)]
pub const PINNED_KINDS: [u32; 3] = variant::PINNED;
#[doc(hidden)]
pub const DXBC_PINNED_KINDS: &[u32] = &variant::DXBC_PINNED_KINDS;

/// BLAKE3 of the WGSL the frame pass's pipeline pinned to `kind` compiles from
/// (`variant::pinned_wgsl`, `\r\n` read as `\n`).
#[doc(hidden)]
pub fn pinned_wgsl_blake3(kind: u32) -> Option<String> {
    variant::pinned_wgsl(kind).map(|wgsl| {
        // `wgsl` is owned: copy it only when it has a `\r` to normalize, else hash it as it is.
        let lf = if wgsl.contains('\r') { wgsl.replace("\r\n", "\n") } else { wgsl };
        rune_core::blake3::hash(lf.as_bytes()).to_hex().to_string()
    })
}

/// WGSL for clipping like Rune does: `sd_rounded`, `sd_slanted`, `ramp` and
/// `clip_alpha(p, clip, fade)`.
pub const CLIP_WGSL: &str = uber_wgsl::CLIP;

/// The WGSL the precompiled DX12 bytecode is compiled from (Windfoil's, CRLF read as LF), its
/// BLAKE3 and the hash of its pipeline layout.
#[cfg(target_os = "windows")]
#[doc(hidden)]
pub fn uber_shader_identity() -> (&'static str, &'static str, u64) {
    (
        variant::windfoil_wgsl(),
        uber_wgsl::windfoil_blake3(),
        variant::windfoil_abi_hash(),
    )
}

/// Where a compositor is asked to draw an effect slot (`Renderer::draw_range_with`).
pub struct EffectSite<'a> {
    pub index: u32,
    pub instance: &'a Instance,
    pub mark: u32,
    pub data: [f32; 4],
    pub scale: f32,
    pub opacity: f32,
    pub slant: f32,
    pub format: rune_gpu::TextureFormat,
    pub origin: [f32; 2],
    pub size: [u32; 2],
    pub scissor: [u32; 4],
    pub in_layer: bool,
    pub srgb_blend: bool,
    pub backdrop: Option<&'a rune_gpu::TextureView>,
    pub fade_stops: [f32; 2],
}

/// Called at each effect slot inside an open render pass.
pub type EffectHook<'h> = dyn FnMut(&mut rune_gpu::RenderPass<'_>, &EffectSite<'_>) + 'h;

/// Phase of an effect slot callback in `Renderer::draw_with_backdrop`,
/// `Renderer::encode_layers_with_backdrop`, and `Renderer::draw_target_range_with`.
pub enum EffectPhase<'a, 'p> {
    Backdrop(&'a mut rune_gpu::CommandEncoder),
    Draw(&'a mut rune_gpu::RenderPass<'p>),
}

/// Called at each effect slot across backdrop-copy and draw phases.
pub type EffectBackdropHook<'h> = dyn FnMut(EffectPhase<'_, '_>, &EffectSite<'_>) + 'h;

#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BatchBind {
    Image(usize),
    Glyph(usize),
}

macro_rules! def_renderer {
    ($_vis:vis) => {
        pub struct Renderer {
            #[doc(hidden)]
            pub effect_warm: layers_core::EffectWarmSlot,
            #[doc(hidden)]
            pub pinned_building: variant::PinnedState,
            #[doc(hidden)]
            pub element_shader_worker: element_shader::CompileWorker,
            #[doc(hidden)]
            pub lcd: variant::Lcd,
            #[cfg(not(target_arch = "wasm32"))]
            #[doc(hidden)]
            pub lcd_draining: draw::compact_glyph::WorkerDrain,
            #[doc(hidden)]
            pub compact_glyphs: draw::compact_glyph::CompactGlyphState,
            #[cfg(not(target_arch = "wasm32"))]
            #[doc(hidden)]
            pub compact_glyph_draining: draw::compact_glyph::WorkerDrain,
            #[doc(hidden)]
            pub first_frame_submitted: Arc<AtomicBool>,
            #[cfg(feature = "media")]
            #[doc(hidden)]
            pub surfaces: Option<Box<dyn surface_hooks::SurfaceRendererBackend>>,
            #[cfg(feature = "media")]
            #[doc(hidden)]
            pub surface_importer: Option<Box<dyn surface_hooks::SurfaceImporterBackend>>,
            #[cfg(feature = "media")]
            #[doc(hidden)]
            pub surfaces_building: Option<Box<dyn surface_hooks::SurfaceBuildingBackend>>,
            #[cfg(feature = "media")]
            #[doc(hidden)]
            pub surface_content_gen: u64,
            #[doc(hidden)]
            pub pipeline: rune_gpu::RenderPipeline,
            #[doc(hidden)]
            pub format: rune_gpu::TextureFormat,
            #[doc(hidden)]
            pub shader: Option<dxbc::Shaders>,
            #[doc(hidden)]
            pub layout: rune_gpu::PipelineLayout,
            #[doc(hidden)]
            pub vertex_entry: &'static str,
            #[doc(hidden)]
            pub uber_key: pipelines::cache::UberKey,
            #[cfg(not(target_arch = "wasm32"))]
            #[doc(hidden)]
            pub pipeline_cache: Option<pipelines::cache::WeakCache>,
            #[doc(hidden)]
            pub extra: Vec<(rune_gpu::TextureFormat, rune_gpu::RenderPipeline)>,
            #[doc(hidden)]
            pub bind_group: rune_gpu::BindGroup,
            #[doc(hidden)]
            pub bind_layout: rune_gpu::BindGroupLayout,
            #[doc(hidden)]
            pub globals: rune_staging::OwnedBuffer,
            #[doc(hidden)]
            pub spatial_buf: rune_staging::OwnedBuffer,
            #[doc(hidden)]
            pub atlas: rune_staging::OwnedTexture,
            #[doc(hidden)]
            pub uber: variant::Uber,
            #[doc(hidden)]
            pub pinned: Option<Vec<Option<rune_gpu::RenderPipeline>>>,
            #[doc(hidden)]
            pub pinned_extra: Vec<(rune_gpu::TextureFormat, Vec<Option<rune_gpu::RenderPipeline>>)>,
            #[doc(hidden)]
            pub kinds: Vec<RunKind>,
            #[doc(hidden)]
            pub lcd_frame: bool,
            #[doc(hidden)]
            pub frame_wake: Option<Arc<rune_core::live::Wake>>,
            #[doc(hidden)]
            pub stand_in: rune_staging::OwnedTexture,
            #[doc(hidden)]
            pub image_sampler: rune_gpu::Sampler,
            #[doc(hidden)]
            pub atlas_pages: Vec<(rune_staging::OwnedTexture, rune_gpu::BindGroup)>,
            #[doc(hidden)]
            pub images: Vec<Option<(upload::ImageSlotTexture, rune_gpu::BindGroup)>>,
            #[doc(hidden)]
            pub image_batches: Vec<(std::ops::Range<u32>, BatchBind)>,
            #[doc(hidden)]
            pub instances: rune_staging::GrowBuffer,
            #[cfg(any(test, feature = "test-hooks"))]
            #[doc(hidden)]
            pub compact_glyphs_enabled: bool,
            #[doc(hidden)]
            pub count: u32,
            #[doc(hidden)]
            pub span_run_policy: draw::SpanRunPolicy,
            #[doc(hidden)]
            pub ground: Option<draw::ground::GroundFill>,
            #[doc(hidden)]
            pub layers: layers_core::LayersCore,
            #[doc(hidden)]
            pub srgb_blend: bool,
            #[doc(hidden)]
            pub fade_stops: [f32; 2],
            #[doc(hidden)]
            pub effects: Vec<(u32, Instance)>,
            #[doc(hidden)]
            pub backdrops: Vec<Backdrop>,
            #[doc(hidden)]
            pub backdrop_used: bool,
            #[doc(hidden)]
            pub backdrop_blur: Option<Box<dyn layers_core::BackdropBlurBackend>>,
            #[doc(hidden)]
            pub breakers: breaker::Breakers,
            #[doc(hidden)]
            pub uber_check: shader_check::UberCheck,
            #[doc(hidden)]
            pub uber_check_seq: rune_core::machine::Seq,
            #[cfg(target_arch = "wasm32")]
            #[doc(hidden)]
            pub uber_check_wake: shader_check::WakeSlot,
            #[doc(hidden)]
            pub uploads: upload::Uploads,
            #[doc(hidden)]
            pub fills: std::sync::Mutex<Option<fill::PendingFills>>,
            #[doc(hidden)]
            pub device_key: DeviceKey,
            #[doc(hidden)]
            pub is_software_adapter: bool,
            #[doc(hidden)]
            pub cpu_atlas_fills: bool,
            #[doc(hidden)]
            pub allow_atlas_t2t_copy: bool,
            #[doc(hidden)]
            pub prefer_backdrop_blit: bool,
            #[doc(hidden)]
            pub supports_first_instance: bool,
            #[doc(hidden)]
            pub host_hooks: Option<Arc<dyn host::HostDeviceHooks>>,
            #[doc(hidden)]
            pub max_texture_dim: u32,
            #[doc(hidden)]
            pub clear_quad: std::sync::OnceLock<rune_staging::OwnedBuffer>,
            #[doc(hidden)]
            pub damage: std::sync::Mutex<damaged::DamageState>,
            #[doc(hidden)]
            pub layer_encode_passes: std::sync::atomic::AtomicU64,
            #[doc(hidden)]
            pub gpu_timer: Option<Box<gpu_timer::GpuTimestampRing>>,
            #[doc(hidden)]
            pub frame_draw_counters: gpu_timer::FrameDrawCounters,
        }
    };
}

def_renderer!(pub);

impl Renderer {
    #[inline]
    pub fn device_key(&self) -> DeviceKey {
        self.device_key
    }

    #[inline]
    pub(crate) fn first_frame_submitted(&self) -> bool {
        self.first_frame_submitted.load(std::sync::atomic::Ordering::Acquire)
    }

    /// Marks that the first frame has been submitted on this renderer (used when a secondary or
    /// overlay renderer encodes into a command buffer submitted by the primary renderer).
    #[inline]
    pub fn note_first_frame_submitted(&self) {
        self.first_frame_submitted.store(true, std::sync::atomic::Ordering::Release);
    }

    /// Total offscreen layer render passes encoded by this renderer.
    #[inline]
    pub fn layer_encode_passes(&self) -> u64 {
        self.layer_encode_passes.load(std::sync::atomic::Ordering::Relaxed)
    }

    #[doc(hidden)]
    #[inline]
    pub fn set_device_key(&mut self, key: DeviceKey) {
        #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))] let old = self.device_key.as_u64();
        self.device_key = key;
        #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))] self.move_disabled_compression_key(old, key.as_u64());
    }

    /// Whether this renderer runs on a software GPU adapter (`wgpu::DeviceType::Cpu`, e.g. WARP).
    #[doc(hidden)]
    #[inline]
    pub fn is_software_adapter(&self) -> bool {
        self.is_software_adapter
    }

    /// Whether this renderer rasterizes Windfoil glyph atlas masks on CPU instead of GPU `FillPass`
    /// (software adapters and legacy pre-27/Haswell Intel DX12 drivers).
    #[doc(hidden)]
    #[inline]
    pub fn uses_cpu_atlas_fills(&self) -> bool {
        self.cpu_atlas_fills
    }

    /// Whether this renderer allows `R8Unorm` texture-to-texture copies when growing or shrinking
    /// glyph atlas pages (disabled on legacy Gen7–Gen11 Intel iGPUs and Intel DX12 drivers `< 31.*`).
    #[doc(hidden)]
    #[inline]
    pub fn allows_atlas_t2t_copy(&self) -> bool {
        self.allow_atlas_t2t_copy
    }

    /// Whether this renderer keeps `OutlineStore` on `OutlineBacking::Cpu` so CPU fills and
    /// non-T2T-copy page-growth resends never lose settled Windfoil glyphs after `rest()`.
    #[inline]
    pub(crate) fn retains_cpu_outlines(&self) -> bool {
        self.cpu_atlas_fills || !self.allow_atlas_t2t_copy
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    #[inline]
    pub fn set_software_adapter_for_test(&mut self, software: bool) {
        self.is_software_adapter = software;
        self.cpu_atlas_fills = software;
    }

    #[doc(hidden)]
    #[inline]
    pub fn set_prefer_backdrop_blit(&mut self, prefer: bool) {
        self.prefer_backdrop_blit = prefer;
    }

    #[doc(hidden)]
    #[inline]
    pub fn supports_first_instance(&self) -> bool {
        self.supports_first_instance
    }

    #[doc(hidden)]
    #[inline]
    pub fn set_supports_first_instance(&mut self, supported: bool) {
        self.supports_first_instance = supported;
    }

    #[doc(hidden)]
    #[inline]
    pub fn retained_damage_policy(&self) -> damaged::RetainedDamagePolicy {
        damaged::lock(&self.damage).policy
    }

    #[doc(hidden)]
    #[inline]
    pub fn set_occlusion_disabled(&mut self, disabled: bool) {
        let before = self.uploads.occlusion.heap_bytes();
        self.uploads.occlusion.set_disabled(disabled);
        if self.uploads.occlusion.heap_bytes() != before {
            self.uploads.sync_gauge();
        }
    }

    #[doc(hidden)]
    #[inline]
    pub fn set_retained_damage_policy(&mut self, policy: damaged::RetainedDamagePolicy) {
        self.damage.get_mut().unwrap_or_else(|e| e.into_inner()).policy = policy;
        let disabled = policy.is_disabled();
        if disabled {
            self.release_damage_copy();
        }
        self.set_occlusion_disabled(disabled);
    }

    /// Test-only: enables or disables routing eligible gray-glyph runs through the `24 B` compact
    /// GPU stream (default `true`), for 0-LSB pixel-parity comparison against the `128 B` wide path.
    /// Forgets both the wide instance upload baseline and any compact gray-glyph GPU state so
    /// the next `prepare` repopulates both buffers cleanly from scratch.
    pub(crate) fn forget_instances(&mut self) {
        self.uploads.forget_instances();
        self.forget_compact_glyphs();
    }

    pub(crate) fn rotate_compact_glyphs(&mut self) {
        if let Some(cg) = self.compact_glyphs.active_mut() { cg.mark_force_recreate(); }
        #[cfg(not(any(feature = "uber-shaders", test)))]
        if let Some(s) = self.compact_glyphs.flat_shadows_slot_mut() { draw::flat_shadows::forget_slot(s, true); }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_hoist_disjoint_runs(&mut self, enabled: bool) {
        self.uploads.hoist_disjoint_runs = enabled;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn set_compact_glyphs_enabled(&mut self, enabled: bool) {
        if self.compact_glyphs_enabled != enabled {
            self.compact_glyphs_enabled = enabled;
            self.forget_instances();
        }
    }

    #[doc(hidden)]
    #[inline]
    pub fn set_host_hooks(&mut self, hooks: Option<Arc<dyn host::HostDeviceHooks>>) {
        self.host_hooks = hooks;
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)]
    #[inline]
    pub fn is_host_lost_or_terminal_failed(&self) -> bool {
        self.host_hooks
            .as_ref()
            .is_some_and(|h| h.is_lost_or_terminal_failed())
    }

    pub fn new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Renderer {
        Self::try_new(device, format).unwrap_or_else(|error| renderer_init_failed(&error))
    }

    pub fn try_new(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Result<Renderer, String> {
        Self::try_new_classified(device, format).map_err(Into::into)
    }

    pub fn try_new_classified(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) -> Result<Renderer, ShaderError> {
        Self::try_create(device, format, pipelines::starts_classic(device))
    }

    pub fn set_srgb_blend(&mut self, enabled: bool) {
        let old_layer_fmt = self.layer_format();
        self.srgb_blend = enabled;
        #[cfg(feature = "media")]
        if let Some(s) = &mut self.surfaces {
            s.set_srgb_blend(enabled);
        }
        if self.layer_format() != old_layer_fmt {
            self.invalidate_layer_format(old_layer_fmt);
        }
    }

    #[inline]
    pub fn layer_format(&self) -> rune_gpu::TextureFormat {
        if self.layers.secondary_hdr {
            rune_gpu::TextureFormat::Rgba16Float
        } else {
            layers_core::policy::format_for(self.format, self.srgb_blend)
        }
    }

    pub fn set_fade_stops(&mut self, stops: [f32; 2]) {
        self.fade_stops = stops;
    }

    #[doc(hidden)]
    pub fn set_element_shaders(&mut self, shaders: &[ElementShaderDraw]) {
        self.layers.pending_shaders.clear();
        self.layers.pending_shaders.extend_from_slice(shaders);
    }

    #[doc(hidden)]
    pub fn set_layer_masks(&mut self, masks: &[LayerMaskDraw]) {
        self.layers.pending_masks.clear();
        self.layers.pending_masks.extend_from_slice(masks);
    }

    #[doc(hidden)]
    pub fn set_layer_motion_blurs(&mut self, blurs: &[LayerMotionBlurDraw]) {
        self.layers.pending_motion_blurs.clear();
        self.layers.pending_motion_blurs.extend_from_slice(blurs);
    }

    #[doc(hidden)]
    pub fn set_layer_scroll_fade_blurs(&mut self, blurs: &[LayerScrollFadeBlurDraw]) {
        self.layers.pending_scroll_fade_blurs.clear();
        self.layers.pending_scroll_fade_blurs.extend_from_slice(blurs);
    }
    #[doc(hidden)]
    pub fn set_layer_drop_shadows(&mut self, shadows: &[LayerDropShadowDraw]) {
        self.layers.pending_drop_shadows.clear(); self.layers.pending_drop_shadows.extend_from_slice(shadows);
    }
    #[doc(hidden)]
    pub fn set_layer_render_effects(&mut self, effects: &[LayerRenderEffectDraw]) {
        if self.layers.pending_render_effects.as_slice() != effects {
            self.layers.pending_render_effects.clear();
            self.layers.pending_render_effects.extend_from_slice(effects);
        }
    }

    #[doc(hidden)]
    pub fn set_presence_blur_cohort(&mut self, cohort: &[layers::blur_atlas::BlurCohortSlot]) {
        self.layers.set_blur_cohort(cohort);
    }

    pub fn fade_stops(&self) -> [f32; 2] {
        self.fade_stops
    }

    #[doc(hidden)]
    pub fn new_classic(device: &rune_gpu::Device, format: rune_gpu::TextureFormat) -> Renderer {
        Self::try_new_classic(device, format).unwrap_or_else(|error| renderer_init_failed(&error))
    }

    #[doc(hidden)]
    pub fn try_new_classic(
        device: &rune_gpu::Device,
        format: rune_gpu::TextureFormat,
    ) -> Result<Renderer, String> {
        Self::try_create(device, format, true).map_err(Into::into)
    }

    /// Makes and drops the unfaded SIMD32 compact gray-glyph pipeline from WGSL, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_compact_glyph_unfaded(&self, device: &rune_gpu::Device) {
        drop(draw::compact_glyph::pipeline::compile_unfaded_wgsl_now(
            device,
            &self.bind_layout,
            self.format,
        ));
    }

    /// Makes and drops the unfaded SIMD32 compact LCD-glyph pipeline from WGSL, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_compact_glyph_lcd_unfaded(&self, device: &rune_gpu::Device) {
        drop(draw::compact_glyph::pipeline::compile_lcd_unfaded_wgsl_now(
            device,
            &self.bind_layout,
            self.format,
        ));
    }

    /// Makes and drops the single-source grayscale LCD fallback pipeline from WGSL, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_compact_glyph_lcd_gray(&self, device: &rune_gpu::Device) {
        drop(draw::compact_glyph::pipeline::compile_lcd_gray_wgsl_now(
            device,
            &self.bind_layout,
            self.format,
        ));
    }

    /// Makes and drops the fast clamped premultiplied `Kind::Image` pipeline from WGSL, for `regen_dxbc`.
    #[cfg(target_os = "windows")]
    #[doc(hidden)]
    pub fn make_image_fast(&self, device: &rune_gpu::Device) {
        let shader = dxbc::Shaders::from_wgsl(device, Some("image fast"), uber_wgsl::IMAGE_FAST);
        drop(Self::pipeline_with(
            device,
            &self.layout,
            &shader,
            self.format,
            "vs",
            "uber pinned image fast",
            blend_state(Blend::SourceOver),
        ));
    }

    /// Makes and drops the 5x4 color-matrix filtered backdrop composite pipeline from WGSL, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_backdrop_filter_composite(&self, device: &rune_gpu::Device) {
        ensure_fx_bootstrap();
        if let Some(h) = layers_core::fx_make_hooks() {
            (h.make_backdrop_filter_composite)(device, &self.bind_layout, self.format);
        }
    }

    /// Makes and drops the affine/perspective layer composite pipeline from WGSL, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_affine_layer(&self, device: &rune_gpu::Device) {
        ensure_fx_bootstrap();
        if let Some(h) = layers_core::fx_make_hooks() {
            (h.make_affine_layer)(device, &self.bind_layout, self.format);
        }
    }

    /// Makes and drops the linear-mask layer composite pipeline from WGSL, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_layer_mask(&self, device: &rune_gpu::Device) {
        ensure_fx_bootstrap();
        if let Some(h) = layers_core::fx_make_hooks() {
            (h.make_layer_mask)(device, &self.bind_layout, self.format);
        }
    }

    /// Makes and drops the `ScrollFade::blur` Pass 1 pipeline from WGSL, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_scroll_fade_blur_pass1(&self, device: &rune_gpu::Device) {
        ensure_fx_bootstrap();
        if let Some(h) = layers_core::fx_make_hooks() {
            (h.make_scroll_fade_blur_pass1)(device, self.layer_format());
        }
    }

    /// Makes and drops the `ScrollFade::blur` Pass 2 composite pipeline from WGSL, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_scroll_fade_blur_composite(&self, device: &rune_gpu::Device) {
        ensure_fx_bootstrap();
        if let Some(h) = layers_core::fx_make_hooks() {
            (h.make_scroll_fade_blur_composite)(device, &self.bind_layout, self.format);
        }
    }

    /// Makes and drops the drop-shadow `R8Unorm` alpha blur pipeline from WGSL, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_drop_shadow_alpha_blur(&self, device: &rune_gpu::Device) {
        ensure_fx_bootstrap();
        if let Some(h) = layers_core::fx_make_hooks() {
            (h.make_drop_shadow_alpha_blur)(device);
        }
    }

    /// Makes and drops the drop-shadow composite pipeline from WGSL, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_drop_shadow_composite(&self, device: &rune_gpu::Device) {
        ensure_fx_bootstrap();
        if let Some(h) = layers_core::fx_make_hooks() {
            (h.make_drop_shadow_composite)(device, &self.bind_layout, self.format);
        }
    }

    /// Makes and drops the inline leaf cutout pipeline from WGSL, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_cutout(&self, device: &rune_gpu::Device) {
        ensure_fx_bootstrap();
        if let Some(h) = layers_core::fx_make_hooks() {
            (h.make_cutout)(device, &self.bind_layout, self.format);
        }
    }

    /// Makes and drops the motion-blur layer composite pipeline from WGSL, for `regen_dxbc`.
    #[doc(hidden)]
    pub fn make_motion_blur(&self, device: &rune_gpu::Device) {
        ensure_fx_bootstrap();
        if let Some(h) = layers_core::fx_make_hooks() {
            (h.make_motion_blur)(device, &self.bind_layout, self.format);
        }
    }
}

#[doc(hidden)]
pub use layers_core::fx_hooks::{
    ensure_fx_bootstrap, register_fx_bootstrap, register_fx_bootstrap_loader,
};

/// Whether `RUNE_GPU_LOG` diagnostic stderr output is enabled (any value other than `"0"`).
/// Cached once in a `OnceLock` so disabled runs pay zero overhead on the hot path.
#[doc(hidden)]
#[inline]
pub fn gpu_log_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| rune_core::env::var_os("RUNE_GPU_LOG").is_some_and(|v| v != "0"))
}

#[cold]
#[inline(never)]
fn gpu_log_claim(fingerprint: u64) -> bool {
    use std::collections::HashSet;
    use std::sync::{Mutex, OnceLock};

    const MAX_DEDUP_KEYS: usize = 256;
    static SEEN: OnceLock<Mutex<HashSet<u64>>> = OnceLock::new();

    let seen = SEEN.get_or_init(|| Mutex::new(HashSet::new()));
    let mut guard = seen.lock().unwrap_or_else(|e| e.into_inner());
    guard.len() < MAX_DEDUP_KEYS && guard.insert(fingerprint)
}

/// Emits a `RUNE_GPU_LOG` diagnostic line to stderr at most once per distinct `key`
/// (up to a bounded cap of distinct keys), so steady-state animation frames do not flood
/// stderr with repeated identical fallback warnings.
#[doc(hidden)]
#[cold]
#[inline(never)]
pub fn gpu_log_fallback_once(key: impl std::hash::Hash, msg: impl FnOnce() -> String) {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::Hasher;

    if !gpu_log_enabled() {
        return;
    }
    let mut hasher = DefaultHasher::new();
    std::hash::Hash::hash(&key, &mut hasher);
    if gpu_log_claim(hasher.finish()) {
        rune_core::eprintln_lossy!("{} (further identical warnings suppressed)", msg());
    }
}

/// Out-of-line panic for [`Renderer::new`] and [`Renderer::new_classic`], so the formatting
/// machinery stays off both constructors.
#[cold]
#[inline(never)]
fn renderer_init_failed(error: &str) -> ! {
    panic!("{error}")
}

pub use rune_paint::corner_extent;

pub const CONTINUOUS_K: f32 = instance::shader_consts::CONTINUOUS_K;

/// Lazily installs the `rune-wgsl` runtime WGSL compiler hook table into `rune-gpu` across all
/// native backends when `wgsl-compiler` is enabled.
///
/// Called on custom-shader entry points so lean binaries backed solely by precompiled shader
/// archives never reference `rune-wgsl` and let Thin LTO dead-strip it completely. No-op when
/// `wgsl-compiler` is disabled.
#[inline]
pub fn register_wgsl_compiler() {
    #[cfg(feature = "wgsl-compiler")]
    rune_wgsl_gpu::install();
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod test_gpu;
