//! Lazy `OnceLock` dispatch table for custom [`ElementShader`](crate::ElementShader) runtime layer
//! emission, plus compatibility re-exports for the renderer-typed shader hooks hosted in
//! [`crate::render::runtime_hooks`].

use super::HookSlot;
use crate::render::Instance;
use crate::runtime::{RuntimeCore, paint};

#[cfg_attr(not(target_os = "windows"), allow(unused_imports))]
pub(crate) use crate::render::runtime_hooks::set_element_shaders;
#[cfg_attr(target_arch = "wasm32", allow(unused_imports))]
pub(crate) use crate::render::runtime_hooks::{apply_prewarm_shaders, set_prewarm_shaders};
pub(crate) use crate::render::runtime_hooks::{
    flush_element_shader_statuses, set_sync_element_shaders, watch_element_shaders,
};

/// Dispatch table for custom [`ElementShader`](crate::ElementShader) runtime layer emission.
pub(in crate::runtime) struct ShaderHooks {
    pub(in crate::runtime) emit_layer: fn(
        &mut RuntimeCore,
        &crate::el::ElementShader,
        paint::content::shader::ShaderLayerArgs,
        &mut Instance,
    ),
}

static SHADER_HOOK: HookSlot<ShaderHooks> = HookSlot::new();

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
    crate::el::used::mark_shader();
    SHADER_HOOK.register(ShaderHooks {
        emit_layer: paint::content::shader::emit_element_shader_layer,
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
