//! Concrete [`RendererFxHooks`] and [`FxMakeHooks`] table constructors for the FX compositor,
//! registered strictly before [`crate::layers_core::FxBootstrap`] inside
//! [`super::hooks::install_fx_bootstrap`] without eagerly activating any lazy effect hook.
//!
//! Every [`RendererFxHooks`] entry binds the crate-local `*FxExt` trait via explicit UFCS
//! (never inherent `Renderer::*`, which dispatches through `layers_core::fwd`) and uses
//! `..DEFAULT_*` FRU syntax.

#![forbid(unsafe_code)]

use super::fx_ext;
use crate::layers_core::fx_hooks::{
    DEFAULT_FX_MAKE_HOOKS, DEFAULT_RENDERER_FX_HOOKS, FxMakeHooks, RendererFxHooks,
};
use crate::{Renderer, backdrop_blur, layer_blur};

#[cfg(not(target_arch = "wasm32"))]
fn try_install_warmed_backdrop_blur(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    layer_fmt: rune_gpu::TextureFormat,
) {
    if let Some(warmed) =
        <Renderer as fx_ext::EffectWarmHooks2FxExt>::harvest_warmed_backdrop_blur(renderer)
        && warmed.format == layer_fmt
    {
        renderer.backdrop_blur = backdrop_blur::hooks::from_warmed(device, warmed);
    }
}

