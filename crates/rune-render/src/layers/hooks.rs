//! Lazy `OnceLock` dispatch tables for offscreen layers:
//! - `LAYER_EFFECTS_HOOK` ([`register_layer_isolation`]): plain isolation, `PlusLighter`, blend
//!   modes, tiled/retained caches, pool trims, and rebinding — zero dependency on `effects_*`
//!   shader archives so interactive flat apps that only trigger default opacity mount/unmount
//!   fades can dead-strip `EFFECTS_ARCHIVE`.
//! - `LAYER_SHADER_EFFECTS_HOOK` ([`register_layer_shader_effects`], implied by
//!   [`register_layer_effects`]): shader-backed layer passes (`layer_blur`, `blur_atlas`,
//!   `affine`, `mask`, `cutout`, `drop_shadow`, `motion_blur`, `scroll_fade_blur`) plus
//!   `rune_gpu::register_effects_metallib()`.
//!
//! Plain flat frames (`hello-lean`, `launch-floor`) register neither hook, so Thin LTO / Fat LTO
//! folds both `OnceLock::get()` loads to `None` and dead-strips the offscreen layer planner,
//! encoder, pools, and shaders cleanly while preserving 100% `Renderer` API and struct-layout
//! compatibility.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::OnceLock;

use super::bindings::PageBindings;
use super::{Layers, LayersFxSlotExt as _};
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks")))]
use crate::breaker;
use crate::layer_blur;
use crate::{ActivePass, EffectBackdropHook, GlyphAtlas, Instance, Renderer, backdrop_blur};

