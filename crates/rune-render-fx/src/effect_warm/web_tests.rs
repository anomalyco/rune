//! Unit and headless-GPU tests for `resolve_web_prewarm_effects`, `WebEffectWarmContext`, and
//! `DevicePipelineCache` `BlurAtlasPipelines` sharing.

#![forbid(unsafe_code)]

#[allow(unused_imports)]
use crate::RendererFxAccessExt as _;
use super::{WEB_ASYNC_DEFAULT, resolve_web_prewarm_effects};
use crate::effect_warm::{DevicePipelineCacheFxExt, PrewarmEffects};
use crate::pipelines::cache::{self, DevicePipelineGuard, UberKey, UberPipelineKey};
use crate::{Blend, OFFSCREEN_FORMAT, OFFSCREEN_FORMAT_LINEAR, Renderer};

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
    crate::install_fx_bootstrap();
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
    crate::install_fx_bootstrap();
    let Some((adapter, device)) = test_adapter_and_device() else { return };
    crate::register_wgsl_compiler();
    let _guard = DevicePipelineGuard::register(&adapter, &device);
    let Some(device_cache) = cache::for_device(&device) else { return };

    let renderer = Renderer::try_new(&device, OFFSCREEN_FORMAT).expect("create renderer");
    let ctx = renderer.web_effect_warm_context();
    let format = ctx.format();
    let layer_fmt = ctx.layer_format();
    let uber_key = ctx.uber_key();
    let precompiled = cache::pass_precompiled();

    // Fresh renderer has not populated optional effect families yet.
    assert!(device_cache.get_blur_atlas(uber_key, layer_fmt, format).is_none());
    assert!(device_cache.get_layer_blur(layer_fmt, precompiled).is_none());
    assert!(device_cache.get_backdrop_blur_base(layer_fmt, precompiled).is_none());
    assert!(!ctx.is_blur_atlas_cached(&device_cache));
    assert!(!ctx.is_layer_blur_cached(&device_cache));
    assert!(!ctx.is_backdrop_blur_cached(&device_cache));

    // Populate all four primary effect groups (including BlurAtlasPipelines) from the extracted
    // context alone — without constructing a second `Renderer`.
    ctx.prewarm_effects(&device, PrewarmEffects::ALL);
    assert!(ctx.is_isolation_cached(&device_cache));
    assert!(ctx.is_plus_lighter_cached(&device_cache));
    assert!(ctx.is_backdrop_blur_cached(&device_cache));
    assert!(ctx.is_layer_blur_cached(&device_cache));
    assert!(ctx.is_blur_atlas_cached(&device_cache));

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
        .get_blur_atlas(uber_key, layer_fmt, format)
        .expect("LAYER_BLUR must cache BlurAtlasPipelines");
    assert!(cached_blur_atlas.get_blur(layer_fmt).is_some());
    assert!(cached_blur_atlas.get_composite(format).is_some());
    if layer_fmt != format {
        assert!(cached_blur_atlas.get_composite(layer_fmt).is_some());
    }

    // Distinct UberKeys (Classic vs Windfoil) must never collide in `DevicePipelineCache`.
    let other_uber_key = match uber_key {
        UberKey::Windfoil { precompiled } => UberKey::Classic { precompiled },
        UberKey::Classic { precompiled } => UberKey::Windfoil { precompiled },
    };
    assert!(
        device_cache.get_blur_atlas(other_uber_key, layer_fmt, format).is_none(),
        "BlurAtlasPipelines cache entries must not collide across distinct UberKeys",
    );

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
        .get_blur_atlas(uber_key, layer_fmt, format)
        .expect("BlurAtlasPipelines must remain cached");
    assert_eq!(
        cached_blur_atlas_after.get_blur(layer_fmt),
        cached_blur_atlas.get_blur(layer_fmt),
    );

    // A sibling renderer on the same device with a different surface format (e.g. shared-device
    // island with `OFFSCREEN_FORMAT_LINEAR`) must still warm its format-specific backdrop composite
    // pipeline even though the shared backdrop base pipelines are already cached.
    let linear_renderer =
        Renderer::try_new(&device, OFFSCREEN_FORMAT_LINEAR).expect("create linear renderer");
    let linear_ctx = linear_renderer.web_effect_warm_context();
    assert_eq!(linear_ctx.format(), OFFSCREEN_FORMAT_LINEAR);
    assert!(
        device_cache
            .get_backdrop_composite_pipeline(linear_ctx.uber_key(), OFFSCREEN_FORMAT_LINEAR, precompiled)
            .is_none(),
        "different surface format composite must not be cached yet",
    );
    assert!(!linear_ctx.is_backdrop_blur_cached(&device_cache));
    linear_ctx.prewarm_backdrop_blur(&device);
    assert!(
        device_cache
            .get_backdrop_composite_pipeline(linear_ctx.uber_key(), OFFSCREEN_FORMAT_LINEAR, precompiled)
            .is_some(),
        "prewarm_backdrop_blur must warm format-specific composite even when base pipelines exist",
    );
    assert!(linear_ctx.is_backdrop_blur_cached(&device_cache));

    // A second renderer with the same UberKey must hit `DevicePipelineCache` for
    // `BlurAtlasPipelines` inside `breaker.rs::build_blur_atlas_pipelines_impl`.
    let mut second = Renderer::try_new(&device, OFFSCREEN_FORMAT).expect("create second renderer");
    assert!(second.layers_fx().blur_atlas.pipelines.is_none());
    crate::layers::hooks::build_blur_atlas_pipelines_impl(&mut second, &device);
    let installed = second
        .layers_fx()
        .blur_atlas
        .pipelines
        .as_ref()
        .expect("build_blur_atlas_pipelines_impl must install cached BlurAtlasPipelines");
    assert_eq!(installed.get_blur(layer_fmt), cached_blur_atlas.get_blur(layer_fmt));
    assert_eq!(installed.get_composite(format), cached_blur_atlas.get_composite(format));

    // A Classic renderer has a distinct `UberKey` from Windfoil (when Windfoil is active):
    // building unvalidated pipelines must NOT insert into `DevicePipelineCache` until
    // `run_blur_atlas_breaker` confirms validation succeeded, and once cached it stays distinct.
    let mut classic = Renderer::try_create(&device, OFFSCREEN_FORMAT, true).expect("create Classic renderer");
    if classic.uber_key != uber_key {
        let classic_layer_fmt = classic.layer_format();
        assert!(device_cache.get_blur_atlas(classic.uber_key, classic_layer_fmt, format).is_none());
        crate::layers::hooks::build_blur_atlas_pipelines_impl(&mut classic, &device);
        assert!(
            device_cache.get_blur_atlas(classic.uber_key, classic_layer_fmt, format).is_none(),
            "build_blur_atlas_pipelines_impl must not populate DevicePipelineCache before error-scope validation",
        );
        classic.layers_fx_mut().blur_atlas.clear_all();
        crate::layers::register_layer_effects();
        classic.run_blur_atlas_breaker(&device, crate::breaker::Event::Wanted);
        let classic_cached = device_cache
            .get_blur_atlas(classic.uber_key, classic_layer_fmt, format)
            .expect("validated run_blur_atlas_breaker must cache Classic BlurAtlasPipelines");
        assert_ne!(
            classic_cached.get_blur(classic_layer_fmt),
            cached_blur_atlas.get_blur(layer_fmt),
            "Classic and Windfoil BlurAtlasPipelines entries must remain isolated",
        );
    }
}

