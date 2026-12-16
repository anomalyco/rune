//! Lazy `OnceLock` dispatch table for custom `El::shader` pipeline preparation, encoding,
//! post-first-frame prewarming, and worker lifecycle in `rune-render`.
//!
//! When an application never constructs or prewarms an `ElementShader`, Thin LTO folds
//! `ELEMENT_SHADER_RENDER_HOOK.get()` to `None` and dead-strips `element_shader::Cache`,
//! `CompileWorker`'s thread pool, WGSL prelude composition, and shader scratch encoding.

use std::sync::OnceLock;

use super::{Cache, CompileWorker, Scratch};
use crate::Renderer;

/// Dispatch table for custom element-shader rendering and worker operations.
pub(crate) struct ElementShaderRenderHooks {
    pub(crate) warm_element_shaders: fn(&mut Renderer, &rune_gpu::Device),
    #[cfg_attr(not(any(feature = "layer-effects", test)), allow(dead_code))]
    pub(crate) check_layer_shaders: fn(&mut Renderer, &rune_gpu::Device),
    #[cfg_attr(not(any(feature = "layer-effects", test)), allow(dead_code))]
    pub(crate) prepare_layer_shader:
        fn(&mut Renderer, &rune_gpu::Device, &rune_staging::Staging, usize, usize, [f32; 4]),
    #[cfg_attr(not(any(feature = "layer-effects", test)), allow(dead_code))]
    pub(crate) encode_layer_shader:
        fn(&Cache, &mut rune_gpu::CommandEncoder, &Scratch, &rune_gpu::TextureView),
    pub(crate) cancel_worker_pending: fn(&mut CompileWorker),
    pub(crate) detach_shared_watchers: fn(&mut CompileWorker),
}

static ELEMENT_SHADER_RENDER_HOOK: OnceLock<ElementShaderRenderHooks> = OnceLock::new();

/// Registers the custom element-shader render/worker hooks once on first shader use or prewarm.
#[inline]
pub fn register_element_shader_render() {
    if ELEMENT_SHADER_RENDER_HOOK.get().is_some() {
        return;
    }
    register_element_shader_render_cold();
}

#[cold]
#[inline(never)]
fn register_element_shader_render_cold() {
    ELEMENT_SHADER_RENDER_HOOK
        .set(ElementShaderRenderHooks {
            warm_element_shaders: Renderer::warm_element_shaders_impl,
            check_layer_shaders: Renderer::check_layer_shaders_impl,
            prepare_layer_shader: Renderer::prepare_layer_shader_impl,
            encode_layer_shader: Cache::encode,
            cancel_worker_pending: CompileWorker::cancel_pending_impl,
            detach_shared_watchers: CompileWorker::detach_shared_watchers_impl,
        })
        .ok();
}

/// Returns the registered element-shader render hooks, lazily initializing them when
/// `rune_core::render_used::element_shader_used` is latched, or `None` when no shader entrypoint
/// has run.
#[inline(always)]
pub(crate) fn get() -> Option<&'static ElementShaderRenderHooks> {
    if let Some(h) = ELEMENT_SHADER_RENDER_HOOK.get() {
        return Some(h);
    }
    if rune_core::render_used::element_shader_used() {
        register_element_shader_render_cold();
        return ELEMENT_SHADER_RENDER_HOOK.get();
    }
    None
}

/// Test-only inspection of whether `ELEMENT_SHADER_RENDER_HOOK` has been registered (including
/// via the `rune_core::render_used::element_shader_used` latch).
#[cfg(any(test, feature = "test-hooks"))]
#[inline]
pub fn element_shader_render_registered() -> bool {
    get().is_some()
}