/// Dispatch table for isolation-only offscreen layer passes, pool trims, and lifecycle hooks.
#[allow(clippy::type_complexity)]
pub(crate) struct LayerEffectsHooks {
    pub(crate) prepare_frame_layers: fn(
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
    pub(crate) prepare_layers_inner:
        fn(&mut Renderer, &rune_gpu::Device, &rune_gpu::Queue, &[Instance], (u32, u32), bool),
    pub(crate) encode_layers_timed_for_rects: fn(
        &Renderer,
        &mut rune_gpu::CommandEncoder,
        Option<&rune_gpu::RenderPassTimestampWrites<'_>>,
        &mut EffectBackdropHook<'_>,
        Option<&[[u32; 4]]>,
    ) -> bool,
    pub(crate) draw_layer_range: fn(
        &Renderer,
        &mut ActivePass<'_, '_>,
        rune_gpu::TextureFormat,
        Range<u32>,
        Option<usize>,
        &mut EffectBackdropHook<'_>,
    ),
    pub(crate) draw_culled_layer_runs: fn(
        &Renderer,
        &mut ActivePass<'_, '_>,
        rune_gpu::TextureFormat,
        &[Range<u32>],
        &mut EffectBackdropHook<'_>,
        &mut Vec<usize>,
    ),
    pub(crate) add_layer_format: fn(&mut Renderer, &rune_gpu::Device, rune_gpu::TextureFormat),
    pub(crate) drop_layer_pipelines: fn(&mut Renderer, bool),
    pub(crate) drop_layer_blur: fn(&mut Renderer),
    pub(crate) drop_effect_shader_modules: fn(&mut Layers),
    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    pub(crate) clear_all: fn(&mut Layers),
    pub(crate) invalidate_layer_format_layers: fn(&mut Renderer),
    pub(crate) give_back_layers_pre: fn(&mut Renderer, bool, bool, &mut HashMap<u64, u64>),
    pub(crate) give_back_layers_post: fn(&mut Renderer, bool),
    pub(crate) trim_unused_layers_pre: fn(&mut Renderer, &mut HashMap<u64, u64>),
    pub(crate) trim_unused_layers_post: fn(&mut Renderer, u64, bool),
    pub(crate) trim_spare: fn(&mut Layers, u64, usize),
    pub(crate) trim_spare_to_warm: fn(&mut Renderer),
    pub(crate) trim_layer_slabs: fn(&mut Renderer),
    pub(crate) refresh_layer_bindings: fn(&mut Renderer, &rune_gpu::Device),
    pub(crate) sync_layers_cpu_gauge: fn(&mut Layers, usize),
    pub(crate) bump_image_page_content_targets: fn(&mut Layers, usize),
    pub(crate) invalidate_caches_for_image_page: fn(&mut Layers, usize),
    pub(crate) prune_stale_image_bindings: fn(&mut Layers, &mut PageBindings),
    pub(crate) prune_stale_glyph_bindings: fn(&mut Layers, &mut PageBindings),
    pub(crate) clear_images_targets: fn(&mut Layers),
    pub(crate) layer_step_at: fn(&Layers, u32) -> Option<backdrop_blur::LayerStep>,
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
    pub(crate) precheck_layer_features: fn(&mut Renderer, &rune_gpu::Device, &[Instance]),
}

/// Dispatch table for shader-backed layer passes (`effects_*` archive) and their warm builders.
#[allow(clippy::type_complexity)]
pub(crate) struct LayerShaderEffectsHooks {
    pub(crate) ensure_inline_cutout_pipelines: fn(&mut Renderer, &rune_gpu::Device),
    pub(crate) ensure_shader_layer_pipelines: fn(&mut Renderer, &rune_gpu::Device, bool),
    pub(crate) ensure_shader_layer_formats:
        fn(&mut Renderer, &rune_gpu::Device, rune_gpu::TextureFormat),
    pub(crate) ensure_cutout_format: fn(&mut Renderer, &rune_gpu::Device, rune_gpu::TextureFormat),
    pub(crate) new_layer_blur_uncached:
        fn(&rune_gpu::Device, rune_gpu::TextureFormat) -> layer_blur::Pipeline,
    pub(crate) build_blur_atlas_pipelines: fn(&mut Renderer, &rune_gpu::Device),
    pub(crate) clear_blur_atlas_all: fn(&mut Layers),
    pub(crate) prewarm_layer_blur_for_cache:
        fn(&crate::effect_warm::WebEffectWarmContext, &rune_gpu::Device),
    pub(crate) prewarm_blur_atlas_for_cache:
        fn(&crate::effect_warm::WebEffectWarmContext, &rune_gpu::Device),
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) build_layer_blur: fn(
        &rune_gpu::Device,
        rune_gpu::TextureFormat,
        #[cfg(any(test, feature = "test-hooks"))] Option<breaker::Feature>,
    ) -> Result<layer_blur::Pipeline, String>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) build_blur_atlas: fn(
        &rune_gpu::Device,
        &rune_gpu::BindGroupLayout,
        crate::pipelines::cache::UberKey,
        rune_gpu::TextureFormat,
        rune_gpu::TextureFormat,
        &dyn Fn() -> bool,
    ) -> Option<super::blur_atlas::BlurAtlasPipelines>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) build_affine: fn(
        &rune_gpu::Device,
        &rune_gpu::BindGroupLayout,
        crate::pipelines::cache::UberKey,
        rune_gpu::TextureFormat,
        rune_gpu::TextureFormat,
        &dyn Fn() -> bool,
    ) -> Option<super::affine::AffinePipelines>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) build_mask: fn(
        &rune_gpu::Device,
        &rune_gpu::BindGroupLayout,
        crate::pipelines::cache::UberKey,
        rune_gpu::TextureFormat,
        rune_gpu::TextureFormat,
        &dyn Fn() -> bool,
    ) -> Option<super::mask::MaskPipelines>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) build_scroll_fade_blur:
        fn(
            &rune_gpu::Device,
            &rune_gpu::BindGroupLayout,
            crate::pipelines::cache::UberKey,
            rune_gpu::TextureFormat,
            rune_gpu::TextureFormat,
            &dyn Fn() -> bool,
        ) -> Option<super::scroll_fade_blur::ScrollFadeBlurPipelines>,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) try_harvest_warmed_blur_atlas: fn(&mut Renderer, &rune_gpu::Device) -> bool,
}

