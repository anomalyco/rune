//! Default `const` baselines and FX-free `LayersCore` fallback implementations for the `OnceLock`
//! hook tables in `super`.
//!
//! When `layer-effects` is disabled (or before an external FX crate registers its tables),
//! `renderer_hooks()` returns [`DEFAULT_RENDERER_FX_HOOKS_REF`] without poisoning its `OnceLock`.
//! Concrete FX table constructors also use `..DEFAULT_*` FRU syntax so feature-gated fields never
//! trigger `E0063` under feature unification.

#![forbid(unsafe_code)]
#![allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]

use rune_core::HashMap;
use std::ops::Range;

use rune_paint::backdrop_math::{BackdropFilterDraw, EffectBackdropDraw};
use rune_paint::effects_pod::{
    LayerDropShadowDraw, LayerMaskDraw, LayerMotionBlurDraw, LayerScrollFadeBlurDraw,
};

use super::super::policy::{BUDGET_REF_BPP, BudgetSync, default_cache_budget_for_bpp};
use super::super::{LayerStats, PrewarmEffects};
#[cfg(not(target_arch = "wasm32"))]
use super::FxWindfoilWarmHooks;
use super::{FxBootstrap, FxBreakerHooks, FxMakeHooks, RendererFxHooks};
use crate::element_shader::ElementShaderDraw;
use crate::pipelines::cache::ShaderEffect;
use crate::residency::{LayerSurfaceClass as C, LayerTally, OwnerResidency};
use crate::{
    ActivePass, Blend, EffectBackdropHook, GlyphAtlas, ImageAtlas, Instance, Kind, Renderer, pass,
    variant,
};

/// No-op baseline for [`FxBootstrap`].
#[doc(hidden)]
pub const DEFAULT_FX_BOOTSTRAP: FxBootstrap = FxBootstrap {
    register_layer_isolation: || {},
    register_layer_shader_effects: || {},
    register_backdrop_blur: || {},
    register_effect_warm: || {},
};

/// No-op baseline for [`FxMakeHooks`].
#[doc(hidden)]
pub const DEFAULT_FX_MAKE_HOOKS: FxMakeHooks = FxMakeHooks {
    make_backdrop_filter_composite: |_, _, _| {},
    make_affine_layer: |_, _, _| {},
    make_layer_mask: |_, _, _| {},
    make_scroll_fade_blur_pass1: |_, _| {},
    make_scroll_fade_blur_composite: |_, _, _| {},
    make_drop_shadow_alpha_blur: |_| {},
    make_drop_shadow_composite: |_, _, _| {},
    make_cutout: |_, _, _| {},
    make_motion_blur: |_, _, _| {},
    make_backdrop_blur: |_, _, _, _, _| {},
    make_backdrop_filter: |_, _, _, _| {},
    make_blur_atlas: |_, _, _, _, _| {},
    make_layer_blur: |_, _| {},
    make_layer_effects_builtins: |_, _, _, _, _, _| {},
    #[cfg(any(
        target_os = "android",
        target_os = "linux",
        target_os = "macos",
        target_os = "windows",
        all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")),
    ))]
    fx_shader_sources: || &[],
    #[cfg(any(test, feature = "test-hooks"))]
    init_test_fx_slots: |_, _| {},
};

/// No-op baseline for [`FxBreakerHooks`].
#[doc(hidden)]
pub const DEFAULT_FX_BREAKER_HOOKS: FxBreakerHooks = FxBreakerHooks {
    layer_effects_active: || false,
    build_blur_atlas: |_, _| {},
    clear_blur_atlas_all: |_| {},
    cache_validated_blur_atlas: |_, _| {},
    build_layer_blur: |_, _, _, _| {},
    cache_layer_blur: |_, _, _| {},
};

/// No-op baseline for [`FxWindfoilWarmHooks`].
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub const DEFAULT_FX_WINDFOIL_WARM_HOOKS: FxWindfoilWarmHooks = FxWindfoilWarmHooks {
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    run_chained: |_, _, _, _, _| None,
    can_harvest: |_| false,
    install_retained: |_, _, _| false,
};

