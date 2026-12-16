//! Lazy `OnceLock` dispatch table for custom [`ElementShader`](crate::ElementShader) layer
//! emission, status polling/watching, and shader prewarming.

use super::HookSlot;
use crate::render::Instance;
use crate::runtime::{RuntimeCore, paint};

/// Dispatch table for custom [`ElementShader`](crate::ElementShader) layer emission, status
/// polling/watching, and shader prewarming.
pub(in crate::runtime) struct ShaderHooks {
    pub(in crate::runtime) emit_layer: fn(
        &mut RuntimeCore,
        &crate::el::ElementShader,
        paint::content::shader::ShaderLayerArgs,
        &mut Instance,
    ),
    pub(in crate::runtime) flush_statuses:
        fn(&mut crate::render::Renderer, &crate::render::Gpu, &mut RuntimeCore) -> bool,
    pub(in crate::runtime) watch_shaders:
        fn(&mut crate::render::Renderer, &crate::render::Gpu, &mut RuntimeCore),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(in crate::runtime) set_sync: fn(&mut crate::render::Renderer, bool),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(in crate::runtime) set_prewarm_shaders:
        fn(&mut crate::render::Renderer, &[crate::ShaderSpec]),
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(in crate::runtime) apply_prewarm_shaders: fn(
        &mut Vec<crate::ShaderSpec>,
        &[crate::ShaderSpec],
        Option<(&crate::render::Gpu, &mut crate::render::Renderer)>,
        &mut RuntimeCore,
    ),
    #[cfg_attr(not(target_os = "windows"), allow(dead_code))]
    pub(in crate::runtime) set_element_shaders:
        fn(&mut crate::render::Renderer, &[crate::render::ElementShaderDraw]),
}

static SHADER_HOOK: HookSlot<ShaderHooks> = HookSlot::new();

fn flush_element_shader_statuses_impl(
    renderer: &mut crate::render::Renderer,
    gpu: &crate::render::Gpu,
    rt: &mut RuntimeCore,
) -> bool {
    rt.sync_shader_statuses_from(|watched, report| {
        renderer.sync_element_shader_statuses(&gpu.device, watched, report);
    })
}

fn watch_element_shaders_impl(
    renderer: &mut crate::render::Renderer,
    gpu: &crate::render::Gpu,
    rt: &mut RuntimeCore,
) {
    let changed = rt.sync_shader_statuses_from(|watched, report| {
        renderer.watch_element_shaders(&gpu.device, watched, report);
    });
    if changed {
        rt.live_wake().notify();
    }
}

fn set_sync_element_shaders_impl(renderer: &mut crate::render::Renderer, sync: bool) {
    renderer.set_sync_element_shaders(sync);
}

fn set_prewarm_shaders_impl(renderer: &mut crate::render::Renderer, specs: &[crate::ShaderSpec]) {
    renderer.set_prewarm_shaders(specs.iter().cloned());
}

fn apply_prewarm_shaders_impl(
    retained: &mut Vec<crate::ShaderSpec>,
    incoming: &[crate::ShaderSpec],
    gpu_and_renderer: Option<(&crate::render::Gpu, &mut crate::render::Renderer)>,
    rt: &mut RuntimeCore,
) {
    let changed =
        rune_render::element_shader::merge_prewarm_specs(retained, incoming.iter().cloned());
    if let Some((gpu, renderer)) = gpu_and_renderer {
        renderer.set_frame_wake(rt.live_wake());
        if changed {
            renderer.set_prewarm_shaders(retained.iter().cloned());
        }
        for spec in incoming {
            renderer.prewarm_shader(&gpu.device, spec);
        }
        watch_element_shaders_impl(renderer, gpu, rt);
    }
}

fn set_element_shaders_impl(
    renderer: &mut crate::render::Renderer,
    shaders: &[crate::render::ElementShaderDraw],
) {
    renderer.set_element_shaders(shaders);
}