static LAYER_EFFECTS_HOOK: OnceLock<LayerEffectsHooks> = OnceLock::new();
static LAYER_SHADER_EFFECTS_HOOK: OnceLock<LayerShaderEffectsHooks> = OnceLock::new();

/// Registers the isolation-only offscreen layer hooks (`LAYER_EFFECTS_HOOK`) without registering
/// `effects_*` shader archives or shader-backed layer pipeline builders.
///
/// Callers emitting shader-backed layers (blur, blur-atlas, affine/perspective, mask, cutout,
/// drop shadow, motion blur, or scroll-fade blur) through producer-registered entry points
/// (`Renderer::prepare_ui`, `prepare_ui_retaining_cpu`, `prepare_inner_for_pose_arm`, or
/// `render_subtree_to_readback`) must also call [`register_layer_shader_effects`] (or
/// [`register_layer_effects`]).
#[inline]
pub fn register_layer_isolation() {
    if LAYER_EFFECTS_HOOK.get().is_some() {
        return;
    }
    register_layer_isolation_cold();
}

#[cold]
#[inline(never)]
fn register_layer_isolation_cold() {
    crate::layers_core::fx_hooks::register_fx_breaker_hooks(fx_breaker_hooks_table());
    LAYER_EFFECTS_HOOK
        .set(LayerEffectsHooks {
            prepare_frame_layers: Renderer::prepare_frame_layers_impl,
            prepare_layers_inner: Renderer::prepare_layers_inner_impl,
            encode_layers_timed_for_rects: Renderer::encode_layers_timed_for_rects_impl,
            draw_layer_range: Renderer::draw_layer_range_impl,
            draw_culled_layer_runs: Renderer::draw_culled_layer_runs_impl,
            add_layer_format: Renderer::add_layer_format_impl,
            drop_layer_pipelines: Renderer::drop_layer_pipelines_impl,
            drop_layer_blur: Renderer::drop_layer_blur_impl,
            drop_effect_shader_modules: Layers::drop_effect_shader_modules_impl,
            #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
            clear_all: Layers::clear_all_impl,
            invalidate_layer_format_layers: Renderer::invalidate_layer_format_layers_impl,
            give_back_layers_pre: Renderer::give_back_layers_pre_impl,
            give_back_layers_post: Renderer::give_back_layers_post_impl,
            trim_unused_layers_pre: Renderer::trim_unused_layers_pre_impl,
            trim_unused_layers_post: Renderer::trim_unused_layers_post_impl,
            trim_spare: Layers::trim_spare_impl,
            trim_spare_to_warm: Renderer::trim_spare_to_warm_impl,
            trim_layer_slabs: Renderer::trim_layer_slabs_impl,
            refresh_layer_bindings: Renderer::refresh_layer_bindings_impl,
            sync_layers_cpu_gauge: Layers::sync_cpu_gauge_impl,
            bump_image_page_content_targets: Layers::bump_image_page_content_targets_impl,
            invalidate_caches_for_image_page: Layers::invalidate_caches_for_image_page_impl,
            prune_stale_image_bindings: Layers::prune_stale_image_bindings_impl,
            prune_stale_glyph_bindings: Layers::prune_stale_glyph_bindings_impl,
            clear_images_targets: Layers::clear_images_targets_impl,
            layer_step_at: Layers::layer_step_at_impl,
            #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
            precheck_layer_features: Renderer::precheck_layer_features_impl,
        })
        .ok();
}

/// Registers both isolation layer hooks ([`register_layer_isolation`]) and the shader-backed
/// layer-effect hooks (`layer_blur`, `blur_atlas`, `affine`, `mask`, `cutout`, `drop_shadow`,
/// `motion_blur`, `scroll_fade_blur`) along with `rune_gpu::register_effects_metallib()`.
#[inline]
pub fn register_layer_shader_effects() {
    if LAYER_SHADER_EFFECTS_HOOK.get().is_some() {
        return;
    }
    register_layer_isolation();
    register_layer_shader_effects_cold();
}