pub(super) fn renderer_fx_hooks_table() -> RendererFxHooks {
    #[allow(clippy::needless_update)]
    RendererFxHooks {
        set_backdrop_filters: <Renderer as fx_ext::BackdropBlurDrawFxExt>::set_backdrop_filters,
        root_blur_occluded: <Renderer as fx_ext::BackdropBlurDrawFxExt>::root_blur_occluded,
        has_backdrop_blur: <Renderer as fx_ext::BackdropBlurDrawFxExt>::has_backdrop_blur,
        has_backdrop_blur_at: <Renderer as fx_ext::BackdropBlurDrawFxExt>::has_backdrop_blur_at,
        is_backdrop_blur_single_batch:
            <Renderer as fx_ext::BackdropBlurDrawFxExt>::is_backdrop_blur_single_batch,
        backdrop_blur_pyramid_epoch:
            <Renderer as fx_ext::BackdropBlurDrawFxExt>::backdrop_blur_pyramid_epoch,
        has_cached_backdrop_blur:
            <Renderer as fx_ext::BackdropBlurDrawFxExt>::has_cached_backdrop_blur,
        #[cfg(any(test, feature = "test-hooks"))]
        backdrop_blur_encoded_passes:
            <Renderer as fx_ext::BackdropBlurDrawFxExt>::backdrop_blur_encoded_passes,
        prepare_backdrop_blur: <Renderer as fx_ext::BackdropBlurDrawFxExt>::prepare_backdrop_blur,
        draw_backdrop_blur: <Renderer as fx_ext::BackdropBlurDrawFxExt>::draw_backdrop_blur,
        root_pass_clear_bits: <Renderer as fx_ext::BackdropBlurPrefixFxExt>::root_pass_clear_bits,
        whole_pass_cached_blur_epoch:
            <Renderer as fx_ext::BackdropBlurPrefixFxExt>::whole_pass_cached_blur_epoch,
        record_backdrop_blur_read:
            <Renderer as fx_ext::BackdropBlurPrefixFxExt>::record_backdrop_blur_read,
        set_effect_backdrops: <Renderer as fx_ext::EffectBackdropFxExt>::set_effect_backdrops,
        effect_backdrop_at: <Renderer as fx_ext::EffectBackdropFxExt>::effect_backdrop_at,
        effect_backdrop_batch_at:
            <Renderer as fx_ext::EffectBackdropFxExt>::effect_backdrop_batch_at,
        prepare_effect_backdrops:
            <Renderer as fx_ext::EffectBackdropFxExt>::prepare_effect_backdrops,
        warm_backdrop_blur_pipelines:
            <Renderer as fx_ext::EffectWarmFxExt>::warm_backdrop_blur_pipelines,
        set_prewarm_effects_if_hooked:
            <Renderer as fx_ext::EffectWarmHooksFxExt>::set_prewarm_effects_if_hooked,
        #[cfg(not(target_arch = "wasm32"))]
        warm_effects: <Renderer as fx_ext::EffectWarmHooks2FxExt>::warm_effects,
        #[cfg(target_arch = "wasm32")]
        warm_effects: <Renderer as fx_ext::EffectWarmWorkerFxExt>::warm_effects,
        #[cfg(not(target_arch = "wasm32"))]
        poll_effect_warm: <Renderer as fx_ext::EffectWarmHooks2FxExt>::poll_effect_warm,
        #[cfg(target_arch = "wasm32")]
        poll_effect_warm: <Renderer as fx_ext::EffectWarmWorkerFxExt>::poll_effect_warm,
        #[cfg(not(target_arch = "wasm32"))]
        harvest_warmed_feature: <Renderer as fx_ext::EffectWarmHooks2FxExt>::harvest_warmed_feature,
        #[cfg(target_arch = "wasm32")]
        harvest_warmed_feature: <Renderer as fx_ext::EffectWarmWorkerFxExt>::harvest_warmed_feature,
        #[cfg(not(target_arch = "wasm32"))]
        try_harvest_warmed_blur_atlas:
            <Renderer as fx_ext::EffectWarmHooks2FxExt>::try_harvest_warmed_blur_atlas,
        #[cfg(not(target_arch = "wasm32"))]
        bench_trigger_effect_warm:
            <Renderer as fx_ext::EffectWarmHooks2FxExt>::bench_trigger_effect_warm,
        web_async_prewarm_effects:
            <Renderer as fx_ext::EffectWarmWebFxExt>::web_async_prewarm_effects,
        #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
        has_active_effect_warm_worker:
            <Renderer as fx_ext::EffectWarmWorkerFxExt>::has_active_effect_warm_worker,
        #[cfg(not(target_arch = "wasm32"))]
        built_effects: <Renderer as fx_ext::EffectWarmWorkerFxExt>::built_effects,
        #[cfg(not(target_arch = "wasm32"))]
        maybe_drop_startup_shader_modules:
            <Renderer as fx_ext::EffectWarmWorkerFxExt>::maybe_drop_startup_shader_modules,
        #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
        wait_effect_warm: <Renderer as fx_ext::EffectWarmWorkerFxExt>::wait_effect_warm,
        set_prewarm_effects: |r, e| {
            <Renderer as fx_ext::EffectWarmWorkerFxExt>::set_prewarm_effects(r, e)
        },
        prewarm_effects: <Renderer as fx_ext::EffectWarmWorkerFxExt>::prewarm_effects,
        #[cfg(not(target_arch = "wasm32"))]
        bench_wait_effect_warm: <Renderer as fx_ext::EffectWarmWorkerFxExt>::bench_wait_effect_warm,
        #[cfg(not(target_arch = "wasm32"))]
        bench_wait_pinned: <Renderer as fx_ext::EffectWarmWorkerFxExt>::bench_wait_pinned,
        #[cfg(not(target_arch = "wasm32"))]
        bench_effect_warm_timing:
            <Renderer as fx_ext::EffectWarmWorkerFxExt>::bench_effect_warm_timing,
        #[cfg(not(target_arch = "wasm32"))]
        bench_calibrate_cpu_clock:
            <Renderer as fx_ext::EffectWarmWorkerFxExt>::bench_calibrate_cpu_clock,
        isolates: <Renderer as fx_ext::LayersFxExt>::isolates,
        add_layer_format: <Renderer as fx_ext::LayersFxExt>::add_layer_format,
        blur_passes: <Renderer as fx_ext::LayersFxExt>::blur_passes,
        layer_parent_key: <Renderer as fx_ext::LayersFxExt>::layer_parent_key,
        layer_blend: <Renderer as fx_ext::LayersFxExt>::layer_blend,
        #[cfg(feature = "media")]
        position_layer_surfaces: <Renderer as fx_ext::LayersFxExt>::position_layer_surfaces,
        rebind_layers: <Renderer as fx_ext::LayersBindingsRebindFxExt>::rebind_layers,
        rebind_active_composites:
            <Renderer as fx_ext::LayersBindingsRebindFxExt>::rebind_active_composites,
        rebind_spare_targets_for_shrink:
            <Renderer as fx_ext::LayersBindingsRebindFxExt>::rebind_spare_targets_for_shrink,
        trim_layer_slabs: <Renderer as fx_ext::LayersBindingsRebindFxExt>::trim_layer_slabs,
        refresh_layer_bindings:
            <Renderer as fx_ext::LayersBindingsRebindFxExt>::refresh_layer_bindings,
        encode_layers: <Renderer as fx_ext::LayersEncodeFxExt>::encode_layers,
        encode_layers_with: <Renderer as fx_ext::LayersEncodeFxExt>::encode_layers_with,
        encode_layers_with_backdrop:
            <Renderer as fx_ext::LayersEncodeFxExt>::encode_layers_with_backdrop,
        effect_target: <Renderer as fx_ext::LayersEncodeFxExt>::effect_target,
        layer_has_shader: <Renderer as fx_ext::LayersEncodeFxExt>::layer_has_shader,
        target_frame: <Renderer as fx_ext::LayersEncodeFxExt>::target_frame,
        encode_layers_timed: <Renderer as fx_ext::LayersEncodeFxExt>::encode_layers_timed,
        encode_layers_timed_inner:
            <Renderer as fx_ext::LayersEncodeFxExt>::encode_layers_timed_inner,
        encode_layers_timed_for_rects:
            <Renderer as fx_ext::LayersEncodeFxExt>::encode_layers_timed_for_rects,
        layer_composite_pipeline: <Renderer as fx_ext::LayersEncodeFxExt>::layer_composite_pipeline,
        capture_replay_layers: super::descriptor::capture_replay_layers,
        draw_layer_range: <Renderer as fx_ext::LayersEncodeFxExt>::draw_layer_range,
        validate_layer_range: <Renderer as fx_ext::LayersEncodeFxExt>::validate_layer_range,
        draw_culled_layer_runs: <Renderer as fx_ext::LayersEncodeFxExt>::draw_culled_layer_runs,
        drop_layer_pipelines: <Renderer as fx_ext::LayersHooksFxExt>::drop_layer_pipelines,
        drop_layer_blur: <Renderer as fx_ext::LayersHooksFxExt>::drop_layer_blur,
        prepare_frame_layers: <Renderer as fx_ext::LayersPrepareFxExt>::prepare_frame_layers,
        #[cfg(any(test, feature = "test-hooks"))]
        prepare_layers: <Renderer as fx_ext::LayersPrepareFxExt>::prepare_layers,
        prepare_layers_inner: <Renderer as fx_ext::LayersPrepareFxExt>::prepare_layers_inner,
        prepare_layer_shader_impl:
            <Renderer as fx_ext::LayersPrepareFxExt>::prepare_layer_shader_impl,
        check_layer_shaders_impl:
            <Renderer as fx_ext::LayersPrepareFxExt>::check_layer_shaders_impl,
        #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
        precheck_layer_features: <Renderer as fx_ext::LayersPrepareFxExt>::precheck_layer_features,
        set_cache_budget: <Renderer as fx_ext::LayersRestFxExt>::set_cache_budget,
        cache_budget: <Renderer as fx_ext::LayersRestFxExt>::cache_budget,
        #[cfg(any(
            target_os = "linux",
            target_os = "windows",
            any(test, feature = "test-hooks")
        ))]
        clear_layer_cache_tags: <Renderer as fx_ext::LayersRestFxExt>::clear_layer_cache_tags,
        invalidate_layer_format: <Renderer as fx_ext::LayersRestFxExt>::invalidate_layer_format,
        #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
        report_pools: <Renderer as fx_ext::LayersRestFxExt>::report_pools,
        backdrop_frame: <Renderer as fx_ext::LayersRestFxExt>::backdrop_frame,
        prepare_backdrops: <Renderer as fx_ext::LayersRestFxExt>::prepare_backdrops,
        give_back: <Renderer as fx_ext::LayersRestFxExt>::give_back,
        #[cfg(any(test, feature = "test-hooks"))]
        give_back_evicting_active: <Renderer as fx_ext::LayersRestFxExt>::give_back_evicting_active,
        #[cfg(target_os = "windows")]
        clear_dx12_shader_cache: <Renderer as fx_ext::LayersRestFxExt>::clear_dx12_shader_cache,
        drop_shader_modules: <Renderer as fx_ext::LayersRestFxExt>::drop_shader_modules,
        #[cfg(not(target_arch = "wasm32"))]
        release_pipeline_cache: <Renderer as fx_ext::LayersRestFxExt>::release_pipeline_cache,
        trim_unused: <Renderer as fx_ext::LayersRestFxExt>::trim_unused,
        trim_uploads: <Renderer as fx_ext::LayersRestFxExt>::trim_uploads,
        has_oversized_uploads_in_flight:
            <Renderer as fx_ext::LayersRestFxExt>::has_oversized_uploads_in_flight,
        #[cfg(any(test, feature = "test-hooks"))]
        spare_layers: <Renderer as fx_ext::LayersRestFxExt>::spare_layers,
        sync_resident_caches: <Renderer as fx_ext::LayersRestFxExt>::sync_resident_caches,
        layer_stats: <Renderer as fx_ext::LayersRestFxExt>::layer_stats,
        collect_layer_and_blur_residency:
            <Renderer as fx_ext::LayersRestResidencyFxExt>::collect_layer_and_blur_residency,
        collect_layer_surface_residency:
            <Renderer as fx_ext::LayersRestResidencyFxExt>::collect_layer_surface_residency,
        collect_layer_gpu_resources:
            <Renderer as fx_ext::LayersRestResidencyFxExt>::collect_layer_gpu_resources,
        maybe_expire_aged_spares:
            <Renderer as fx_ext::LayersRestSpareFxExt>::maybe_expire_aged_spares,
        tick_retained_age_and_expire_spares:
            <Renderer as fx_ext::LayersRestSpareFxExt>::tick_retained_age_and_expire_spares,
        trim_spare_to_warm: <Renderer as fx_ext::LayersRestSpareFxExt>::trim_spare_to_warm,
        sync_staging_cpu_gauge: <Renderer as fx_ext::LayersRestSpareFxExt>::sync_staging_cpu_gauge,
        sync_layers_and_staging_gauges:
            <Renderer as fx_ext::LayersRestSpareFxExt>::sync_layers_and_staging_gauges,
        sync_effect_slices: <Renderer as fx_ext::LayersScanFxExt>::sync_effect_slices,
        can_keep_unchanged_layers:
            <Renderer as fx_ext::LayersScanKeepFxExt>::can_keep_unchanged_layers,
        record_tiled_layer_reads:
            <Renderer as fx_ext::LayersTilesGpuFxExt>::record_tiled_layer_reads,
        has_pending_tile_renders:
            <Renderer as fx_ext::LayersTilesGpuFxExt>::has_pending_tile_renders,
        sync_resident_cache_tiles:
            <Renderer as fx_ext::LayersTilesGpuFxExt>::sync_resident_cache_tiles,
        ensure_cutout_format: super::hooks::ensure_cutout_format,
        #[cfg(not(target_arch = "wasm32"))]
        try_install_warmed_backdrop_blur,
        backdrop_blur_active: || backdrop_blur::hooks::get().is_some(),
        layer_shader_effects_active: || super::hooks::shader_effects().is_some(),
        ..DEFAULT_RENDERER_FX_HOOKS
    }
}

