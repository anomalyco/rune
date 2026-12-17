//! Zero-dependency, `#![forbid(unsafe_code)]` first-party WGSL parser, semantic validator,
//! std140/std430/WGSL struct layouter, and runtime MSL / HLSL SM 5.1 / SPIR-V 1.3 translator.
//!
//! Built-in Rune shaders load exclusively from offline precompiled `.metallib` / `.dxbc` / `.spv`
//! archives without ever touching this module. Custom user shaders (`ElementShader`, `Compositor`,
//! `examples/gpu-compute`, custom grading passes) invoke this translator through lazy [`OnceLock`]
//! hooks so lean binaries that use only precompiled built-in shaders dead-strip `rune_gpu::wgsl`
//! completely under Thin LTO.

#![forbid(unsafe_code)]

pub mod ast;
pub mod check;
pub mod hlsl;
pub mod hooks;
pub mod lexer;
pub mod msl;
pub mod parser;
pub mod spv;

#[cfg(test)]
mod compositor_tests;
#[cfg(test)]
mod hlsl_interp_tests;
#[cfg(test)]
mod lexer_ast_tests;
#[cfg(test)]
mod matrix_tests;
#[cfg(test)]
mod tests;

use std::fmt;
use std::sync::OnceLock;

pub use check::{
    ConstValue, EntryPointInfo, EntryPointIo, FieldBinding, FieldLayout, GlobalBindingInfo,
    InterpolationSampling, InterpolationType, Scalar, StructLayout, Type, ValidatedModule,
};
pub use hlsl::{HlslOptions, HlslOutput};
pub use lexer::Span;
pub use msl::{MslBindTarget, MslOptions, MslOutput};
pub use spv::SpvOptions;

/// WGSL shader stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WgslStage {
    Vertex,
    Fragment,
    Compute,
}

/// Optional WGSL extension capabilities enabled during validation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WgslCapabilities(u32);

impl WgslCapabilities {
    pub const DUAL_SOURCE_BLENDING: Self = Self(1 << 0);
    pub const IMMEDIATES: Self = Self(1 << 1);
    pub const EXTERNAL_TEXTURE: Self = Self(1 << 2);

    #[inline]
    pub const fn empty() -> Self {
        Self(0)
    }

    #[inline]
    pub const fn all() -> Self {
        Self(Self::DUAL_SOURCE_BLENDING.0 | Self::IMMEDIATES.0 | Self::EXTERNAL_TEXTURE.0)
    }

    #[inline]
    pub const fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    #[inline]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

/// Diagnostic error produced during WGSL lexing, parsing, validation, or backend emission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WgslError {
    pub span: Option<Span>,
    pub message: String,
}

impl WgslError {
    pub fn msg(message: impl Into<String>) -> Self {
        Self { span: None, message: message.into() }
    }

    pub fn at(span: Span, message: impl Into<String>) -> Self {
        Self { span: Some(span), message: message.into() }
    }
}

impl fmt::Display for WgslError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(span) = self.span {
            write!(f, "wgsl error at {span}: {}", self.message)
        } else {
            write!(f, "wgsl error: {}", self.message)
        }
    }
}

impl std::error::Error for WgslError {}

/// Parses and validates WGSL `source` with default (base WebGPU) capabilities.
pub fn parse_and_validate(source: &str) -> Result<ValidatedModule, WgslError> {
    parse_and_validate_with_caps(source, WgslCapabilities::IMMEDIATES | WgslCapabilities::EXTERNAL_TEXTURE)
}

/// Parses and validates WGSL `source` with explicit `caps`.
pub fn parse_and_validate_with_caps(
    source: &str,
    caps: WgslCapabilities,
) -> Result<ValidatedModule, WgslError> {
    let ast = parser::parse_module(source)?;
    check::validate_module(ast, caps)
}

/// Returns the computed WGSL/std140/std430 [`StructLayout`] for `name` inside `module`.
#[inline]
pub fn struct_layout(module: &ValidatedModule, name: &str) -> Option<StructLayout> {
    module.struct_layout(name).cloned()
}

/// Translates WGSL `source` to MSL 2.3–3.1 source matching `metal/layout.rs` slot assignments.
pub fn compile_to_msl(source: &str, options: &MslOptions) -> Result<MslOutput, WgslError> {
    let module = parse_and_validate_with_caps(source, WgslCapabilities::all())?;
    msl::emit_msl(&module, options)
}

/// Translates WGSL `source` to HLSL SM 5.1 source matching `Dx12PipelineLayout` register bindings.
pub fn compile_to_hlsl(source: &str, options: &HlslOptions) -> Result<HlslOutput, WgslError> {
    let module = parse_and_validate_with_caps(source, WgslCapabilities::all())?;
    hlsl::emit_hlsl(&module, options)
}

