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
#[doc(hidden)]
pub struct ElementShaderRenderHooks {
    pub warm_element_shaders: fn(&mut Renderer, &rune_gpu::Device),
    pub check_layer_shaders: fn(&mut Renderer, &rune_gpu::Device),
    pub prepare_layer_shader:
        fn(&mut Renderer, &rune_gpu::Device, &rune_staging::Staging, usize, usize, [f32; 4]),
    pub encode_layer_shader:
        fn(&Cache, &mut rune_gpu::CommandEncoder, &Scratch, &rune_gpu::TextureView),
    pub has_working_layer_shader: fn(&Cache, u64, rune_gpu::TextureFormat) -> bool,
    pub can_draw_layer_shader_in_place: fn(&Cache, &Scratch, rune_gpu::TextureFormat) -> bool,
    pub draw_layer_shader_in_place: fn(&Cache, &mut rune_gpu::RenderPass<'_>, &Scratch),
    pub cancel_worker_pending: fn(&mut CompileWorker),
    pub detach_shared_watchers: fn(&mut CompileWorker),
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
            has_working_layer_shader: Cache::has_working_pipeline,
            can_draw_layer_shader_in_place: Cache::can_draw_in_place,
            draw_layer_shader_in_place: Cache::draw_in_place,
            cancel_worker_pending: CompileWorker::cancel_pending_impl,
            detach_shared_watchers: CompileWorker::detach_shared_watchers_impl,
        })
        .ok();
}

/// Returns the registered element-shader render hooks, lazily initializing them when
/// `rune_core::render_used::element_shader_used` is latched, or `None` when no shader entrypoint
/// has run.
#[inline(always)]
#[doc(hidden)]
pub fn get() -> Option<&'static ElementShaderRenderHooks> {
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