/// FX-free `LayersCore` baseline for [`RendererFxHooks`].
#[doc(hidden)]
pub const DEFAULT_RENDERER_FX_HOOKS: RendererFxHooks = RendererFxHooks {
    set_backdrop_filters,
    root_blur_occluded: |_, _, _| false,
    has_backdrop_blur: |_| false,
    has_backdrop_blur_at: |_, _| false,
    is_backdrop_blur_single_batch: |_| false,
    backdrop_blur_pyramid_epoch: |_| None,
    has_cached_backdrop_blur: |_, _, _, _| false,
    #[cfg(any(test, feature = "test-hooks"))]
    backdrop_blur_encoded_passes: |_| 0,
    prepare_backdrop_blur: |_, _, _, _, _, _, _, _| {},
    draw_backdrop_blur: |_, _, _, _, _, _, _| {},
    root_pass_clear_bits: |_, _, _, _, _| None,
    whole_pass_cached_blur_epoch: |_, _, _, _, _, _| None,
    record_backdrop_blur_read: |_, _| {},
    set_effect_backdrops,
    effect_backdrop_at,
    effect_backdrop_batch_at: |_, _| None,
    prepare_effect_backdrops,
    warm_backdrop_blur_pipelines: |_, _, _| {},
    set_prewarm_effects_if_hooked: |r, effects| r.effect_warm.set_wanted(effects),
    warm_effects,
    poll_effect_warm: |_| {},
    harvest_warmed_feature: |_, _, _| None,
    #[cfg(not(target_arch = "wasm32"))]
    try_harvest_warmed_blur_atlas: |_, _| false,
    #[cfg(not(target_arch = "wasm32"))]
    bench_trigger_effect_warm,
    web_async_prewarm_effects: |_| PrewarmEffects::NONE,
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    has_active_effect_warm_worker: |_| false,
    #[cfg(not(target_arch = "wasm32"))]
    built_effects: |_| PrewarmEffects::NONE,
    #[cfg(not(target_arch = "wasm32"))]
    maybe_drop_startup_shader_modules,
    #[cfg(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")))]
    wait_effect_warm: |_| {},
    set_prewarm_effects: |r, effects| r.effect_warm.set_wanted(effects),
    prewarm_effects: |r| r.effect_warm.wanted,
    #[cfg(not(target_arch = "wasm32"))]
    bench_wait_effect_warm: |_| {},
    #[cfg(not(target_arch = "wasm32"))]
    bench_wait_pinned: |r| r.wait_pinned(),
    #[cfg(not(target_arch = "wasm32"))]
    bench_effect_warm_timing: |r| r.effect_warm.timing.clone(),
    #[cfg(not(target_arch = "wasm32"))]
    bench_calibrate_cpu_clock: || {
        #[cfg(windows)]
        crate::host::calibrate_cpu_clock();
    },
    isolates: |_, _| false,
    add_layer_format,
    blur_passes: |_| 0,
    layer_parent_key: |_, _| None,
    layer_blend: |_, _| Blend::SourceOver,
    #[cfg(feature = "media")]
    position_layer_surfaces: |_, _| {},
    rebind_layers: |_, _| {},
    rebind_active_composites: |_, _| {},
    rebind_spare_targets_for_shrink: |_, _| {},
    trim_layer_slabs: |_| {},
    refresh_layer_bindings: |_, _| {},
    encode_layers: |r, encoder| r.flush_uploads(encoder),
    encode_layers_with: |r, encoder, _| r.flush_uploads(encoder),
    encode_layers_with_backdrop: |r, encoder, _| r.flush_uploads(encoder),
    effect_target: |_, _| Some((None, None)),
    layer_has_shader: |_, _| false,
    target_frame: |r, _| ([0.0, 0.0], [r.layers.viewport.0, r.layers.viewport.1]),
    encode_layers_timed: |r, encoder, _, _| r.flush_uploads(encoder),
    encode_layers_timed_inner: |r, encoder, _, _| {
        r.flush_uploads(encoder);
        false
    },
    encode_layers_timed_for_rects: |r, encoder, _, _, _| {
        r.flush_uploads(encoder);
        false
    },
    layer_composite_pipeline,
    draw_layer_range,
    validate_layer_range,
    draw_culled_layer_runs,
    drop_layer_pipelines: |r, targets| { r.layers.core_composites.clear(); if targets { r.layers.scaled_pad = None; } },
    drop_layer_blur: |_| {},
    prepare_frame_layers,
    #[cfg(any(test, feature = "test-hooks"))]
    prepare_layers: |r, _, _, _, viewport| {
        r.layers.viewport = viewport;
    },
    prepare_layers_inner: |r, _, _, _, viewport, _| {
        r.layers.viewport = viewport;
    },
    prepare_layer_shader_impl: |_, _, _, _, _, _| {},
    check_layer_shaders_impl: |_, _| {},
    #[cfg(any(target_arch = "wasm32", any(test, feature = "test-hooks")))]
    precheck_layer_features: |_, _, _| {},
    set_cache_budget,
    cache_budget,
    #[cfg(any(
        target_os = "linux",
        target_os = "windows",
        any(test, feature = "test-hooks")
    ))]
    clear_layer_cache_tags: |_| {},
    invalidate_layer_format,
    #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
    report_pools,
    backdrop_frame,
    prepare_backdrops,
    give_back,
    #[cfg(any(test, feature = "test-hooks"))]
    give_back_evicting_active: |r, resident, images| give_back(r, true, resident, images),
    #[cfg(target_os = "windows")]
    clear_dx12_shader_cache: |_| 0,
    drop_shader_modules,
    #[cfg(not(target_arch = "wasm32"))]
    release_pipeline_cache,
    trim_unused,
    trim_uploads,
    has_oversized_uploads_in_flight: |r| r.uploads.has_oversized_in_flight(),
    #[cfg(any(test, feature = "test-hooks"))]
    spare_layers: |_| 0,
    sync_resident_caches: |_, out| {
        if !out.is_empty() {
            out.clear();
        }
    },
    layer_stats: |_| LayerStats::default(),
    collect_layer_and_blur_residency: |_, _, _| {},
    collect_layer_surface_residency,
    collect_layer_gpu_resources: |_, _| {},
    maybe_expire_aged_spares: |_, _| false,
    tick_retained_age_and_expire_spares: |_, _| {},
    trim_spare_to_warm: |_| {},
    sync_staging_cpu_gauge,
    sync_layers_and_staging_gauges: |r| sync_staging_cpu_gauge(r),
    sync_effect_slices,
    can_keep_unchanged_layers: |_, _, _, _| false,
    record_tiled_layer_reads: |_, _| {},
    has_pending_tile_renders: |_| false,
    sync_resident_cache_tiles: |_, out| {
        if !out.is_empty() {
            out.clear();
        }
    },
    ensure_cutout_format: |_, _, _| {},
    try_install_warmed_backdrop_blur: |_, _, _| {},
    backdrop_blur_active: || false,
    layer_shader_effects_active: || false,
};