/// Translates WGSL `source` to a Vulkan 1.1-conformant SPIR-V 1.3 binary word vector.
pub fn compile_to_spv(source: &str, options: &SpvOptions) -> Result<Vec<u32>, WgslError> {
    let module = parse_and_validate_with_caps(source, WgslCapabilities::all())?;
    spv::emit_spv(&module, options)
}

impl std::ops::BitOr for WgslCapabilities {
    type Output = Self;

    fn bitor(self, rhs: Self) -> Self::Output {
        self.union(rhs)
    }
}

/// Lazy `OnceLock` hook table for runtime custom-WGSL compilation across native backends.
///
/// Lean binaries using only precompiled built-in shaders never call [`register_runtime_hooks`],
/// letting Thin LTO dead-strip the entire `rune_gpu::wgsl` translator.
#[derive(Clone, Copy)]
pub struct WgslRuntimeHooks {
    pub to_msl: fn(&str, &MslOptions) -> Result<MslOutput, WgslError>,
    pub to_hlsl: fn(&str, &HlslOptions) -> Result<HlslOutput, WgslError>,
    pub to_spv: fn(&str, &SpvOptions) -> Result<Vec<u32>, WgslError>,
}

static RUNTIME_HOOKS: OnceLock<WgslRuntimeHooks> = OnceLock::new();

fn parse_msl_hook(label: &str, source: &str) -> Result<hooks::ParsedWgsl, String> {
    let module = parse_and_validate_with_caps(source, WgslCapabilities::all())
        .map_err(|e| format!("{label}: {e}"))?;
    Ok(Box::new(module))
}

fn emit_msl_hook(
    parsed: &hooks::ParsedWgsl,
    req: &hooks::MslEmitRequest<'_>,
) -> Result<hooks::MslEmitResponse, String> {
    let module = parsed
        .downcast_ref::<ValidatedModule>()
        .ok_or_else(|| "unexpected Metal shader IR representation".to_owned())?;
    let stage = match req.stage {
        hooks::HookShaderStage::Vertex => WgslStage::Vertex,
        hooks::HookShaderStage::Fragment => WgslStage::Fragment,
        hooks::HookShaderStage::Compute => WgslStage::Compute,
    };
    let name = match req.entry_point {
        Some(name) => name.to_owned(),
        None => {
            let mut eps = module.entry_points().iter().filter(|e| e.stage == stage);
            match (eps.next(), eps.next()) {
                (Some(ep), None) => ep.name.clone(),
                _ => return Err(format!("no single {:?} entry point", req.stage)),
            }
        }
    };
    let mut opts = MslOptions {
        immediates_buffer: req.immediates_buffer,
        sizes_buffer: req.sizes_buffer,
        entry_point: Some(name.clone()),
        ..Default::default()
    };
    for b in req.bindings {
        opts.binding_map.insert(
            (b.group, b.binding),
            MslBindTarget {
                buffer: b.buffer,
                texture: b.texture,
                sampler: b.sampler,
                external_texture: b.external_texture,
                mutable: b.mutable,
            },
        );
    }
    for &(k, v) in req.constants {
        opts.overrides.insert(k.to_owned(), v);
    }
    let out = msl::emit_msl(module, &opts).map_err(|e| format!("{name}: {e}"))?;
    let (function, workgroup) = out
        .entry_points
        .first()
        .map(|(n, _, wg)| (n.clone(), *wg))
        .unwrap_or((name, [0; 3]));
    Ok(hooks::MslEmitResponse {
        source: out.source,
        function,
        sized_bindings: out.sized_bindings,
        workgroup,
        workgroup_memory: out.workgroup_memory,
    })
}

fn emit_hlsl_hook(req: &hooks::HlslEmitRequest<'_>) -> Result<hooks::HlslEmitResponse, String> {
    let mut opts = HlslOptions {
        entry_point: req.entry_point.map(str::to_owned),
        immediates_register: req.immediates_register,
        ..Default::default()
    };
    for &(k, v) in req.constants {
        opts.overrides.insert(k.to_owned(), v);
    }
    for &(gb, sr) in req.resource_map {
        opts.resource_map.insert(gb, sr);
    }
    for &(g, sr) in req.sampler_index_buffers {
        opts.sampler_index_buffers.insert(g, sr);
    }
    compile_to_hlsl(req.source, &opts)
        .map(|out| hooks::HlslEmitResponse { source: out.source })
        .map_err(|e| e.to_string())
}

