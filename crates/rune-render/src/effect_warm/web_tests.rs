//! Unit and headless-GPU tests for `resolve_web_prewarm_effects`, `WebEffectWarmContext`, and
//! `DevicePipelineCache` `BlurAtlasPipelines` sharing.

#![forbid(unsafe_code)]

use super::{WEB_ASYNC_DEFAULT, resolve_web_prewarm_effects};
use crate::effect_warm::PrewarmEffects;
use crate::pipelines::cache::{self, DevicePipelineGuard, UberPipelineKey};
use crate::{Blend, OFFSCREEN_FORMAT, Renderer};

fn test_adapter_and_device() -> Option<(rune_gpu::Adapter, rune_gpu::Device)> {
    let instance = rune_gpu::Instance::new(rune_gpu::InstanceDescriptor::new_without_display_handle());
    if let Ok(adapter) =
        rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
        && let Ok((device, _queue)) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
    {
        return Some((adapter, device));
    }
    #[cfg(feature = "test-gpu-noop")]
    {
        let mut descriptor = rune_gpu::InstanceDescriptor::new_without_display_handle();
        descriptor.backends = rune_gpu::Backends::NOOP;
        descriptor.backend_options.noop.enable = true;
        let instance = rune_gpu::Instance::new(descriptor);
        let adapter =
            rune_core::task::block_on(instance.request_adapter(&rune_gpu::RequestAdapterOptions::default()))
                .ok()?;
        let (device, _queue) =
            rune_core::task::block_on(adapter.request_device(&rune_gpu::DeviceDescriptor::default()))
                .ok()?;
        Some((adapter, device))
    }
    #[cfg(not(feature = "test-gpu-noop"))]
    {
        None
    }
}

#[test]
fn resolve_web_prewarm_effects_honors_default_explicit_opt_out_and_subsets() {
    // Unconfigured default (`NONE`, `explicit == false`) falls back to `WEB_ASYNC_DEFAULT`.
    assert_eq!(
        resolve_web_prewarm_effects(PrewarmEffects::NONE, false),
        WEB_ASYNC_DEFAULT,
    );

    // Explicit opt-out (`prewarm_effects(false)` / `PrewarmEffects::NONE`, `explicit == true`)
    // yields `NONE` instead of forcing `WEB_ASYNC_DEFAULT`.
    assert_eq!(
        resolve_web_prewarm_effects(PrewarmEffects::NONE, true),
        PrewarmEffects::NONE,
    );

    // Explicit subsets and full masks are preserved verbatim (never unioned with `WEB_ASYNC_DEFAULT`).
    let cases = [
        PrewarmEffects::ISOLATION,
        PrewarmEffects::PLUS_LIGHTER,
        PrewarmEffects::BACKDROP_BLUR,
        PrewarmEffects::LAYER_BLUR,
        PrewarmEffects::ISOLATION | PrewarmEffects::PLUS_LIGHTER,
        PrewarmEffects::ALL,
    ];
    for mask in cases {
        assert_eq!(resolve_web_prewarm_effects(mask, true), mask);
        assert_eq!(resolve_web_prewarm_effects(mask, false), mask);
    }
}

