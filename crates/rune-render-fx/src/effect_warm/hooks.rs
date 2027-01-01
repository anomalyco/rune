//! Lazy `OnceLock` dispatch table for background effect-pipeline prewarming (`EffectWarm`).
//!
//! When an application never enables `PrewarmEffects`, Thin LTO folds `EFFECT_WARM_HOOK.get()`
//! to `None` and dead-strips the background warming worker, pacing helpers, and warm-harvesting
//! paths cleanly while still settling `EffectWarm::state` to `State::Consumed` for post-startup
//! shader-module reclamation.

use std::sync::OnceLock;

#[cfg(not(target_arch = "wasm32"))]
use super::EffectWarm;
#[cfg(not(target_arch = "wasm32"))]
use super::EffectWarmSlotFxExt as _;
#[cfg(not(target_arch = "wasm32"))]
use super::worker::EffectWarmWorkerFxExt as _;
#[cfg(not(target_arch = "wasm32"))]
use crate::layers::LayersFxSlotExt as _;
use super::PrewarmEffects;
#[cfg(not(target_arch = "wasm32"))]
use crate::{Renderer, backdrop_blur, breaker, layers};

/// Dispatch table for background effect-pipeline prewarming.
#[cfg(not(target_arch = "wasm32"))]
pub(crate) struct EffectWarmHooks {
    pub(crate) warm_effects_spawn: fn(&mut Renderer, &rune_gpu::Device),
    pub(crate) poll_effect_warm: fn(&mut Renderer),
    pub(crate) shader_changed: fn(&mut EffectWarm),
    pub(crate) harvest_warmed_feature:
        fn(&mut Renderer, &rune_gpu::Device, breaker::Feature) -> Option<breaker::Verdict>,
    pub(crate) harvest_warmed_backdrop_blur:
        fn(&mut Renderer) -> Option<backdrop_blur::WarmedBackdropBlur>,
    pub(crate) harvest_warmed_affine: fn(&mut Renderer) -> Option<layers::affine::AffinePipelines>,
    pub(crate) harvest_warmed_mask: fn(&mut Renderer) -> Option<layers::mask::MaskPipelines>,
    pub(crate) harvest_warmed_blend_modes: fn(&mut Renderer) -> Option<super::WarmedBlendModes>,
    pub(crate) harvest_warmed_scroll_fade_blur:
        fn(&mut Renderer) -> Option<layers::scroll_fade_blur::ScrollFadeBlurPipelines>,
    pub(crate) drop_active: fn(&mut EffectWarm),
    #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
    pub(crate) run_worker_for_cache: fn(super::WarmJob, bool),
}

#[cfg(target_arch = "wasm32")]
pub(crate) struct EffectWarmHooks;

static EFFECT_WARM_HOOK: OnceLock<EffectWarmHooks> = OnceLock::new();

/// Registers the background effect-warming hooks once on first non-empty `PrewarmEffects` request.
#[inline]
pub fn register_effect_warm() {
    if EFFECT_WARM_HOOK.get().is_some() {
        return;
    }
    register_effect_warm_cold();
}

#[cold]
#[inline(never)]
fn register_effect_warm_cold() {
    #[cfg(not(target_arch = "wasm32"))]
    let hooks = EffectWarmHooks {
        warm_effects_spawn: Renderer::warm_effects_spawn_impl,
        poll_effect_warm: Renderer::poll_effect_warm_impl,
        shader_changed: EffectWarm::shader_changed_impl,
        harvest_warmed_feature: Renderer::harvest_warmed_feature_impl,
        harvest_warmed_backdrop_blur: Renderer::harvest_warmed_backdrop_blur_impl,
        harvest_warmed_affine: Renderer::harvest_warmed_affine_impl,
        harvest_warmed_mask: Renderer::harvest_warmed_mask_impl,
        harvest_warmed_blend_modes: Renderer::harvest_warmed_blend_modes_impl,
        harvest_warmed_scroll_fade_blur: Renderer::harvest_warmed_scroll_fade_blur_impl,
        drop_active: EffectWarm::drop_active_impl,
        #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
        run_worker_for_cache: super::worker::run_worker,
    };
    #[cfg(not(target_arch = "wasm32"))]
    crate::layers_core::fx_hooks::register_fx_windfoil_warm_hooks(fx_windfoil_warm_hooks_table());
    #[cfg(target_arch = "wasm32")]
    let hooks = EffectWarmHooks;
    EFFECT_WARM_HOOK.set(hooks).ok();
}