pub(super) fn fx_make_hooks_table() -> FxMakeHooks {
    #[allow(clippy::needless_update)]
    FxMakeHooks {
        make_backdrop_filter_composite: |d, l, f| {
            rune_gpu::register_effects_metallib();
            backdrop_blur::filter::compile_wgsl_now(d, l, f);
        },
        make_affine_layer: |d, l, f| {
            rune_gpu::register_effects_metallib();
            super::affine::compile_wgsl_now(d, l, f);
        },
        make_layer_mask: |d, l, f| {
            rune_gpu::register_effects_metallib();
            super::mask::compile_wgsl_now(d, l, f);
        },
        make_scroll_fade_blur_pass1: |d, f| {
            rune_gpu::register_effects_metallib();
            super::scroll_fade_blur::compile_pass1_wgsl_now(d, f);
        },
        make_scroll_fade_blur_composite: |d, l, f| {
            rune_gpu::register_effects_metallib();
            super::scroll_fade_blur::compile_composite_wgsl_now(d, l, f);
        },
        make_drop_shadow_alpha_blur: |d| {
            rune_gpu::register_effects_metallib();
            super::drop_shadow::compile_blur_wgsl_now(d);
        },
        make_drop_shadow_composite: |d, l, f| {
            rune_gpu::register_effects_metallib();
            super::drop_shadow::compile_composite_wgsl_now(d, l, f);
        },
        make_cutout: |d, l, f| {
            rune_gpu::register_effects_metallib();
            super::cutout::compile_wgsl_now(d, l, f);
        },
        make_motion_blur: |d, l, f| {
            rune_gpu::register_effects_metallib();
            super::motion_blur::compile_wgsl_now(d, l, f);
        },
        make_backdrop_blur: |d, l, k, lf, f| {
            backdrop_blur::BackdropBlur::new(d, l, k, lf).ensure_composite(d, f);
        },
        make_backdrop_filter: |d, l, k, f| {
            let mut filter = backdrop_blur::filter::BackdropFilterGpu::new(d, l, k);
            filter.ensure_composite(d, f);
        },
        make_blur_atlas: |d, l, k, lf, f| {
            rune_gpu::register_effects_metallib();
            let mut p = super::blur_atlas::BlurAtlasPipelines::new_with_key(d, l, k);
            p.ensure_blur(d, lf);
            p.ensure_for_format(d, f);
            p.ensure_for_format(d, lf);
        },
        make_layer_blur: |d, lf| {
            drop(layer_blur::Pipeline::new(d, lf));
        },
        make_layer_effects_builtins,
        #[cfg(any(
            target_os = "android",
            target_os = "linux",
            target_os = "macos",
            target_os = "windows",
            all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")),
        ))]
        fx_shader_sources: || {
            #[cfg(any(feature = "uber-shaders", test))]
            {
                &crate::fx_wgsl::SHADER_SOURCES
            }
            #[cfg(not(any(feature = "uber-shaders", test)))]
            {
                &[]
            }
        },
        #[cfg(any(test, feature = "test-hooks"))]
        init_test_fx_slots: |ew, layers| {
            use super::LayersFxStateExt as _;
            use crate::effect_warm::EffectWarmSlotFxExt as _;
            let _ = ew.state_or_init();
            let _ = layers.fx_state_or_init();
        },
        ..DEFAULT_FX_MAKE_HOOKS
    }
}