#[test]
fn web_effect_warm_context_populates_device_pipeline_cache_including_blur_atlas() {
    let Some((adapter, device)) = test_adapter_and_device() else { return };
    let _guard = DevicePipelineGuard::register(&adapter, &device);
    let Some(device_cache) = cache::for_device(&device) else { return };

    let renderer = Renderer::try_new(&device, OFFSCREEN_FORMAT).expect("create renderer");
    let ctx = renderer.web_effect_warm_context();
    let format = ctx.format();
    let layer_fmt = ctx.layer_format();
    let uber_key = ctx.uber_key();
    let precompiled = cache::pass_precompiled();

    // Fresh renderer has not populated optional effect families yet.
    assert!(device_cache.get_blur_atlas(layer_fmt, format).is_none());
    assert!(device_cache.get_layer_blur(layer_fmt, precompiled).is_none());
    assert!(device_cache.get_backdrop_blur_base(layer_fmt, precompiled).is_none());

    // Populate all four primary effect groups (including BlurAtlasPipelines) from the extracted
    // context alone — without constructing a second `Renderer`.
    ctx.prewarm_effects(&device, PrewarmEffects::ALL);

    // Isolation + PlusLighter uber pipelines.
    if layer_fmt != format {
        let iso_key = UberPipelineKey {
            uber: uber_key,
            format: layer_fmt,
            vertex_entry: ctx.vertex_entry(),
            blend: Blend::SourceOver,
        };
        assert!(
            device_cache.get_uber_pipeline(iso_key).is_some(),
            "ISOLATION must cache layer-format uber pipeline",
        );
    }
    let plus_key = UberPipelineKey {
        uber: uber_key,
        format: layer_fmt,
        vertex_entry: ctx.vertex_entry(),
        blend: Blend::PlusLighter,
    };
    let plus_pipe = device_cache
        .get_uber_pipeline(plus_key)
        .expect("PLUS_LIGHTER must cache additive uber pipeline");

    // BackdropBlur + LayerBlur + BlurAtlasPipelines.
    let backdrop_base = device_cache
        .get_backdrop_blur_base(layer_fmt, precompiled)
        .expect("BACKDROP_BLUR must cache pyramid base");
    assert!(
        device_cache
            .get_backdrop_composite_pipeline(uber_key, format, precompiled)
            .is_some(),
        "BACKDROP_BLUR must cache surface-format composite pipelines",
    );
    let layer_blur_pipe = device_cache
        .get_layer_blur(layer_fmt, precompiled)
        .expect("LAYER_BLUR must cache Gaussian pipeline");
    let cached_blur_atlas = device_cache
        .get_blur_atlas(layer_fmt, format)
        .expect("LAYER_BLUR must cache BlurAtlasPipelines");
    assert!(cached_blur_atlas.get_blur(layer_fmt).is_some());
    assert!(cached_blur_atlas.get_composite(format).is_some());
    if layer_fmt != format {
        assert!(cached_blur_atlas.get_composite(layer_fmt).is_some());
    }

    // Re-running prewarm_effects must keep already-cached entries intact without overwriting them.
    ctx.prewarm_effects(&device, PrewarmEffects::ALL);
    assert_eq!(device_cache.get_uber_pipeline(plus_key), Some(plus_pipe));
    assert_eq!(
        device_cache.get_backdrop_blur_base(layer_fmt, precompiled).map(|b| b.down),
        Some(backdrop_base.down),
    );
    assert_eq!(
        device_cache.get_layer_blur(layer_fmt, precompiled).map(|p| p.pipelines[0].clone()),
        Some(layer_blur_pipe.pipelines[0].clone()),
    );
    let cached_blur_atlas_after = device_cache
        .get_blur_atlas(layer_fmt, format)
        .expect("BlurAtlasPipelines must remain cached");
    assert_eq!(
        cached_blur_atlas_after.get_blur(layer_fmt),
        cached_blur_atlas.get_blur(layer_fmt),
    );

    // A second renderer on the same device must hit `DevicePipelineCache` for `BlurAtlasPipelines`
    // inside `breaker.rs::build_blur_atlas_pipelines_impl`.
    let mut second = Renderer::try_new(&device, OFFSCREEN_FORMAT).expect("create second renderer");
    assert!(second.layers.blur_atlas.pipelines.is_none());
    second.build_blur_atlas_pipelines_impl(&device);
    let installed = second
        .layers
        .blur_atlas
        .pipelines
        .as_ref()
        .expect("build_blur_atlas_pipelines_impl must install cached BlurAtlasPipelines");
    assert_eq!(installed.get_blur(layer_fmt), cached_blur_atlas.get_blur(layer_fmt));
    assert_eq!(installed.get_composite(format), cached_blur_atlas.get_composite(format));
}
