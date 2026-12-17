//! Lazy `OnceLock` registration gate for custom [`ElementShader`](crate::ElementShader).
//!
//! Paint-time layer emission lives in `runtime::paint::hooks::emit_element_shader_layer`, gated
//! on `crate::el::used::USED_SHADER`.

use super::HookSlot;

/// Marker stored in `SHADER_HOOK` once any custom element shader has been constructed or queried.
#[doc(hidden)]
pub struct ShaderHooks;

static SHADER_HOOK: HookSlot<ShaderHooks> = HookSlot::new();

/// Registers the custom element-shader subsystem gate on first shader construction, status query,
/// or prewarm request.
#[inline]
#[doc(hidden)]
pub fn register_shader() {
    if SHADER_HOOK.get().is_some() {
        return;
    }
    register_shader_cold();
}

#[cold]
#[inline(never)]
fn register_shader_cold() {
    crate::el::used::mark_shader();
    SHADER_HOOK.register(ShaderHooks);
}

/// Returns the registered custom element-shader gate, or `None` if no shader API has been used
/// in this process.
#[inline(always)]
#[doc(hidden)]
pub fn shader() -> Option<&'static ShaderHooks> {
    if let Some(h) = SHADER_HOOK.get() {
        return Some(h);
    }
    if crate::el::used::USED_SHADER.load(std::sync::atomic::Ordering::Relaxed) {
        register_shader_cold();
        return SHADER_HOOK.get();
    }
    None
}