#[cold]
#[inline(never)]
fn register_layer_shader_effects_cold() {
    rune_gpu::register_effects_metallib();
    LAYER_SHADER_EFFECTS_HOOK
        .set(LayerShaderEffectsHooks {
            ensure_inline_cutout_pipelines: Renderer::ensure_inline_cutout_pipelines,
            ensure_shader_layer_pipelines: ensure_shader_layer_pipelines_impl,
            ensure_shader_layer_formats: ensure_shader_layer_formats_impl,
            ensure_cutout_format: ensure_cutout_format_impl,
            new_layer_blur_uncached: layer_blur::Pipeline::new_uncached_inner,
            build_blur_atlas_pipelines: build_blur_atlas_pipelines_impl,
            clear_blur_atlas_all: clear_blur_atlas_all_impl,
            prewarm_layer_blur_for_cache:
                crate::effect_warm::WebEffectWarmContext::prewarm_layer_blur_impl,
            prewarm_blur_atlas_for_cache:
                crate::effect_warm::WebEffectWarmContext::prewarm_blur_atlas_impl,
            #[cfg(not(target_arch = "wasm32"))]
            build_layer_blur: crate::effect_warm::worker::build_layer_blur_impl,
            #[cfg(not(target_arch = "wasm32"))]
            build_blur_atlas: crate::effect_warm::worker::build_blur_atlas_impl,
            #[cfg(not(target_arch = "wasm32"))]
            build_affine: crate::effect_warm::worker::build_affine_impl,
            #[cfg(not(target_arch = "wasm32"))]
            build_mask: crate::effect_warm::worker::build_mask_impl,
            #[cfg(not(target_arch = "wasm32"))]
            build_scroll_fade_blur: crate::effect_warm::worker::build_scroll_fade_blur_impl,
            #[cfg(not(target_arch = "wasm32"))]
            try_harvest_warmed_blur_atlas: Renderer::try_harvest_warmed_blur_atlas_impl,
        })
        .ok();
}

/// Registers all offscreen layer-effect pass hooks (isolation and shader-backed passes) once on
/// first layer/effect use.
#[inline]
pub fn register_layer_effects() {
    register_layer_shader_effects();
}

/// Publishes the FX companion hook tables (`FxBreakerHooks`, `FxWindfoilWarmHooks`, `FxMakeHooks`)
/// before the primary `FxBootstrap` handle into `crate::layers_core::fx_hooks` without eagerly
/// activating any lazy effect hook.
#[doc(hidden)]
#[cold]
#[inline(never)]
pub fn install_fx_bootstrap() {
    crate::layers_core::fx_hooks::register_fx_breaker_hooks(fx_breaker_hooks_table());
    #[cfg(not(target_arch = "wasm32"))]
    crate::layers_core::fx_hooks::register_fx_windfoil_warm_hooks(
        crate::effect_warm::hooks::fx_windfoil_warm_hooks_table(),
    );
    crate::layers_core::register_fx_bootstrap(
        crate::layers_core::FxBootstrap {
            register_layer_isolation,
            register_layer_shader_effects,
            register_backdrop_blur: crate::backdrop_blur::register_backdrop_blur,
            register_effect_warm: crate::effect_warm::register_effect_warm,
        },
        crate::layers_core::FxMakeHooks {
            make_backdrop_filter_composite: |d, l, f| {
                rune_gpu::register_effects_metallib();
                crate::backdrop_blur::filter::compile_wgsl_now(d, l, f);
            },
            make_affine_layer: |d, l, f| {
                rune_gpu::register_effects_metallib();
                crate::layers::affine::compile_wgsl_now(d, l, f);
            },
            make_layer_mask: |d, l, f| {
                rune_gpu::register_effects_metallib();
                crate::layers::mask::compile_wgsl_now(d, l, f);
            },
            make_scroll_fade_blur_pass1: |d, f| {
                rune_gpu::register_effects_metallib();
                crate::layers::scroll_fade_blur::compile_pass1_wgsl_now(d, f);
            },
            make_scroll_fade_blur_composite: |d, l, f| {
                rune_gpu::register_effects_metallib();
                crate::layers::scroll_fade_blur::compile_composite_wgsl_now(d, l, f);
            },
            make_drop_shadow_alpha_blur: |d| {
                rune_gpu::register_effects_metallib();
                crate::layers::drop_shadow::compile_blur_wgsl_now(d);
            },
            make_drop_shadow_composite: |d, l, f| {
                rune_gpu::register_effects_metallib();
                crate::layers::drop_shadow::compile_composite_wgsl_now(d, l, f);
            },
            make_cutout: |d, l, f| {
                rune_gpu::register_effects_metallib();
                crate::layers::cutout::compile_wgsl_now(d, l, f);
            },
            make_motion_blur: |d, l, f| {
                rune_gpu::register_effects_metallib();
                crate::layers::motion_blur::compile_wgsl_now(d, l, f);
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
                all(test, not(target_arch = "wasm32")),
            ))]
            fx_shader_sources: || &crate::uber_wgsl::fx_wgsl::SHADER_SOURCES,
        },
    );
}