/// Registers the custom element-shader subsystem hooks on first shader construction, status query,
/// or prewarm request.
#[inline]
pub(crate) fn register_shader() {
    if SHADER_HOOK.get().is_some() {
        return;
    }
    register_shader_cold();
}

#[cold]
#[inline(never)]
fn register_shader_cold() {
    crate::gpu::register_wgsl_compiler();
    SHADER_HOOK.register(ShaderHooks {
        emit_layer: paint::content::shader::emit_element_shader_layer,
        flush_statuses: flush_element_shader_statuses_impl,
        watch_shaders: watch_element_shaders_impl,
        set_sync: set_sync_element_shaders_impl,
        set_prewarm_shaders: set_prewarm_shaders_impl,
        apply_prewarm_shaders: apply_prewarm_shaders_impl,
        set_element_shaders: set_element_shaders_impl,
    });
}

/// Returns the registered custom element-shader hooks, or `None` if no shader API has been used
/// in this process.
#[inline(always)]
pub(in crate::runtime) fn shader() -> Option<&'static ShaderHooks> {
    if let Some(h) = SHADER_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::USED_SHADER.load(std::sync::atomic::Ordering::Relaxed) {
        register_shader_cold();
        return SHADER_HOOK.get();
    }
    None
}

#[inline]
pub(in crate::runtime) fn emit_element_shader_layer(
    rt: &mut RuntimeCore,
    shader_spec: &crate::el::ElementShader,
    args: paint::content::shader::ShaderLayerArgs,
    marker: &mut Instance,
) {
    let Some(h) = shader() else {
        debug_assert!(
            false,
            "ElementShader layer emitted without shader hook registered"
        );
        return;
    };
    (h.emit_layer)(rt, shader_spec, args, marker);
}

#[inline]
pub(crate) fn flush_element_shader_statuses(
    renderer: &mut crate::render::Renderer,
    gpu: &crate::render::Gpu,
    rt: &mut RuntimeCore,
) -> bool {
    let Some(h) = shader() else {
        return false;
    };
    (h.flush_statuses)(renderer, gpu, rt)
}

#[inline]
pub(crate) fn watch_element_shaders(
    renderer: &mut crate::render::Renderer,
    gpu: &crate::render::Gpu,
    rt: &mut RuntimeCore,
) {
    if let Some(h) = shader() {
        (h.watch_shaders)(renderer, gpu, rt);
    }
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn set_sync_element_shaders(renderer: &mut crate::render::Renderer, sync: bool) {
    if let Some(h) = shader() {
        (h.set_sync)(renderer, sync);
    }
}

/// Forwards `specs` to `renderer.set_prewarm_shaders(...)` whenever the shader hook is registered
/// (including empty slices so reused renderers clear previously registered specs cleanly), and
/// skips when no shader API has been registered in this process.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn set_prewarm_shaders(
    renderer: &mut crate::render::Renderer,
    specs: &[crate::ShaderSpec],
) {
    let Some(h) = shader() else {
        debug_assert!(
            specs.is_empty(),
            "prewarm shaders set without shader hook registered"
        );
        return;
    };
    (h.set_prewarm_shaders)(renderer, specs);
}

#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
pub(crate) fn apply_prewarm_shaders(
    retained: &mut Vec<crate::ShaderSpec>,
    incoming: &[crate::ShaderSpec],
    gpu_and_renderer: Option<(&crate::render::Gpu, &mut crate::render::Renderer)>,
    rt: &mut RuntimeCore,
) {
    let Some(h) = shader() else {
        debug_assert!(
            incoming.is_empty(),
            "prewarm shaders applied without shader hook registered"
        );
        return;
    };
    (h.apply_prewarm_shaders)(retained, incoming, gpu_and_renderer, rt);
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
#[inline]
pub(crate) fn set_element_shaders(
    renderer: &mut crate::render::Renderer,
    shaders: &[crate::render::ElementShaderDraw],
) {
    let Some(h) = shader() else {
        debug_assert!(
            shaders.is_empty(),
            "element shaders uploaded without shader hook registered"
        );
        return;
    };
    (h.set_element_shaders)(renderer, shaders);
}