pub(super) static DEFAULT_RENDERER_FX_HOOKS_REF: RendererFxHooks = DEFAULT_RENDERER_FX_HOOKS;

fn element_shader_eq(a: &ElementShaderDraw, b: &ElementShaderDraw) -> bool {
    a.layer_instance == b.layer_instance
        && a.state_hash == b.state_hash
        && a.param_count == b.param_count
        && a.pending == b.pending
        && a.scale.to_bits() == b.scale.to_bits()
        && a.time.to_bits() == b.time.to_bits()
        && a.logical_size.map(f32::to_bits) == b.logical_size.map(f32::to_bits)
        && a.element_rect.map(f32::to_bits) == b.element_rect.map(f32::to_bits)
        && a.spec.content_hash() == b.spec.content_hash()
        && (std::ptr::eq(a.spec.entry_point(), b.spec.entry_point())
            || a.spec.entry_point() == b.spec.entry_point())
        && (std::ptr::eq(a.spec.source(), b.spec.source()) || a.spec.source() == b.spec.source())
        && a.params
            .iter()
            .zip(&b.params)
            .all(|(x, y)| x.map(f32::to_bits) == y.map(f32::to_bits))
}

fn set_backdrop_filters(r: &mut Renderer, filters: &[BackdropFilterDraw]) {
    r.layers.pending_backdrop_filters.clear();
    r.layers.pending_backdrop_filters.extend_from_slice(filters);
    if !r
        .layers
        .pending_backdrop_filters
        .is_sorted_by_key(|f| f.instance)
    {
        rune_core::sort::small_sort_unstable_by(&mut r.layers.pending_backdrop_filters, |a, b| {
            a.instance < b.instance
        });
    }
}

