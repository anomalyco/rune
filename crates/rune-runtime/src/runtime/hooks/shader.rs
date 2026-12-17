//! Lazy `OnceLock` dispatch table for custom [`ElementShader`](crate::ElementShader) runtime layer
//! emission.

use super::HookSlot;
use crate::render::Instance;
use crate::runtime::{RuntimeCore, paint};

/// Dispatch table for custom [`ElementShader`](crate::ElementShader) runtime layer emission.
#[doc(hidden)] pub struct ShaderHooks {
    #[doc(hidden)] pub emit_layer: fn(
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
#[doc(hidden)] pub fn register_shader() {
    if SHADER_HOOK.get().is_some() {
        return;
    }
    register_shader_cold();
}

#[cold]
#[inline(never)]
fn register_shader_cold() {
    let sp = super::paint::shader_paint();
    crate::el::used::mark_shader();
    SHADER_HOOK.register(ShaderHooks {
        emit_layer: sp.emit_layer,
    });
}

/// Returns the registered custom element-shader hooks, or `None` if no shader API has been used
/// in this process.
#[inline(always)]
#[doc(hidden)] pub fn shader() -> Option<&'static ShaderHooks> {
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
#[doc(hidden)] pub fn emit_element_shader_layer(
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
