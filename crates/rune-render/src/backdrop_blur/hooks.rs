//! Lazy `OnceLock` dispatch table for `El::backdrop_blur` pyramid planning, encoding,
//! compositing, colour-matrix filtering, and pipeline warming.
//!
//! When an application never uses `El::backdrop_blur` (nor prewarms `PrewarmEffects::BACKDROP_BLUR`),
//! Thin LTO folds `BACKDROP_BLUR_HOOK.get()` to `None` and dead-strips the backdrop blur pass,
//! filter composite pass, and their WGSL shader strings cleanly.

use std::sync::OnceLock;

use super::draw::BackdropBlurDrawFxExt as _;
use super::{BackdropBlur, WarmedBackdropBlur};
use crate::effect_warm::EffectWarmFxExt as _;
use crate::{ActivePass, Instance, Renderer};

/// Dispatch table for backdrop-blur preparation, drawing, lifecycle, and warming.
#[allow(clippy::type_complexity)]
pub(crate) struct BackdropBlurHooks {
    pub(crate) has_active_backdrop_blur: fn(&Renderer, (u32, u32), bool) -> bool,
    pub(crate) prepare_backdrop_blur:
        fn(&mut Renderer, &rune_gpu::Device, &rune_gpu::Queue, &[Instance], (u32, u32), bool, bool, bool),
    pub(crate) draw_backdrop_blur: fn(
        &Renderer,
        &mut ActivePass<'_, '_>,
        rune_gpu::TextureFormat,
        u32,
        &Instance,
        Option<usize>,
        u32,
    ),
    pub(crate) from_warmed: fn(&rune_gpu::Device, WarmedBackdropBlur) -> BackdropBlur,
    pub(crate) bind_backdrop:
        fn(&mut BackdropBlur, &rune_gpu::Device, rune_gpu::TextureFormat, &rune_gpu::TextureView),
    pub(crate) unbind_backdrop: fn(&mut BackdropBlur, rune_gpu::TextureFormat),
    pub(crate) ensure_composite: fn(&mut BackdropBlur, &rune_gpu::Device, rune_gpu::TextureFormat),
    pub(crate) drop_pyramid: fn(&mut BackdropBlur),
    pub(crate) give_back: fn(&mut BackdropBlur),
    pub(crate) drop_shader_module: fn(&mut BackdropBlur),
    pub(crate) warm_backdrop_blur_pipelines: fn(&mut Renderer, &rune_gpu::Device, bool),
    pub(crate) prewarm_backdrop_blur_for_cache: fn(&crate::effect_warm::WebEffectWarmContext, &rune_gpu::Device),
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) build_warmed_for_worker: fn(
        &rune_gpu::Device,
        &rune_gpu::BindGroupLayout,
        crate::pipelines::cache::UberKey,
        rune_gpu::TextureFormat,
        rune_gpu::TextureFormat,
        bool,
        &dyn Fn() -> bool,
    ) -> Option<WarmedBackdropBlur>,
}

static BACKDROP_BLUR_HOOK: OnceLock<BackdropBlurHooks> = OnceLock::new();

/// Registers the backdrop-blur GPU pass hooks on first backdrop-blur use or prewarm.
#[inline]
pub fn register_backdrop_blur() {
    if BACKDROP_BLUR_HOOK.get().is_some() {
        return;
    }
    register_backdrop_blur_cold();
}

#[cold]
#[inline(never)]
fn register_backdrop_blur_cold() {
    rune_gpu::register_effects_metallib();
    BACKDROP_BLUR_HOOK
        .set(BackdropBlurHooks {
            has_active_backdrop_blur: Renderer::has_active_backdrop_blur_impl,
            prepare_backdrop_blur: Renderer::prepare_backdrop_blur_impl,
            draw_backdrop_blur: Renderer::draw_backdrop_blur_impl,
            from_warmed: BackdropBlur::from_warmed,
            bind_backdrop: BackdropBlur::bind_backdrop,
            unbind_backdrop: BackdropBlur::unbind_backdrop,
            ensure_composite: BackdropBlur::ensure_composite,
            drop_pyramid: BackdropBlur::drop_pyramid,
            give_back: BackdropBlur::give_back,
            drop_shader_module: BackdropBlur::drop_shader_module,
            warm_backdrop_blur_pipelines: Renderer::warm_backdrop_blur_pipelines_impl,
            prewarm_backdrop_blur_for_cache: crate::effect_warm::WebEffectWarmContext::prewarm_backdrop_blur_impl,
            #[cfg(not(target_arch = "wasm32"))]
            build_warmed_for_worker: crate::effect_warm::worker::build_backdrop_blur_impl,
        })
        .ok();
}

/// Returns the registered backdrop-blur hooks, lazily initializing them when
/// `rune_core::render_used::backdrop_blur_used` is latched, or `None` if no backdrop-blur
/// entrypoint has run.
#[inline(always)]
pub(crate) fn get() -> Option<&'static BackdropBlurHooks> {
    if let Some(h) = BACKDROP_BLUR_HOOK.get() {
        return Some(h);
    }
    if rune_core::render_used::backdrop_blur_used() {
        register_backdrop_blur_cold();
        return BACKDROP_BLUR_HOOK.get();
    }
    None
}

/// Test-only inspection of whether `BACKDROP_BLUR_HOOK` has been registered (including via the
/// `rune_core::render_used::backdrop_blur_used` latch).
#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub fn backdrop_blur_registered() -> bool {
    get().is_some()
}

#[inline]
pub(crate) fn from_warmed(
    device: &rune_gpu::Device,
    warmed: WarmedBackdropBlur,
) -> Option<Box<dyn crate::layers_core::BackdropBlurBackend>> {
    get().map(|h| Box::new((h.from_warmed)(device, warmed)) as Box<dyn crate::layers_core::BackdropBlurBackend>)
}

#[inline]
pub(crate) fn bind_backdrop(
    blur: &mut BackdropBlur,
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
    view: &rune_gpu::TextureView,
) {
    if let Some(h) = get() {
        (h.bind_backdrop)(blur, device, format, view);
    }
}

#[inline]
pub(crate) fn unbind_backdrop(blur: &mut BackdropBlur, format: rune_gpu::TextureFormat) {
    if let Some(h) = get() {
        (h.unbind_backdrop)(blur, format);
    }
}

#[inline]
pub(crate) fn ensure_composite(
    blur: &mut BackdropBlur,
    device: &rune_gpu::Device,
    format: rune_gpu::TextureFormat,
) {
    if let Some(h) = get() {
        (h.ensure_composite)(blur, device, format);
    }
}

#[inline]
pub(crate) fn drop_pyramid(blur: &mut BackdropBlur) {
    if let Some(h) = get() {
        (h.drop_pyramid)(blur);
    }
}

#[inline]
pub(crate) fn give_back(blur: &mut BackdropBlur) {
    if let Some(h) = get() {
        (h.give_back)(blur);
    }
}

#[inline]
pub(crate) fn drop_shader_module(blur: &mut BackdropBlur) {
    if let Some(h) = get() {
        (h.drop_shader_module)(blur);
    }
}