/// Typed FX wrappers over [`crate::pipelines::cache::DevicePipelineCache`]'s type-erased
/// `layer_blur` and `blur_atlas` cache entries.
#[doc(hidden)]
pub trait DevicePipelineCacheFxExt {
    fn get_layer_blur(
        &self,
        format: rune_gpu::TextureFormat,
        precompiled: bool,
    ) -> Option<crate::layer_blur::Pipeline>;

    fn put_layer_blur(
        &self,
        format: rune_gpu::TextureFormat,
        precompiled: bool,
        value: crate::layer_blur::Pipeline,
    );

    fn get_blur_atlas(
        &self,
        uber: crate::pipelines::cache::UberKey,
        layer_format: rune_gpu::TextureFormat,
        surface_format: rune_gpu::TextureFormat,
    ) -> Option<crate::layers::blur_atlas::BlurAtlasPipelines>;

    fn put_blur_atlas(
        &self,
        uber: crate::pipelines::cache::UberKey,
        layer_format: rune_gpu::TextureFormat,
        surface_format: rune_gpu::TextureFormat,
        value: crate::layers::blur_atlas::BlurAtlasPipelines,
    );
}

impl DevicePipelineCacheFxExt for crate::pipelines::cache::DevicePipelineCache {
    #[inline]
    fn get_layer_blur(
        &self,
        format: rune_gpu::TextureFormat,
        precompiled: bool,
    ) -> Option<crate::layer_blur::Pipeline> {
        self.get_layer_blur_erased(format, precompiled)?.downcast_clone()
    }

    #[inline]
    fn put_layer_blur(
        &self,
        format: rune_gpu::TextureFormat,
        precompiled: bool,
        value: crate::layer_blur::Pipeline,
    ) {
        self.put_layer_blur_erased(
            format,
            precompiled,
            crate::pipelines::cache::ErasedCachedEntry::new(value, 5, 1, 1),
        );
    }

    #[inline]
    fn get_blur_atlas(
        &self,
        uber: crate::pipelines::cache::UberKey,
        layer_format: rune_gpu::TextureFormat,
        surface_format: rune_gpu::TextureFormat,
    ) -> Option<crate::layers::blur_atlas::BlurAtlasPipelines> {
        self.get_blur_atlas_erased(uber, layer_format, surface_format)?.downcast_clone()
    }

