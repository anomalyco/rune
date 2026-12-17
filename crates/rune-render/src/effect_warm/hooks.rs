//! Lazy `OnceLock` dispatch table for background effect-pipeline prewarming (`EffectWarm`).
//!
//! When an application never enables `PrewarmEffects`, Thin LTO folds `EFFECT_WARM_HOOK.get()`
//! to `None` and dead-strips the background warming worker, pacing helpers, and warm-harvesting
//! paths cleanly while still settling `EffectWarm::state` to `State::Consumed` for post-startup
//! shader-module reclamation.

use std::sync::OnceLock;

#[cfg(not(target_arch = "wasm32"))]
use super::EffectWarm;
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
    pub(crate) harvest_warmed_scroll_fade_blur:
        fn(&mut Renderer) -> Option<layers::scroll_fade_blur::ScrollFadeBlurPipelines>,
    pub(crate) drop_active: fn(&mut EffectWarm),
    #[cfg(any(target_os = "android", test))]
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
        harvest_warmed_scroll_fade_blur: Renderer::harvest_warmed_scroll_fade_blur_impl,
        drop_active: EffectWarm::drop_active_impl,
        #[cfg(any(target_os = "android", test))]
        run_worker_for_cache: super::worker::run_worker,
    };
    #[cfg(target_arch = "wasm32")]
    let hooks = EffectWarmHooks;
    EFFECT_WARM_HOOK.set(hooks).ok();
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
            .without(PrewarmEffects::PLUS_LIGHTER);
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
        if self.effect_warm.wanted.is_empty() {
            if matches!(self.effect_warm.state, super::State::Idle) {
                self.effect_warm.state = super::State::Consumed;
            }
            self.take_pinned();
            self.maybe_drop_startup_shader_modules(device);
            return;
        }
        if let Some(h) = get() {
            (h.warm_effects_spawn)(self, device);
        } else {
            if matches!(self.effect_warm.state, super::State::Idle) {
                self.effect_warm.state = super::State::Consumed;
            }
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
        if !self.effect_warm.wanted.is_empty() {
            register_for_effects(self.effect_warm.wanted);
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
    fn harvest_warmed_scroll_fade_blur(&mut self) -> Option<layers::scroll_fade_blur::ScrollFadeBlurPipelines>;
    fn try_harvest_warmed_blur_atlas(&mut self, p0: &rune_gpu::Device) -> bool;
    fn harvest_warmed_backdrop_blur(&mut self) -> Option<backdrop_blur::WarmedBackdropBlur>;
    fn bench_trigger_effect_warm(&mut self, p0: &rune_gpu::Device);
}
