//! Function-pointer hook table bridging core inherent [`crate::Renderer`] methods in
//! `layers_core::fwd` to optional FX implementations (`layers`, `backdrop_blur`,
//! `effect_backdrop`, `effect_warm`).
//!
//! Construct via `#[allow(clippy::needless_update)]` and `..DEFAULT_RENDERER_FX_HOOKS` so
//! feature-gated fields never trigger `E0063` under feature unification.

#![forbid(unsafe_code)]
#![allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]

use rune_core::HashMap;
use std::ops::Range;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::{Arc, Mutex};

use rune_paint::ResidentTileEntry;
use rune_paint::backdrop_math::{BackdropFilterDraw, EffectBackdropDraw};
use rune_paint::effects_pod::{
    LayerDropShadowDraw, LayerMaskDraw, LayerMotionBlurDraw, LayerScrollFadeBlurDraw,
};

use crate::breaker;
use crate::element_shader::ElementShaderDraw;
use crate::layers_core::{LayerStats, PrewarmEffects};
use crate::residency::{GpuResourceUsage, LayerTally, OwnerResidency};
use crate::{
    ActivePass, Blend, EffectBackdropHook, EffectHook, GlyphAtlas, ImageAtlas, Instance, Renderer,
};

/// Companion hook table for caller-facing inherent [`Renderer`] methods backed by optional FX.
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct RendererFxHooks {
    pub set_backdrop_filters: fn(&mut Renderer, &[BackdropFilterDraw]),
    pub root_blur_occluded: fn(&Renderer, u32, bool) -> bool,
    pub has_backdrop_blur: fn(&Renderer) -> bool,
    pub has_backdrop_blur_at: fn(&Renderer, u32) -> bool,
    pub is_backdrop_blur_single_batch: fn(&Renderer) -> bool,
    pub backdrop_blur_pyramid_epoch: fn(&Renderer) -> Option<u64>,
    pub has_cached_backdrop_blur: fn(&Renderer, u32, rune_gpu::TextureFormat, u64) -> bool,
    #[cfg(any(test, feature = "test-hooks"))]
    pub backdrop_blur_encoded_passes: fn(&Renderer) -> u64,
    pub prepare_backdrop_blur: fn(
        &mut Renderer,
        &rune_gpu::Device,
        &rune_gpu::Queue,
        &[Instance],
        (u32, u32),
        bool,
        bool,
        bool,
    ),
    pub draw_backdrop_blur: fn(
        &Renderer,
        &mut ActivePass<'_, '_>,
        rune_gpu::TextureFormat,
        u32,
        &Instance,
        Option<usize>,
        u32,
    ),
    pub root_pass_clear_bits: fn(
        &Renderer,
        &rune_gpu::TextureView,
        &rune_gpu::LoadOp<rune_gpu::Color>,
        &Range<u32>,
        bool,
    ) -> Option<[u64; 4]>,
    pub whole_pass_cached_blur_epoch: fn(
        &Renderer,
        &rune_gpu::TextureView,
        rune_gpu::TextureFormat,
        &rune_gpu::LoadOp<rune_gpu::Color>,
        &Range<u32>,
        bool,
    ) -> Option<u64>,
    pub record_backdrop_blur_read: fn(&Renderer, &mut rune_gpu::CommandEncoder),
    pub set_effect_backdrops: fn(&mut Renderer, &[EffectBackdropDraw]),
    pub effect_backdrop_at: fn(&Renderer, u32) -> Option<&EffectBackdropDraw>,
    pub effect_backdrop_batch_at: fn(&Renderer, u32) -> Option<u32>,
    pub prepare_effect_backdrops: fn(&mut Renderer, &[Instance], (u32, u32)),
    pub warm_backdrop_blur_pipelines: fn(&mut Renderer, &rune_gpu::Device, bool),
    pub set_prewarm_effects_if_hooked: fn(&mut Renderer, PrewarmEffects),
    pub warm_effects: fn(&mut Renderer, &rune_gpu::Device),
    pub poll_effect_warm: fn(&mut Renderer),
    pub harvest_warmed_feature:
        fn(&mut Renderer, &rune_gpu::Device, breaker::Feature) -> Option<breaker::Verdict>,
    #[cfg(not(target_arch = "wasm32"))]
    pub try_harvest_warmed_blur_atlas: fn(&mut Renderer, &rune_gpu::Device) -> bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub bench_trigger_effect_warm: fn(&mut Renderer, &rune_gpu::Device),
    pub web_async_prewarm_effects: fn(&Renderer) -> PrewarmEffects,
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub has_active_effect_warm_worker: fn(&Renderer) -> bool,
    #[cfg(not(target_arch = "wasm32"))]
    pub built_effects: fn(&Renderer) -> PrewarmEffects,
    #[cfg(not(target_arch = "wasm32"))]
    pub maybe_drop_startup_shader_modules: fn(&mut Renderer, &rune_gpu::Device),
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    pub wait_effect_warm: fn(&mut Renderer),
    pub set_prewarm_effects: fn(&mut Renderer, PrewarmEffects),
    pub prewarm_effects: fn(&Renderer) -> PrewarmEffects,
    #[cfg(not(target_arch = "wasm32"))]
    pub bench_wait_effect_warm: fn(&mut Renderer),
    #[cfg(not(target_arch = "wasm32"))]
    pub bench_wait_pinned: fn(&mut Renderer),
    #[cfg(not(target_arch = "wasm32"))]
    pub bench_effect_warm_timing: fn(&Renderer) -> Arc<Mutex<Option<(f64, f64)>>>,
    #[cfg(not(target_arch = "wasm32"))]
    pub bench_calibrate_cpu_clock: fn(),
    pub isolates: fn(&Renderer, usize) -> bool,
    pub add_layer_format: fn(&mut Renderer, &rune_gpu::Device, rune_gpu::TextureFormat),
    pub blur_passes: fn(&Renderer) -> usize,
    pub layer_parent_key: fn(&Renderer, Option<usize>) -> Option<(u64, u32)>,
    pub layer_blend: fn(&Renderer, Option<usize>) -> Blend,
    #[cfg(feature = "media")]
    pub position_layer_surfaces: fn(&Renderer, &rune_gpu::Queue),
    pub rebind_layers: fn(&mut Renderer, &rune_gpu::Device),
    pub rebind_active_composites: fn(&mut Renderer, &rune_gpu::Device),
    pub rebind_spare_targets_for_shrink: fn(&mut Renderer, &rune_gpu::Device),
    pub trim_layer_slabs: fn(&mut Renderer),
    pub refresh_layer_bindings: fn(&mut Renderer, &rune_gpu::Device),
    pub encode_layers: fn(&Renderer, &mut rune_gpu::CommandEncoder),
    pub encode_layers_with: fn(&Renderer, &mut rune_gpu::CommandEncoder, &mut EffectHook<'_>),
    pub encode_layers_with_backdrop:
        fn(&Renderer, &mut rune_gpu::CommandEncoder, &mut EffectBackdropHook<'_>),
    pub effect_target: fn(&Renderer, u32) -> Option<(Option<usize>, Option<[f32; 4]>)>,
    pub layer_has_shader: fn(&Renderer, Option<usize>) -> bool,
    pub target_frame: fn(&Renderer, Option<usize>) -> ([f32; 2], [u32; 2]),
    pub encode_layers_timed: fn(
        &Renderer,
        &mut rune_gpu::CommandEncoder,
        Option<&rune_gpu::RenderPassTimestampWrites<'_>>,
        &mut EffectBackdropHook<'_>,
    ),
    pub encode_layers_timed_inner: fn(
        &Renderer,
        &mut rune_gpu::CommandEncoder,
        Option<&rune_gpu::RenderPassTimestampWrites<'_>>,
        &mut EffectBackdropHook<'_>,
    ) -> bool,
    pub encode_layers_timed_for_rects: fn(
        &Renderer,
        &mut rune_gpu::CommandEncoder,
        Option<&rune_gpu::RenderPassTimestampWrites<'_>>,
        &mut EffectBackdropHook<'_>,
        Option<&[[u32; 4]]>,
    ) -> bool,
    pub layer_composite_pipeline:
        fn(&Renderer, rune_gpu::TextureFormat) -> &rune_gpu::RenderPipeline,
    pub capture_replay_layers:
        fn(&Renderer, rune_gpu::TextureFormat) -> Option<Vec<crate::draw::replay::ReplayLayerEntry>>,
    pub draw_layer_range: fn(
        &Renderer,
        &mut ActivePass<'_, '_>,
        rune_gpu::TextureFormat,
        Range<u32>,
        Option<usize>,
        &mut EffectBackdropHook<'_>,
    ),
    pub validate_layer_range: fn(&Renderer, &Range<u32>),
    pub draw_culled_layer_runs: fn(
        &Renderer,
        &mut ActivePass<'_, '_>,
        rune_gpu::TextureFormat,
        &[Range<u32>],
        &mut EffectBackdropHook<'_>,
        &mut Vec<usize>,
    ),
    pub drop_layer_pipelines: fn(&mut Renderer, bool),
    pub drop_layer_blur: fn(&mut Renderer),
    pub prepare_frame_layers: fn(
        &mut Renderer,
        &rune_gpu::Device,
        &rune_gpu::Queue,
        &[Instance],
        (u32, u32),
        &rune_staging::Staging,
        &mut dyn GlyphAtlas,
        bool,
        bool,
        Option<usize>,
        bool,
        u64,
    ),
    #[cfg(any(test, feature = "test-hooks"))]
    pub prepare_layers:
        fn(&mut Renderer, &rune_gpu::Device, &rune_gpu::Queue, &[Instance], (u32, u32)),
    pub prepare_layers_inner:
        fn(&mut Renderer, &rune_gpu::Device, &rune_gpu::Queue, &[Instance], (u32, u32), bool),
    pub prepare_layer_shader_impl:
        fn(&mut Renderer, &rune_gpu::Device, &rune_staging::Staging, usize, usize, [f32; 4]),
    pub check_layer_shaders_impl: fn(&mut Renderer, &rune_gpu::Device),
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
    pub precheck_layer_features: fn(&mut Renderer, &rune_gpu::Device, &[Instance]),
    pub set_cache_budget: fn(&mut Renderer, u64),
    pub cache_budget: fn(&Renderer) -> u64,
    #[cfg(any(
        target_os = "linux",
        target_os = "windows",
        any(test, feature = "test-hooks")
    ))]
    pub clear_layer_cache_tags: fn(&mut Renderer),
    pub invalidate_layer_format: fn(&mut Renderer, rune_gpu::TextureFormat),
    #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
    pub report_pools: fn(&Renderer),
    pub backdrop_frame: fn(&Renderer, (u32, u32), bool) -> ([u32; 2], [u32; 2]),
    pub prepare_backdrops: fn(&mut Renderer, &rune_gpu::Device, (u32, u32), bool),
    pub give_back: fn(&mut Renderer, bool, &mut HashMap<u64, u64>, &ImageAtlas) -> bool,
    #[cfg(any(test, feature = "test-hooks"))]
    pub give_back_evicting_active: fn(&mut Renderer, &mut HashMap<u64, u64>, &ImageAtlas) -> bool,
    #[cfg(target_os = "windows")]
    pub clear_dx12_shader_cache: fn(&rune_gpu::Device) -> usize,
    pub drop_shader_modules: fn(&mut Renderer),
    #[cfg(not(target_arch = "wasm32"))]
    pub release_pipeline_cache: fn(&mut Renderer),
    pub trim_unused: fn(&mut Renderer, &mut HashMap<u64, u64>, &ImageAtlas),
    pub trim_uploads: fn(&Renderer),
    pub has_oversized_uploads_in_flight: fn(&Renderer) -> bool,
    #[cfg(any(test, feature = "test-hooks"))]
    pub spare_layers: fn(&Renderer) -> usize,
    pub sync_resident_caches: fn(&Renderer, &mut HashMap<u64, u64>),
    pub layer_stats: fn(&Renderer) -> LayerStats,
    pub collect_layer_and_blur_residency: fn(&Renderer, &mut OwnerResidency, &mut OwnerResidency),
    pub collect_layer_surface_residency: fn(&Renderer, &mut LayerTally<'_>, &mut OwnerResidency),
    pub collect_layer_gpu_resources: fn(&Renderer, &mut GpuResourceUsage),
    pub maybe_expire_aged_spares: fn(&mut Renderer, &rune_gpu::Device) -> bool,
    pub tick_retained_age_and_expire_spares: fn(&mut Renderer, &rune_gpu::Device),
    pub trim_spare_to_warm: fn(&mut Renderer),
    pub sync_staging_cpu_gauge: fn(&Renderer),
    pub sync_layers_and_staging_gauges: fn(&mut Renderer),
    pub sync_effect_slices: fn(
        &mut Renderer,
        &[ElementShaderDraw],
        &[LayerMaskDraw],
        &[LayerMotionBlurDraw],
        &[LayerScrollFadeBlurDraw],
        &[LayerDropShadowDraw],
        &[BackdropFilterDraw],
    ),
    pub can_keep_unchanged_layers: fn(&Renderer, usize, (u32, u32), &rune_staging::Staging) -> bool,
    pub record_tiled_layer_reads: fn(&Renderer, &mut rune_gpu::CommandEncoder),
    pub has_pending_tile_renders: fn(&Renderer) -> bool,
    pub sync_resident_cache_tiles: fn(&mut Renderer, &mut HashMap<u64, ResidentTileEntry>),
    pub ensure_cutout_format: fn(&mut Renderer, &rune_gpu::Device, rune_gpu::TextureFormat),
    pub try_install_warmed_backdrop_blur:
        fn(&mut Renderer, &rune_gpu::Device, rune_gpu::TextureFormat),
    pub backdrop_blur_active: fn() -> bool,
    pub layer_shader_effects_active: fn() -> bool,
}
