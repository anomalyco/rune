//! Pure-data `OnceLock` hook table decoupling GPU backends from `rune_gpu::wgsl` internals.
//!
//! Every request and response type uses only `std` primitives and type-erased
//! `Box<dyn Any + Send + Sync>` parsed modules (zero AST/IR types, zero platform FFI). Lean
//! binaries that render only precompiled built-in shaders never call [`install_wgsl_hooks`] and
//! never latch `wgsl_compiler_used()`, allowing Thin LTO to dead-strip the WGSL compiler.

#![forbid(unsafe_code)]

use std::any::Any;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, Ordering};

/// Type-erased parsed WGSL module (`ValidatedModule` when backed by the built-in compiler).
pub type ParsedWgsl = Box<dyn Any + Send + Sync>;

/// Pipeline stage selector passed across the runtime WGSL compiler hook boundary.
///
/// Variant names match `ShaderStage` `Debug` output (`"Vertex"`, `"Fragment"`, `"Compute"`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HookShaderStage {
    Vertex,
    Fragment,
    Compute,
}

/// Pure-data Metal slot assignment for one `@group(group) @binding(binding)` resource.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MslBindEntry {
    pub group: u32,
    pub binding: u32,
    pub buffer: Option<u8>,
    pub texture: Option<u8>,
    pub sampler: Option<u8>,
    pub external_texture: Option<([u8; 3], u8)>,
    pub mutable: bool,
}

/// Pure-data request for translating a parsed WGSL module into MSL.
#[derive(Clone, Copy, Debug)]
pub struct MslEmitRequest<'a> {
    pub stage: HookShaderStage,
    pub entry_point: Option<&'a str>,
    pub constants: &'a [(&'a str, f64)],
    pub bindings: &'a [MslBindEntry],
    pub immediates_buffer: Option<u8>,
    pub sizes_buffer: Option<u8>,
}

/// Pure-data MSL source and entry-point metadata returned by [`WgslHookTable::emit_msl`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MslEmitResponse {
    pub source: String,
    pub function: String,
    pub sized_bindings: Vec<(u32, u32)>,
    pub workgroup: [u32; 3],
    pub workgroup_memory: Vec<u32>,
}

/// Pure-data request for translating WGSL source into HLSL SM 5.1.
#[derive(Clone, Copy, Debug)]
pub struct HlslEmitRequest<'a> {
    pub source: &'a str,
    pub entry_point: Option<&'a str>,
    pub resource_map: &'a [((u32, u32), (u32, u32))],
    pub sampler_index_buffers: &'a [(u32, (u32, u32))],
    pub immediates_register: Option<(u32, u32)>,
    pub constants: &'a [(&'a str, f64)],
}

/// Pure-data HLSL SM 5.1 source returned by [`WgslHookTable::emit_hlsl`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HlslEmitResponse {
    pub source: String,
}

/// Pure-data request for translating WGSL source into SPIR-V 1.3 words.
#[derive(Clone, Copy, Debug)]
pub struct SpvEmitRequest<'a> {
    pub source: &'a str,
    pub constants: &'a [(&'a str, f64)],
    pub entry_point: Option<&'a str>,
}

/// Pure-data SPIR-V 1.3 binary words returned by [`WgslHookTable::emit_spv`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpvEmitResponse {
    pub words: Vec<u32>,
}

/// Function-pointer dispatch table decoupling native GPU backends from `wgsl` internals.
#[derive(Clone, Copy)]
pub struct WgslHookTable {
    pub parse_msl: fn(label: &str, source: &str) -> Result<ParsedWgsl, String>,
    pub emit_msl:
        fn(parsed: &ParsedWgsl, req: &MslEmitRequest<'_>) -> Result<MslEmitResponse, String>,
    pub emit_hlsl: fn(req: &HlslEmitRequest<'_>) -> Result<HlslEmitResponse, String>,
    pub emit_spv: fn(req: &SpvEmitRequest<'_>) -> Result<SpvEmitResponse, String>,
}

static WGSL_HOOKS: OnceLock<WgslHookTable> = OnceLock::new();
static WGSL_HOOK_MASK: AtomicU8 = AtomicU8::new(0);

pub(crate) const HOOK_MSL: u8 = 1 << 0;
pub(crate) const HOOK_HLSL: u8 = 1 << 1;
pub(crate) const HOOK_SPV: u8 = 1 << 2;
pub(crate) const HOOK_ALL: u8 = HOOK_MSL | HOOK_HLSL | HOOK_SPV;

/// Installs the process-wide runtime WGSL compiler hook table and enables all backend slots.
///
/// First registration wins; subsequent calls are ignored and return `false`.
#[inline]
pub fn install_wgsl_hooks(table: WgslHookTable) -> bool {
    if WGSL_HOOKS.set(table).is_ok() {
        WGSL_HOOK_MASK.fetch_or(HOOK_ALL, Ordering::Release);
        true
    } else {
        false
    }
}

/// Returns the currently installed runtime WGSL compiler hook table when all backend slots are
/// enabled (via [`install_wgsl_hooks`] or full runtime hook registration).
#[inline]
pub fn wgsl_hooks() -> Option<WgslHookTable> {
    wgsl_hooks_for(HOOK_ALL)
}

/// Returns the installed hook table when every backend bit in `mask` is enabled.
#[inline]
pub(crate) fn wgsl_hooks_for(mask: u8) -> Option<WgslHookTable> {
    if (WGSL_HOOK_MASK.load(Ordering::Acquire) & mask) == mask {
        WGSL_HOOKS.get().copied()
    } else {
        None
    }
}

/// Returns the installed hook table for `mask`, lazily wiring the built-in compiler when
/// `rune_core::render_used::wgsl_compiler_used` is latched.
#[inline]
pub(crate) fn wgsl_hooks_or_lazy_for(mask: u8) -> Option<WgslHookTable> {
    if let Some(table) = wgsl_hooks_for(mask) {
        return Some(table);
    }
    if rune_core::render_used::wgsl_compiler_used() {
        let _ = ensure_builtin_wgsl_hooks(mask);
        return wgsl_hooks_for(mask);
    }
    None
}

/// Installs the in-crate built-in WGSL compiler into `WGSL_HOOKS` when unregistered and enables
/// the backend bits in `mask`.
#[cold]
#[inline(never)]
pub(crate) fn ensure_builtin_wgsl_hooks(mask: u8) -> bool {
    let installed = if WGSL_HOOKS.get().is_none() {
        WGSL_HOOKS.set(super::builtin_hook_table()).is_ok()
    } else {
        false
    };
    let prev = WGSL_HOOK_MASK.fetch_or(mask, Ordering::Release);
    installed || (prev & mask) != mask
}