fn emit_spv_hook(req: &hooks::SpvEmitRequest<'_>) -> Result<hooks::SpvEmitResponse, String> {
    let mut opts = SpvOptions {
        entry_point: req.entry_point.map(str::to_owned),
        ..Default::default()
    };
    for &(k, v) in req.constants {
        opts.overrides.insert(k.to_owned(), v);
    }
    compile_to_spv(req.source, &opts)
        .map(|words| hooks::SpvEmitResponse { words })
        .map_err(|e| e.to_string())
}

fn builtin_hook_table() -> hooks::WgslHookTable {
    hooks::WgslHookTable {
        parse_msl: parse_msl_hook,
        emit_msl: emit_msl_hook,
        emit_hlsl: emit_hlsl_hook,
        emit_spv: emit_spv_hook,
    }
}

/// Registers the first-party zero-dependency `rune_gpu::wgsl` translator into the process-wide
/// lazy `OnceLock` hook table (and installs the DX12 WGSL hook on Windows).
pub fn register_runtime_hooks() -> bool {
    let _ = hooks::ensure_builtin_wgsl_hooks(hooks::HOOK_ALL);
    #[cfg(target_os = "windows")]
    let _ = install_dx12_hook();
    #[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
    crate::metal::register_wgsl_compiler();
    RUNTIME_HOOKS
        .set(WgslRuntimeHooks {
            to_msl: compile_to_msl,
            to_hlsl: compile_to_hlsl,
            to_spv: compile_to_spv,
        })
        .is_ok()
}

/// Returns the registered runtime WGSL translator hooks, if installed, lazily registering them
/// when `rune_core::render_used::wgsl_compiler_used` is latched.
#[inline]
pub fn runtime_hooks() -> Option<WgslRuntimeHooks> {
    if let Some(hooks) = RUNTIME_HOOKS.get().copied() {
        return Some(hooks);
    }
    if rune_core::render_used::wgsl_compiler_used() {
        register_runtime_hooks_cold();
        return RUNTIME_HOOKS.get().copied();
    }
    None
}

#[cold]
#[inline(never)]
fn register_runtime_hooks_cold() {
    let _ = register_runtime_hooks();
}

/// Translates custom WGSL to SPIR-V 1.3 through the lazy `OnceLock` runtime hook, if registered.
///
/// Returns `None` when no runtime WGSL compiler hook has been registered (allowing Thin LTO
/// to dead-strip the translator in lean precompiled-only apps).
pub fn compile_wgsl_to_spirv(
    source: &str,
    constants: &[(&str, f64)],
) -> Option<Result<Vec<u32>, String>> {
    let table = hooks::wgsl_hooks_or_lazy_for(hooks::HOOK_SPV)?;
    let req = hooks::SpvEmitRequest { source, constants, entry_point: None };
    Some((table.emit_spv)(&req).map(|resp| resp.words))
}

/// Builds [`HlslOptions`] seeded from a DX12 [`crate::dx12::shader::RootSignatureBindings`]
/// snapshot, optional single `entry_point`, and optional pipeline override `constants`.
#[cfg(target_os = "windows")]
pub fn hlsl_options_from_bindings(
    entry_point: Option<&str>,
    bindings: &crate::dx12::shader::RootSignatureBindings,
    constants: &[(&str, f64)],
) -> HlslOptions {
    let mut opts = HlslOptions {
        entry_point: entry_point.map(str::to_owned),
        immediates_register: bindings.immediates.map(|(sp, reg, _)| (sp, reg)),
        ..Default::default()
    };
    for &(k, v) in constants {
        opts.overrides.insert(k.to_owned(), v);
    }
    for &(gb, sr) in &bindings.resource_map {
        opts.resource_map.insert(gb, sr);
    }
    for &(g, sr) in &bindings.sampler_index_buffers {
        opts.sampler_index_buffers.insert(g, sr);
    }
    opts
}

/// Translates WGSL `source` to HLSL SM 5.1 seeded from a DX12
/// [`crate::dx12::shader::RootSignatureBindings`] snapshot and optional override `constants`.
#[cfg(target_os = "windows")]
pub fn compile_to_hlsl_with_bindings(
    source: &str,
    entry_point: Option<&str>,
    bindings: &crate::dx12::shader::RootSignatureBindings,
    constants: &[(&str, f64)],
) -> Result<HlslOutput, WgslError> {
    let opts = hlsl_options_from_bindings(entry_point, bindings, constants);
    compile_to_hlsl(source, &opts)
}

/// Installs `rune_gpu::wgsl` (`WGSL -> HLSL SM 5.1 -> System32 d3dcompiler_47.dll`) as the
/// runtime WGSL compiler hook on the direct DX12 backend.
#[cfg(target_os = "windows")]
pub fn install_dx12_hook() -> bool {
    let _ = hooks::ensure_builtin_wgsl_hooks(hooks::HOOK_HLSL);
    crate::dx12::shader::install_hook_bridge()
}