    #[inline]
    fn put_blur_atlas(
        &self,
        uber: crate::pipelines::cache::UberKey,
        layer_format: rune_gpu::TextureFormat,
        surface_format: rune_gpu::TextureFormat,
        value: crate::layers::blur_atlas::BlurAtlasPipelines,
    ) {
        let pipelines = value.pipeline_count();
        self.put_blur_atlas_erased(
            uber,
            layer_format,
            surface_format,
            crate::pipelines::cache::ErasedCachedEntry::new(value, pipelines, 3, 1),
        );
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn fx_windfoil_warm_hooks_table() -> crate::layers_core::fx_hooks::FxWindfoilWarmHooks {
    #[allow(clippy::needless_update)]
    crate::layers_core::fx_hooks::FxWindfoilWarmHooks {
        #[cfg(any(target_os = "android", test, feature = "test-hooks"))]
        run_chained: run_chained_effect_warm_impl,
        can_harvest: can_harvest_chained_effects,
        install_retained: install_retained_effects_for_renderer,
        ..crate::layers_core::fx_hooks::DEFAULT_FX_WINDFOIL_WARM_HOOKS
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn can_harvest_chained_effects(renderer: &Renderer) -> bool {
    let is_idle = renderer
        .effect_warm
        .state_ref()
        .map_or(!renderer.effect_warm.consumed, |ew| {
            matches!(ew.state, super::State::Idle)
        });
    is_idle && !renderer.effect_warm.effective_wanted().is_empty()
}

#[cfg(not(target_arch = "wasm32"))]
fn install_retained_effects(
    effect_warm: &mut EffectWarm,
    mut warmed: Box<dyn crate::layers_core::fx_hooks::ErasedWarmedEffects>,
    built: PrewarmEffects,
    has_blur_atlas: bool,
) -> bool {
    warmed.prune(built, has_blur_atlas);
    effect_warm.state = if warmed.is_empty() {
        super::State::Consumed
    } else {
        let Ok(warmed) = warmed.into_any().downcast::<super::WarmedEffects>() else {
            return false;
        };
        super::State::Ready(*warmed)
    };
    true
}

#[cfg(not(target_arch = "wasm32"))]
fn install_retained_effects_for_renderer(
    renderer: &mut Renderer,
    warmed: Box<dyn crate::layers_core::fx_hooks::ErasedWarmedEffects>,
    built: PrewarmEffects,
) -> bool {
    let has_blur_atlas = renderer
        .layers
        .fx
        .layers_ref()
        .is_some_and(|fx| fx.blur_atlas.pipelines.is_some());
    let ew = renderer.effect_warm.state_or_init();
    install_retained_effects(ew, warmed, built, has_blur_atlas)
}

/// Harvests retained chained `WarmedEffects` matching `(format, layer_format)`, prunes any
/// pipelines already built on the renderer's active layout, and installs the remainder directly
/// into `effect_warm` (`State::Ready` or `State::Consumed`).
#[cfg(all(test, not(target_arch = "wasm32")))]
pub(crate) fn harvest_retained_effects_into(
    coord: &crate::variant::windfoil_warm::WindfoilWarmCoordinator,
    effect_warm: &mut EffectWarm,
    format: rune_gpu::TextureFormat,
    layer_format: rune_gpu::TextureFormat,
    built: PrewarmEffects,
    has_blur_atlas: bool,
) -> bool {
    if !matches!(effect_warm.state, super::State::Idle) || effect_warm.wanted.is_empty() {
        return false;
    }
    let Some(warmed) = coord.take_warmed_effects_for(format, layer_format) else {
        return false;
    };
    install_retained_effects(effect_warm, warmed, built, has_blur_atlas)
}

#[cfg(all(not(target_arch = "wasm32"), any(target_os = "android", test, feature = "test-hooks")))]
fn run_chained_effect_warm_impl(
    device: rune_gpu::Device,
    built: &crate::variant::Built,
    uber_key: crate::pipelines::cache::UberKey,
    plan: crate::layers_core::fx_hooks::DeferredEffectPlan,
    cancel: &std::sync::Arc<std::sync::atomic::AtomicBool>,
) -> Option<crate::layers_core::fx_hooks::RetainedWarmedEffects> {
    use std::sync::atomic::Ordering;
    use std::sync::{Arc, Mutex};

    if plan.wanted.is_empty() || cancel.load(Ordering::Acquire) {
        return None;
    }
    let hooks = get()?;
    let (sender, receiver) = std::sync::mpsc::channel();
    let job = super::WarmJob {
        device: device.clone(),
        layout: built.layout.clone(),
        bind_layout: built.bind_layout.clone(),
        shader: plan.wanted.needs_uber_shader().then(|| built.shader.clone()).flatten(),
        uber_key,
        is_software_adapter: matches!(device.adapter_info().device_type, rune_gpu::DeviceType::Cpu),
        format: plan.format,
        layer_format: plan.layer_format,
        vertex_entry: "vs",
        plan: plan.wanted,
        cancel: Arc::clone(cancel),
        link: Arc::new(super::pace::Link::default()),
        rest: (std::time::Duration::ZERO, std::time::Duration::ZERO),
        sender,
        timing: Arc::new(Mutex::new(None)),
        observer_id: plan.observer_id,
        #[cfg(any(test, feature = "test-hooks"))]
        refuse: None,
        #[cfg(any(test, feature = "test-hooks"))]
        on_step: None,
        #[cfg(any(test, feature = "test-hooks"))]
        on_build: None,
    };
    (hooks.run_worker_for_cache)(job, plan.prefer_backdrop_blit);
    let mut merged = super::WarmedEffects::default();
    while let Ok(part) = receiver.try_recv() {
        merged.merge(part);
    }
    drop(receiver);
    crate::pipelines::cache::flush_pipeline_cache_async(&device);
    (!cancel.load(Ordering::Acquire)).then(|| {
        crate::layers_core::fx_hooks::RetainedWarmedEffects {
            format: plan.format,
            layer_format: plan.layer_format,
            effects: Box::new(merged),
        }
    })
}

/// Registers `EFFECT_WARM_HOOK` plus only the specific effect hooks requested in `effects`.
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
            .without(PrewarmEffects::PLUS_LIGHTER)
            .without(PrewarmEffects::BLEND_MODES);
        if shader_layer.is_empty() {
            crate::layers::register_layer_isolation();
        } else {
            crate::layers::register_layer_effects();
        }
    }
}

/// Returns the registered effect-warm hooks, lazily initializing them when
/// `rune_core::render_used::effect_warm_used` is latched, or `None` if no prewarm entrypoint has
/// run.
#[cfg(not(target_arch = "wasm32"))]
#[inline(always)]
pub(crate) fn get() -> Option<&'static EffectWarmHooks> {
    if let Some(h) = EFFECT_WARM_HOOK.get() {
        return Some(h);
    }
    if rune_core::render_used::effect_warm_used() {
        register_effect_warm_cold();
        return EFFECT_WARM_HOOK.get();
    }
    None
}

#[inline]
pub(crate) fn is_registered() -> bool {
    if EFFECT_WARM_HOOK.get().is_some() {
        return true;
    }
    if rune_core::render_used::effect_warm_used() {
        register_effect_warm_cold();
        return EFFECT_WARM_HOOK.get().is_some();
    }
    false
}

impl EffectWarmHooksFxExt for crate::Renderer {
    /// Internal host setter used by window/surface setup after `App::prewarm_effects` /
    /// `WindowSpec::prewarm_effects` already registered any non-empty requested hooks, avoiding
    /// statically rooting `effect_warm` in plain apps that keep `PrewarmEffects::NONE`.
    fn set_prewarm_effects_if_hooked(&mut self, effects: PrewarmEffects) {
        debug_assert!(
            effects.is_empty() || is_registered(),
            "non-empty PrewarmEffects passed to set_prewarm_effects_if_hooked without EFFECT_WARM_HOOK registered"
        );
        self.effect_warm.set_wanted(effects);
    }
}

#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait EffectWarmHooksFxExt {
    fn set_prewarm_effects_if_hooked(&mut self, p0: PrewarmEffects);
}