fn make_layer_effects_builtins(
    device: &rune_gpu::Device,
    bind_layout: &rune_gpu::BindGroupLayout,
    uber_key: crate::pipelines::cache::UberKey,
    layer_format: rune_gpu::TextureFormat,
    format: rune_gpu::TextureFormat,
    include_drop_shadow_blur: bool,
) {
    let mut ds = super::drop_shadow::DropShadowPipelines::new_with_key(
        device,
        bind_layout,
        Some(uber_key),
    );
    if include_drop_shadow_blur {
        ds.ensure_blur_pipeline(device);
    }
    ds.ensure_for_format(device, format);
    let mut sfb = super::scroll_fade_blur::ScrollFadeBlurPipelines::new(
        device,
        bind_layout,
        uber_key,
    );
    sfb.ensure_pass1(device, layer_format);
    sfb.ensure_for_format(device, format);
    let mut mask = super::mask::MaskPipelines::new(device, bind_layout, uber_key);
    mask.ensure_for_format(device, format);
    let mut affine = super::affine::AffinePipelines::new(device, bind_layout, uber_key);
    affine.ensure_for_format(device, format);
    let mut cutout = super::cutout::InlineCutoutPipelines::new_with_key(
        device,
        bind_layout,
        Some(uber_key),
    );
    cutout.ensure_for_format(device, format);
    let mut mb = super::motion_blur::MotionBlurPipelines::new_with_key(
        device,
        bind_layout,
        Some(uber_key),
    );
    mb.ensure_for_format(device, format);
}

fn fx_breaker_hooks_table() -> crate::layers_core::fx_hooks::FxBreakerHooks {
    crate::layers_core::fx_hooks::FxBreakerHooks {
        layer_effects_active: || get().is_some(),
        build_blur_atlas: build_blur_atlas_for_breaker,
        clear_blur_atlas_all: |renderer| {
            if let Some(fx) = renderer.layers.fx.layers_mut()
                && let Some(h) = shader_effects()
            {
                (h.clear_blur_atlas_all)(fx);
            }
        },
        cache_validated_blur_atlas: cache_validated_blur_atlas_pipelines,
        build_layer_blur: build_layer_blur_for_breaker,
        cache_layer_blur: cache_layer_blur_for_breaker,
    }
}

fn build_blur_atlas_for_breaker(renderer: &mut Renderer, device: &rune_gpu::Device) {
    if let Some(h) = shader_effects() {
        (h.build_blur_atlas_pipelines)(renderer, device);
    } else {
        debug_assert!(
            false,
            "BlurAtlasPipelines built without LAYER_SHADER_EFFECTS_HOOK registered"
        );
    }
}