fn set_effect_backdrops(r: &mut Renderer, draws: &[EffectBackdropDraw]) {
    if r.layers.effect_backdrops.pending.as_slice() == draws {
        return;
    }
    r.layers.effect_backdrops.pending.clear();
    r.layers.effect_backdrops.pending.extend_from_slice(draws);
    if !r.layers.effect_backdrops.pending.is_sorted_by_key(|d| d.at) {
        rune_core::sort::small_sort_unstable_by(&mut r.layers.effect_backdrops.pending, |a, b| {
            a.at < b.at
        });
    }
}

fn effect_backdrop_at(r: &Renderer, at: u32) -> Option<&EffectBackdropDraw> {
    let pending = &r.layers.effect_backdrops.pending;
    let idx = pending.binary_search_by_key(&at, |d| d.at).ok()?;
    pending.get(idx)
}

fn prepare_effect_backdrops(r: &mut Renderer, _: &[Instance], _: (u32, u32)) {
    r.layers.effect_backdrops.planned.clear();
}

fn warm_effects(r: &mut Renderer, device: &rune_gpu::Device) {
    #[cfg(not(target_arch = "wasm32"))]
    {
        if r.is_host_lost_or_terminal_failed() {
            return;
        }
        #[cfg(target_os = "android")]
        if r.defer_effects_for_android_windfoil(device) {
            return;
        }
        r.warm_element_shaders(device);
        r.effect_warm.consumed = true;
        r.take_pinned();
        maybe_drop_startup_shader_modules(r, device);
    }
    #[cfg(target_arch = "wasm32")]
    let _ = (r, device);
}