/// Test-only inspection of whether `EFFECT_WARM_HOOK` has been registered.
#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub fn effect_warm_registered() -> bool {
    is_registered()
}

#[cfg(not(target_arch = "wasm32"))]
impl EffectWarmHooks2FxExt for crate::Renderer {
    fn warm_effects(&mut self, device: &rune_gpu::Device) {
        if self.is_host_lost_or_terminal_failed() {
            return;
        }
        #[cfg(target_os = "android")]
        if self.defer_effects_for_android_windfoil(device) {
            return;
        }
        self.warm_element_shaders(device);
        let mark_consumed = |slot: &mut crate::layers_core::EffectWarmSlot| {
            if let Some(ew) = slot.state_mut() {
                if matches!(ew.state, super::State::Idle) {
                    ew.state = super::State::Consumed;
                }
            } else {
                slot.consumed = true;
            }
        };
        if self.effect_warm.effective_wanted().is_empty() {
            mark_consumed(&mut self.effect_warm);
            self.take_pinned();
            self.maybe_drop_startup_shader_modules(device);
            return;
        }
        if let Some(h) = get() {
            (h.warm_effects_spawn)(self, device);
        } else {
            mark_consumed(&mut self.effect_warm);
            self.take_pinned();
            self.maybe_drop_startup_shader_modules(device);
        }
    }