/// Publishes validated `BlurAtlasPipelines` into `DevicePipelineCache` only after the GPU error
/// scope confirms zero errors (`Verdict::Now(None)` / `Event::Answered { error: None }`).
fn cache_validated_blur_atlas_pipelines(renderer: &Renderer, device: &rune_gpu::Device) {
    use crate::effect_warm::DevicePipelineCacheFxExt;

    let Some(ba) = renderer
        .layers
        .fx
        .layers_ref()
        .and_then(|fx| fx.blur_atlas.pipelines.as_ref())
    else {
        return;
    };
    let layer_fmt = renderer.layer_format();
    let main_fmt = renderer.format;
    if let Some(c) = crate::pipelines::cache::for_device(device)
        && c.get_blur_atlas(renderer.uber_key, layer_fmt, main_fmt).is_none()
    {
        let mut to_cache = ba.clone();
        to_cache.drop_shader_modules();
        c.put_blur_atlas(renderer.uber_key, layer_fmt, main_fmt, to_cache);
    }
}

pub(crate) fn build_blur_atlas_pipelines_impl(renderer: &mut Renderer, device: &rune_gpu::Device) {
    use crate::effect_warm::DevicePipelineCacheFxExt;

    #[cfg(any(test, feature = "test-hooks"))]
    let refused = renderer.breakers.refuse_blur_atlas;
    #[cfg(not(any(test, feature = "test-hooks")))]
    let refused = false;
    let layer_fmt = renderer.layer_format();
    let main_fmt = renderer.format;
    let blur_fmt = if refused { rune_gpu::TextureFormat::Rgba8Snorm } else { layer_fmt };
    let comp_main = if refused { rune_gpu::TextureFormat::Rgba8Snorm } else { main_fmt };
    let fx = renderer.layers.fx.layers_or_init();
    if !refused
        && fx.blur_atlas.pipelines.is_none()
        && let Some(cached) = crate::pipelines::cache::for_device(device)
            .and_then(|c| c.get_blur_atlas(renderer.uber_key, layer_fmt, main_fmt))
    {
        fx.blur_atlas.pipelines = Some(cached);
    }
    let cache = fx.blur_atlas.pipelines.get_or_insert_with(|| {
        super::blur_atlas::BlurAtlasPipelines::new_with_key(
            device,
            &renderer.bind_layout,
            renderer.uber_key,
        )
    });
    cache.ensure_blur(device, blur_fmt);
    cache.ensure_for_format(device, comp_main);
    cache.ensure_for_format(device, blur_fmt);
    if !refused {
        for fmt in renderer
            .layers
            .explicit_formats
            .iter()
            .copied()
            .chain(renderer.extra.iter().map(|&(f, _)| f))
        {
            cache.ensure_for_format(device, fmt);
        }
    }
}

/// Validates an extra surface/target format for already-working `BlurAtlasPipelines` inside error
/// scopes; on refusal, drops `BlurAtlasPipelines` and falls back to own-target blur.
fn ensure_blur_atlas_format_checked(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
) {
    if !renderer.breakers.blur_atlas.working() {
        return;
    }
    let Some(fx) = renderer.layers.fx.layers_mut() else {
        return;
    };
    if fx.blur_atlas.pipelines.is_none()
        || fx
            .blur_atlas
            .pipelines
            .as_ref()
            .is_some_and(|p| p.get_composite(format).is_some())
    {
        return;
    }
    let verdict = crate::breaker::checked_sync_scopes(device, || {
        if let Some(ba) = &mut fx.blur_atlas.pipelines {
            ba.ensure_for_format(device, format);
        }
    });
    if let crate::breaker::Verdict::Now(Some(why)) = verdict {
        fx.blur_atlas.clear_all();
        renderer.breakers.blur_atlas = crate::breaker::Health::Broken;
        crate::breaker::report_blur_atlas(device, &why);
    }
}

fn build_layer_blur_for_breaker(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
    refused: bool,
) {
    use crate::effect_warm::DevicePipelineCacheFxExt;
    use crate::pipelines::cache;

    let precompiled = cache::pass_precompiled();
    let blur = (!refused)
        .then(|| cache::for_device(device))
        .flatten()
        .and_then(|c| c.get_layer_blur(format, precompiled))
        .or_else(|| {
            let h = shader_effects()?;
            Some((h.new_layer_blur_uncached)(device, format))
        });
    debug_assert!(
        blur.is_some(),
        "Feature::LayerBlur built without LAYER_SHADER_EFFECTS_HOOK registered"
    );
    if let Some(blur) = blur {
        renderer.layers.fx.layers_or_init().blur = Some(blur);
    }
}