fn make_layer_effects_builtins(
    device: &rune_gpu::Device,
    bind_layout: &rune_gpu::BindGroupLayout,
    uber_key: crate::pipelines::cache::UberKey,
    layer_format: rune_gpu::TextureFormat,
    format: rune_gpu::TextureFormat,
    include_drop_shadow_blur: bool,
) {
    let mut ds =
        super::drop_shadow::DropShadowPipelines::new_with_key(device, bind_layout, Some(uber_key));
    if include_drop_shadow_blur {
        ds.ensure_blur_pipeline(device);
    }
    ds.ensure_for_format(device, format);
    let mut sfb =
        super::scroll_fade_blur::ScrollFadeBlurPipelines::new(device, bind_layout, uber_key);
    sfb.ensure_pass1(device, layer_format);
    sfb.ensure_for_format(device, format);
    let mut mask = super::mask::MaskPipelines::new(device, bind_layout, uber_key);
    mask.ensure_for_format(device, format);
    let mut affine = super::affine::AffinePipelines::new(device, bind_layout, uber_key);
    affine.ensure_for_format(device, format);
    let mut cutout =
        super::cutout::InlineCutoutPipelines::new_with_key(device, bind_layout, Some(uber_key));
    cutout.ensure_for_format(device, format);
    let mut mb =
        super::motion_blur::MotionBlurPipelines::new_with_key(device, bind_layout, Some(uber_key));
    mb.ensure_for_format(device, format);
}