    #[inline]
    fn poll_effect_warm(&mut self) {
        if let Some(h) = get() {
            (h.poll_effect_warm)(self);
        }
    }

    #[inline]
    fn harvest_warmed_feature(
        &mut self,
        device: &rune_gpu::Device,
        feature: breaker::Feature,
    ) -> Option<breaker::Verdict> {
        get().and_then(|h| (h.harvest_warmed_feature)(self, device, feature))
    }

    #[inline]
    fn harvest_warmed_affine(&mut self) -> Option<layers::affine::AffinePipelines> {
        get().and_then(|h| (h.harvest_warmed_affine)(self))
    }

    #[inline]
    fn harvest_warmed_mask(&mut self) -> Option<layers::mask::MaskPipelines> {
        get().and_then(|h| (h.harvest_warmed_mask)(self))
    }

    #[inline]
    fn harvest_warmed_blend_modes(&mut self) -> Option<super::WarmedBlendModes> {
        get().and_then(|h| (h.harvest_warmed_blend_modes)(self))
    }

    #[inline]
    fn harvest_warmed_scroll_fade_blur(
        &mut self,
    ) -> Option<layers::scroll_fade_blur::ScrollFadeBlurPipelines> {
        get().and_then(|h| (h.harvest_warmed_scroll_fade_blur)(self))
    }

    #[inline]
    fn try_harvest_warmed_blur_atlas(&mut self, device: &rune_gpu::Device) -> bool {
        is_registered()
            && layers::hooks::shader_effects()
                .is_some_and(|h| (h.try_harvest_warmed_blur_atlas)(self, device))
    }

    #[inline]
    fn harvest_warmed_backdrop_blur(&mut self) -> Option<backdrop_blur::WarmedBackdropBlur> {
        get().and_then(|h| (h.harvest_warmed_backdrop_blur)(self))
    }

    /// Hidden benchmark hook: triggers post-first-frame effect warming explicitly.
    fn bench_trigger_effect_warm(&mut self, device: &rune_gpu::Device) {
        let wanted = self.effect_warm.effective_wanted();
        if !wanted.is_empty() {
            register_for_effects(wanted);
        }
        self.warm_effects(device);
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(dead_code, clippy::too_many_arguments, clippy::type_complexity)]
pub(crate) trait EffectWarmHooks2FxExt {
    fn warm_effects(&mut self, p0: &rune_gpu::Device);
    fn poll_effect_warm(&mut self);
    fn harvest_warmed_feature(&mut self, p0: &rune_gpu::Device, p1: breaker::Feature) -> Option<breaker::Verdict>;
    fn harvest_warmed_affine(&mut self) -> Option<layers::affine::AffinePipelines>;
    fn harvest_warmed_mask(&mut self) -> Option<layers::mask::MaskPipelines>;
    fn harvest_warmed_blend_modes(&mut self) -> Option<super::WarmedBlendModes>;
    fn harvest_warmed_scroll_fade_blur(&mut self) -> Option<layers::scroll_fade_blur::ScrollFadeBlurPipelines>;
    fn try_harvest_warmed_blur_atlas(&mut self, p0: &rune_gpu::Device) -> bool;
    fn harvest_warmed_backdrop_blur(&mut self) -> Option<backdrop_blur::WarmedBackdropBlur>;
    fn bench_trigger_effect_warm(&mut self, p0: &rune_gpu::Device);
}