fn cache_layer_blur_for_breaker(
    renderer: &Renderer,
    device_cache: &crate::pipelines::cache::DevicePipelineCache,
    layer_fmt: rune_gpu::TextureFormat,
) {
    use crate::effect_warm::DevicePipelineCacheFxExt;

    if let Some(blur) = renderer.layers.fx.layers_ref().and_then(|fx| fx.blur.as_ref()) {
        device_cache.put_layer_blur(
            layer_fmt,
            crate::pipelines::cache::pass_precompiled(),
            blur.clone(),
        );
    }
}

fn ensure_shader_layer_pipelines_impl(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    plus_lighter: bool,
) {
    renderer.ensure_affine_layer_pipelines(device, plus_lighter);
    renderer.ensure_mask_layer_pipelines(device, plus_lighter);
    renderer.ensure_motion_blur_layer_pipelines(device, plus_lighter);
    renderer.ensure_scroll_fade_blur_pipelines(device, plus_lighter);
    renderer.ensure_drop_shadow_layer_pipelines(device, plus_lighter);
}

fn ensure_shader_layer_formats_impl(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
) {
    if let Some(fx) = renderer.layers.fx.layers_mut() {
        if let Some(a) = &mut fx.affine {
            a.ensure_for_format(device, format);
        }
        if let Some(m) = &mut fx.mask {
            m.ensure_for_format(device, format);
        }
        if let Some(c) = &mut fx.cutout {
            c.ensure_for_format(device, format);
        }
        if let Some(mb) = &mut fx.motion_blur {
            mb.ensure_for_format(device, format);
        }
        if let Some(sfb) = &mut fx.scroll_fade_blur.pipelines {
            sfb.ensure_for_format(device, format);
        }
        if let Some(ds) = &mut fx.drop_shadow.pipelines {
            ds.ensure_for_format(device, format);
        }
    }
    ensure_blur_atlas_format_checked(renderer, device, format);
}

fn ensure_cutout_format_impl(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
) {
    if let Some(c) = renderer
        .layers
        .fx
        .layers_mut()
        .and_then(|fx| fx.cutout.as_mut())
    {
        c.ensure_for_format(device, format);
    }
}

fn clear_blur_atlas_all_impl(layers: &mut Layers) {
    layers.blur_atlas.clear_all();
}

/// Returns the registered isolation layer hooks, lazily initializing them when
/// `rune_core::render_used::{layer_isolation_used, layer_effects_used}` is latched, or `None` if
/// no layer entrypoint has run.
#[inline(always)]
pub(crate) fn get() -> Option<&'static LayerEffectsHooks> {
    if let Some(h) = LAYER_EFFECTS_HOOK.get() {
        return Some(h);
    }
    if rune_core::render_used::layer_isolation_used()
        || rune_core::render_used::layer_effects_used()
    {
        register_layer_isolation_cold();
        return LAYER_EFFECTS_HOOK.get();
    }
    None
}

/// Returns the registered shader-backed layer-effect hooks, lazily initializing them when
/// `rune_core::render_used::layer_effects_used` is latched, or `None` if only isolation (or no
/// layer) hooks have been registered.
#[inline(always)]
pub(crate) fn shader_effects() -> Option<&'static LayerShaderEffectsHooks> {
    if let Some(h) = LAYER_SHADER_EFFECTS_HOOK.get() {
        return Some(h);
    }
    if rune_core::render_used::layer_effects_used() {
        register_layer_shader_effects_from_latch_cold();
        return LAYER_SHADER_EFFECTS_HOOK.get();
    }
    None
}

#[cold]
#[inline(never)]
fn register_layer_shader_effects_from_latch_cold() {
    register_layer_isolation();
    register_layer_shader_effects_cold();
}