#[cfg(not(target_arch = "wasm32"))]
fn maybe_drop_startup_shader_modules(r: &mut Renderer, _: &rune_gpu::Device) {
    if !r.effect_warm.startup_dropped && r.pinned.is_some() && !r.pinned_building.is_building() {
        r.effect_warm.startup_dropped = true;
        drop_shader_modules(r);
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn bench_trigger_effect_warm(r: &mut Renderer, device: &rune_gpu::Device) {
    warm_effects(r, device);
}

fn add_layer_format(r: &mut Renderer, device: &rune_gpu::Device, format: rune_gpu::TextureFormat) {
    if r.layers.core_composites.iter().any(|(f, _)| *f == format) {
        return;
    }
    if let Some(pipe) = r.warp_pinned_layer_composite(
        device,
        format,
        "layer composite",
        crate::blend_state(Blend::SourceOver),
    ) {
        r.layers.core_composites.push((format, pipe));
    }
}

fn layer_composite_pipeline(
    r: &Renderer,
    format: rune_gpu::TextureFormat,
) -> &rune_gpu::RenderPipeline {
    #[cfg(feature = "frame-profile")]
    let allowed = crate::pinned_forced() != Some(false);
    #[cfg(not(feature = "frame-profile"))]
    let allowed = true;
    if allowed
        && format == r.format
        && let Some(p) = r
            .pinned
            .as_deref()
            .and_then(|p| p.get(variant::PINNED_SLOT_LAYER))
            .and_then(Option::as_ref)
    {
        return p;
    }
    if let Some((_, p)) = r.layers.core_composites.iter().find(|(f, _)| *f == format) {
        return p;
    }
    r.extra
        .iter()
        .find(|(f, _)| *f == format)
        .map_or(&r.pipeline, |(_, p)| p)
}

fn draw_layer_range(
    r: &Renderer,
    pass: &mut ActivePass<'_, '_>,
    format: rune_gpu::TextureFormat,
    range: Range<u32>,
    target: Option<usize>,
    hook: &mut EffectBackdropHook<'_>,
) {
    r.draw_plain(
        pass,
        format,
        range.clone(),
        target,
        range.end == r.count,
        hook,
    );
}

fn validate_layer_range(r: &Renderer, range: &Range<u32>) {
    assert!(
        range.start <= r.count && range.end <= r.count,
        "draw_range {range:?} exceeds instance count {}",
        r.count
    );
}

fn draw_culled_layer_runs(
    r: &Renderer,
    pass: &mut ActivePass<'_, '_>,
    format: rune_gpu::TextureFormat,
    runs: &[Range<u32>],
    hook: &mut EffectBackdropHook<'_>,
    _: &mut Vec<usize>,
) {
    for run in runs {
        r.draw_plain(pass, format, run.clone(), None, run.end == r.count, hook);
    }
}

fn prepare_frame_layers(
    r: &mut Renderer,
    _: &rune_gpu::Device,
    _: &rune_gpu::Queue,
    _: &[Instance],
    viewport: (u32, u32),
    _: &rune_staging::Staging,
    _: &mut dyn GlyphAtlas,
    _: bool,
    _: bool,
    _: Option<usize>,
    _: bool,
    _: u64,
) {
    r.layers.viewport = viewport;
}

fn sync_effect_slices(
    r: &mut Renderer,
    shaders: &[ElementShaderDraw],
    masks: &[LayerMaskDraw],
    motion_blurs: &[LayerMotionBlurDraw],
    scroll_fade_blurs: &[LayerScrollFadeBlurDraw],
    drop_shadows: &[LayerDropShadowDraw],
    backdrop_filters: &[BackdropFilterDraw],
) {
    if r.layers.pending_shaders.len() != shaders.len()
        || !r
            .layers
            .pending_shaders
            .iter()
            .zip(shaders)
            .all(|(a, b)| element_shader_eq(a, b))
    {
        r.set_element_shaders(shaders);
    }
    if r.layers.pending_masks.as_slice() != masks {
        r.set_layer_masks(masks);
    }
    if r.layers.pending_motion_blurs.as_slice() != motion_blurs {
        r.set_layer_motion_blurs(motion_blurs);
    }
    if r.layers.pending_scroll_fade_blurs.as_slice() != scroll_fade_blurs {
        r.set_layer_scroll_fade_blurs(scroll_fade_blurs);
    }
    if r.layers.pending_drop_shadows.as_slice() != drop_shadows {
        r.set_layer_drop_shadows(drop_shadows);
    }
    if r.layers.pending_backdrop_filters.as_slice() != backdrop_filters {
        set_backdrop_filters(r, backdrop_filters);
    }
}

fn set_cache_budget(r: &mut Renderer, bytes: u64) {
    r.layers.budget_sync = BudgetSync::Explicit;
    r.layers.cache_budget = bytes;
}

fn cache_budget(r: &Renderer) -> u64 {
    match r.layers.budget_sync {
        BudgetSync::Default(applied) if r.layers.cache_budget == applied => {
            default_cache_budget_for_bpp(
                r.layer_format()
                    .block_copy_size(None)
                    .map_or(BUDGET_REF_BPP, u64::from),
            )
        }
        _ => r.layers.cache_budget,
    }
}

fn invalidate_layer_format(r: &mut Renderer, old_layer_fmt: rune_gpu::TextureFormat) {
    r.disarm_pose();
    r.layers.core_composites.clear();
    r.layers.scaled_pad = None;
    r.layers.element_shaders = None;
    r.element_shader_worker.cancel_pending();
    if !r.layers.is_explicit_format(old_layer_fmt) {
        r.extra.retain(|(f, _)| *f != old_layer_fmt);
        if old_layer_fmt != r.format {
            r.backdrops.retain(|bd| bd.format != old_layer_fmt);
        }
    }
    r.invalidate_damage();
    r.backdrop_blur = None;
    r.effect_warm.shader_changed();
    r.breakers.reset_all();
    sync_staging_cpu_gauge(r);
}

#[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
fn report_pools(r: &Renderer) {
    static POOLS: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
    static ONCE: std::sync::Once = std::sync::Once::new();
    let tb = crate::residency::texture_logical_bytes;
    let pool = |name: &str, ts: &mut dyn Iterator<Item = u64>| {
        let (n, bytes) = ts.fold((0, 0), |(n, b), x| (n + 1, b + x));
        format!("{name} {n} {bytes}\n")
    };
    let (mut img_n, mut img_b) = (0usize, 0u64);
    r.for_each_unique_image_texture(|_, t| {
        img_n += 1;
        img_b += tb(t);
    });
    *POOLS.lock().unwrap_or_else(|e| e.into_inner()) = [
        "layer-live 0 0\nlayer-cache-live 0 0\nlayer-retained 0 0\nlayer-spare 0 0\n".into(),
        pool("backdrops", &mut r.backdrops.iter().map(|b| tb(&b.texture))),
        pool(
            "glyph-atlas",
            &mut std::iter::once(r.atlas.as_ref())
                .chain(r.atlas_pages.iter().map(|p| p.0.as_ref()))
                .map(tb),
        ),
        format!("image-pages {img_n} {img_b}\n"),
        r.format_residency_pools(),
    ]
    .concat();
    ONCE.call_once(|| {
        procwatch::alloc::sites::contribute("rune-gpu", || {
            POOLS.lock().unwrap_or_else(|e| e.into_inner()).clone()
        });
    });
}

fn backdrop_frame(r: &Renderer, (vw, vh): (u32, u32), _: bool) -> ([u32; 2], [u32; 2]) {
    if r.effects
        .iter()
        .any(|(_, i)| i.kind() != Some(Kind::BackdropBlur) && i.params[0] != 0.0)
    {
        return ([0, 0], [vw.max(1), vh.max(1)]);
    }
    ([0, 0], [pass::BACKDROP_STEP, pass::BACKDROP_STEP])
}

fn prepare_backdrops(
    r: &mut Renderer,
    device: &rune_gpu::Device,
    viewport: (u32, u32),
    cull_root_blurs: bool,
) {
    if r.effects.is_empty() && r.backdrops.is_empty() {
        r.backdrop_used = false;
        return;
    }
    let main_used = r
        .effects
        .iter()
        .any(|(_, i)| i.kind() != Some(Kind::BackdropBlur) && i.params[0] != 0.0);
    r.backdrop_used = main_used;
    let (main_format, layer_fmt) = (r.format, r.layer_format());
    let explicit_layer_target = r.layers.is_explicit_format(layer_fmt);
    if main_used {
        let (origin, size) = backdrop_frame(r, viewport, cull_root_blurs);
        r.ensure_backdrop(device, main_format, origin, size);
        for index in 0..r.extra.len() {
            let fmt = r.extra[index].0;
            if fmt != layer_fmt || explicit_layer_target {
                r.ensure_backdrop(device, fmt, origin, size);
            }
        }
    }
    let extra = &r.extra;
    r.backdrops.retain_mut(|bd| {
        let is_main_extra = (bd.format != layer_fmt || explicit_layer_target)
            && extra.iter().any(|(f, _)| *f == bd.format);
        (main_used && (bd.format == main_format || is_main_extra))
            || bd.retention.step(pass::BackdropRetentionEvent::Unused)
                == pass::BackdropRetentionEffect::Keep
    });
}

fn shader_cache_for_trim(r: &Renderer) -> Option<crate::pipelines::cache::CacheHandle> {
    #[cfg(not(target_arch = "wasm32"))]
    {
        r.pipeline_cache.as_ref()?.upgrade()
    }
    #[cfg(target_arch = "wasm32")]
    {
        crate::pipelines::cache::for_device(&r.live_device_for_trim()?)
    }
}

fn apply_shader_purge(r: &mut Renderer, effect: ShaderEffect) {
    if effect != ShaderEffect::Keep {
        r.shader = None;
    }
}

fn drop_shader_modules(r: &mut Renderer) {
    if let Some(cache) = shader_cache_for_trim(r) {
        cache.drop_shader_modules();
    }
    apply_shader_purge(r, ShaderEffect::Purge);
}

#[cfg(not(target_arch = "wasm32"))]
fn release_pipeline_cache(r: &mut Renderer) {
    #[cfg(any(target_os = "android", target_os = "linux", target_os = "macos", target_os = "windows"))]
    if let Some(cache) = r.pipeline_cache.as_ref().and_then(std::sync::Weak::upgrade) {
        cache.release_disk_cache();
    }
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    if let Some(device) = r.live_device_for_trim() {
        rune_gpu::metal::drop_builtin_shader_library(&device);
    }
    r.trim_metal_spares_at_rest();
}

fn give_back(r: &mut Renderer, all: bool, _: &mut HashMap<u64, u64>, images: &ImageAtlas) -> bool {
    let released_damage = if all {
        r.release_damage_retained()
    } else {
        r.trim_damage_idle()
    };
    r.release_gpu_timer();
    if all {
        if images.is_gpu_budget_active() {
            let _ = r.reset_drawn_frame_buffers_for_give_back();
            r.prune_images(images);
        } else {
            r.clear_images();
            #[cfg(not(target_arch = "wasm32"))]
            let _ = crate::upload::worker::evict_stale_for_device(
                r.device_key.as_u64(),
                &Default::default(),
                rune_core::time::now(),
                crate::upload::worker::REST_EVICT_STALE_AGE,
            );
        }
        #[cfg(not(target_arch = "wasm32"))]
        r.cancel_lcd_build();
        r.uploads.give_back_rect();
        r.uploads.give_back_instances();
    } else {
        r.prune_images(images);
        #[cfg(not(target_arch = "wasm32"))]
        if !images.is_gpu_budget_active() {
            let keep = images.active_gpu_slot_ptrs();
            let _ = crate::upload::worker::evict_stale_for_device(
                r.device_key.as_u64(),
                &keep,
                rune_core::time::now(),
                crate::upload::worker::REST_EVICT_STALE_AGE,
            );
        }
        r.uploads.shrink_idle();
        #[cfg(not(target_arch = "wasm32"))]
        r.clear_damage_loop_units();
    }
    r.backdrops.clear();
    r.layers.scaled_pad = None;
    r.backdrop_blur = None;
    crate::upload::drain_pending_head_drops();
    r.shrink_idle_text_textures();
    if !all {
        r.uploads.trim_oversized();
    }
    r.disarm_pose();
    r.trim_unused_surfaces();
    #[cfg(not(target_arch = "wasm32"))]
    {
        r.reap_lcd_workers();
        r.reap_compact_glyph_workers();
    }
    drop_shader_modules(r);
    #[cfg(not(target_arch = "wasm32"))]
    release_pipeline_cache(r);
    sync_staging_cpu_gauge(r);
    #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
    report_pools(r);
    released_damage
}

fn trim_unused(r: &mut Renderer, _: &mut HashMap<u64, u64>, images: &ImageAtlas) {
    let now = rune_core::time::now();
    r.trim_damage_active_at(now);
    let _ = r.trim_unfocused_resources(now);
    r.prune_images(images);
    #[cfg(not(target_arch = "wasm32"))]
    if !images.is_gpu_budget_active() && !r.uploads.block_images.standalone_textures.is_empty() {
        crate::upload::worker::touch_active_for_device(
            r.device_key.as_u64(),
            &images.active_gpu_slot_ptrs(),
            now,
        );
    }
    if !r.backdrop_used {
        r.backdrops.clear();
    } else {
        r.backdrops
            .retain(|bd| bd.retention == pass::BackdropRetention::Active);
    }
    r.trim_scaled_pad_scratch();
    r.backdrop_blur = None;
    r.shrink_idle_text_textures();
    r.disarm_pose();
    r.uploads.trim_oversized();
    #[cfg(not(target_arch = "wasm32"))]
    let startup_settled = r.pinned.is_some() && !r.pinned_building.is_building();
    #[cfg(target_arch = "wasm32")]
    let startup_settled = true;
    if startup_settled && let Some(cache) = shader_cache_for_trim(r) {
        cache.trim_shader_modules(now, |effect| apply_shader_purge(r, effect));
    }
    let demoted = r.uploads.trim_unused_shadow(now);
    #[cfg(not(target_arch = "wasm32"))]
    if demoted {
        r.clear_damage_loop_units();
    }
    #[cfg(target_arch = "wasm32")]
    let _ = demoted;
    r.trim_unused_surfaces();
    #[cfg(not(target_arch = "wasm32"))]
    {
        r.reap_lcd_workers();
        r.reap_compact_glyph_workers();
    }
    r.trim_unused_volatile_at_rest();
    sync_staging_cpu_gauge(r);
    #[cfg(all(feature = "alloc-sites", not(target_arch = "wasm32")))]
    report_pools(r);
}

fn trim_uploads(r: &Renderer) {
    r.uploads.trim();
    sync_staging_cpu_gauge(r);
}

fn sync_staging_cpu_gauge(r: &Renderer) {
    if !procwatch::gauges_enabled() {
        return;
    }
    let staging_cpu = r
        .uploads
        .staging
        .as_ref()
        .map_or(0, rune_staging::Staging::cpu_heap_bytes)
        .saturating_add(
            r.uploads
                .frame_writes
                .as_ref()
                .map_or(0, rune_staging::Staging::cpu_heap_bytes),
        );
    r.layers
        .staging_cpu_gauge
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .set(staging_cpu);
}

fn collect_layer_surface_residency(
    r: &Renderer,
    tally: &mut LayerTally<'_>,
    _: &mut OwnerResidency,
) {
    if let Some((dmg_bytes, dmg_count, current)) = r.retained_damage_residency_with_count() {
        let used = if current { dmg_bytes } else { 0 };
        if current && cfg!(target_arch = "wasm32") {
            tally.add_pinned(C::RetainedDamage, dmg_bytes, used, dmg_count);
        } else {
            tally.add_evictable(C::RetainedDamage, dmg_bytes, used, dmg_count);
        }
    }
}