#[test]
fn web_effect_warm_context_prewarms_blur_atlas_for_windfoil_and_classic_without_errors() {
    crate::install_fx_bootstrap();
    let Some((adapter, device)) = test_adapter_and_device() else { return };
    crate::register_wgsl_compiler();
    let _guard = DevicePipelineGuard::register(&adapter, &device);
    let Some(device_cache) = cache::for_device(&device) else { return };

    let warm_and_check = |ctx: &super::WebEffectWarmContext, label: &str| {
        let ((), errors) = rune_gpu::health::with_error_scopes(&device, || {
            ctx.prewarm_blur_atlas(&device);
        });
        assert!(errors.validation.is_none(), "{label} validation error: {:?}", errors.validation);
        assert!(errors.internal.is_none(), "{label} internal error: {:?}", errors.internal);
        assert!(errors.memory.is_none(), "{label} memory error: {:?}", errors.memory);
        let cached = device_cache
            .get_blur_atlas(ctx.uber_key(), ctx.layer_format(), ctx.format())
            .unwrap_or_else(|| panic!("{label} must populate BlurAtlasPipelines"));
        assert!(cached.get_blur(ctx.layer_format()).is_some(), "{label} missing blur pipeline");
        assert!(cached.get_composite(ctx.format()).is_some(), "{label} missing composite pipeline");
        if ctx.layer_format() != ctx.format() {
            assert!(
                cached.get_composite(ctx.layer_format()).is_some(),
                "{label} missing layer-format composite pipeline",
            );
        }
        cached
    };

    let windfoil = Renderer::try_new(&device, OFFSCREEN_FORMAT).expect("create Windfoil renderer");
    let windfoil_ctx = windfoil.web_effect_warm_context();
    let wf_cached = warm_and_check(&windfoil_ctx, "Windfoil WebEffectWarmContext");

    let classic = Renderer::try_create(&device, OFFSCREEN_FORMAT, true).expect("create Classic renderer");
    let classic_ctx = classic.web_effect_warm_context();
    assert!(matches!(classic_ctx.uber_key(), UberKey::Classic { .. }));
    let classic_cached = warm_and_check(&classic_ctx, "Classic WebEffectWarmContext");

    if classic_ctx.uber_key() != windfoil_ctx.uber_key() {
        assert_ne!(
            classic_cached.get_composite(classic_ctx.format()),
            wf_cached.get_composite(windfoil_ctx.format()),
            "Classic and Windfoil BlurAtlasPipelines composite entries must remain distinct",
        );
    }
}