/// Test-only inspection of whether `LAYER_EFFECTS_HOOK` has been registered (including via the
/// `rune_core::render_used` isolation or layer-effect latch).
#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub fn layer_effects_registered() -> bool {
    get().is_some()
}

/// Test-only inspection of whether `LAYER_SHADER_EFFECTS_HOOK` has been registered (including via
/// the `rune_core::render_used::layer_effects_used` latch).
#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub fn layer_shader_effects_registered() -> bool {
    shader_effects().is_some()
}

#[inline]
pub(crate) fn ensure_inline_cutout_pipelines(renderer: &mut Renderer, device: &rune_gpu::Device) {
    if let Some(h) = shader_effects() {
        (h.ensure_inline_cutout_pipelines)(renderer, device);
    } else {
        debug_assert!(
            false,
            "inline cutout layer prepared without LAYER_SHADER_EFFECTS_HOOK registered"
        );
    }
}

#[inline]
pub(crate) fn ensure_shader_layer_pipelines(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    plus_lighter: bool,
) {
    if let Some(h) = shader_effects() {
        (h.ensure_shader_layer_pipelines)(renderer, device, plus_lighter);
    } else if let Some(fx) = renderer.layers.fx.layers_mut() {
        debug_assert!(
            !fx.plan.iter().any(|l| {
                l.planned != super::Planned::Hidden
                    && (matches!(
                        l.turn,
                        Some(
                            crate::LayerTransform::Affine(_)
                                | crate::LayerTransform::Perspective(_)
                        )
                    ) || l.mask.is_some()
                        || l.motion_blur.is_some()
                        || l.scroll_fade_blur.is_some()
                        || l.drop_shadow.is_some())
            }),
            "shader-backed layer prepared without LAYER_SHADER_EFFECTS_HOOK registered"
        );
        for l in &mut fx.plan {
            l.mask = None;
            l.motion_blur = None;
            l.motion_blur_reach = [0.0; 2];
            l.scroll_fade_blur = None;
            l.drop_shadow = None;
            l.drop_shadow_reach = [0.0; 4];
        }
    }
}

#[inline]
pub(crate) fn ensure_shader_layer_formats(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
) {
    if let Some(h) = shader_effects() {
        (h.ensure_shader_layer_formats)(renderer, device, format);
    }
}

#[inline]
pub(crate) fn ensure_cutout_format(
    renderer: &mut Renderer,
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
) {
    if renderer.layers.fx.layers_ref().is_some_and(|fx| fx.cutout.is_some())
        && let Some(h) = shader_effects()
    {
        (h.ensure_cutout_format)(renderer, device, format);
    }
}

impl Layers {
    /// Drops spare targets that individually exceed `limit` first, then the least recently used
    /// until the pool holds at most `limit` bytes.
    #[inline]
    pub fn trim_spare(&mut self, limit: u64, max_targets: usize) {
        if self.spare.is_empty() {
            return;
        }
        if let Some(h) = get() {
            (h.trim_spare)(self, limit, max_targets);
        }
    }

    #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
    #[inline]
    pub fn clear_all(&mut self) {
        if let Some(h) = get() {
            (h.clear_all)(self);
        }
    }
}

impl LayersHooksFxExt for crate::Renderer {
    /// Drops the composite pipelines (`breaker`), and with `targets` every target, which no
    /// frame will draw into again.
    #[inline]
    fn drop_layer_pipelines(&mut self, targets: bool) {
        if let Some(h) = get() {
            (h.drop_layer_pipelines)(self, targets);
        }
    }

    /// Drops the layer blur's pipelines and every target's blur scratch (`breaker`).
    #[inline]
    fn drop_layer_blur(&mut self) {
        if let Some(h) = get() {
            (h.drop_layer_blur)(self);
        }
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait LayersHooksFxExt {
    fn drop_layer_pipelines(&mut self, p0: bool);
    fn drop_layer_blur(&mut self);
}

#[cfg(test)]
#[path = "hooks_tests.rs"]
mod tests;
