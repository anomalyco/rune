//! Zero-dependency, `#![forbid(unsafe_code)]` first-party WGSL parser, semantic validator,
//! std140/std430/WGSL struct layouter, and runtime MSL / HLSL SM 5.1 / SPIR-V 1.3 translator.
//!
//! Built-in Rune shaders load exclusively from offline precompiled `.metallib` / `.dxbc` / `.spv`
//! archives without ever touching this module. Custom user shaders (`ElementShader`, `Compositor`,
//! `examples/gpu-compute`, custom grading passes) invoke this translator through lazy `OnceLock`
//! hooks in `rune-gpu::wgsl_hooks` so lean binaries that use only precompiled built-in shaders
//! dead-strip `rune-wgsl` completely under Thin LTO.

#![forbid(unsafe_code)]

pub mod ast;
pub mod check;
#[cfg(feature = "hlsl")]
pub mod hlsl;
pub mod lexer;
#[cfg(feature = "msl")]
pub mod msl;
pub mod parser;
#[cfg(feature = "sksl")]
pub mod sksl;
#[cfg(feature = "spv")]
pub mod spv;

#[cfg(all(test, feature = "hlsl", feature = "msl", feature = "spv"))]
mod binding_array_tests;
#[cfg(all(test, feature = "hlsl", feature = "spv"))]
mod compositor_tests;
#[cfg(all(test, feature = "hlsl"))]
mod hlsl_interp_tests;
#[cfg(all(test, feature = "spv"))]
mod lexer_ast_tests;
#[cfg(all(test, feature = "hlsl", feature = "msl", feature = "spv"))]
mod matrix_tests;
#[cfg(all(test, feature = "hlsl", feature = "msl", feature = "spv"))]
mod subgroup_tests;
#[cfg(all(test, feature = "hlsl", feature = "msl", feature = "spv"))]
mod tests;

use std::fmt;

pub use check::{
    ConstValue, EntryPointInfo, EntryPointIo, FieldBinding, FieldLayout, GlobalBindingInfo,
    InterpolationSampling, InterpolationType, Scalar, StructLayout, Type, ValidatedModule,
};
#[cfg(feature = "hlsl")]
pub use hlsl::{HlslOptions, HlslOutput};
pub use lexer::Span;
#[cfg(feature = "msl")]
pub use msl::{MslBindTarget, MslOptions, MslOutput};
#[cfg(feature = "spv")]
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
    pub const MULTIVIEW: Self = Self(1 << 3);
    pub const SUBGROUPS: Self = Self(1 << 4);

    #[inline]
    pub const fn empty() -> Self {
        Self(0)
    }

    #[inline]
    pub const fn all() -> Self {
        Self(
            Self::DUAL_SOURCE_BLENDING.0
                | Self::IMMEDIATES.0
                | Self::EXTERNAL_TEXTURE.0
                | Self::MULTIVIEW.0
                | Self::SUBGROUPS.0,
        )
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

impl ValidatedModule {
    /// Returns `true` when the module contains an `enable f16;` directive.
    #[inline]
    pub fn enables_f16(&self) -> bool {
        self.ast.enables.iter().any(|ext| ext == "f16")
    }

    /// Returns `true` when the module contains an `enable subgroups;` directive.
    #[inline]
    pub fn enables_subgroups(&self) -> bool {
        self.ast.enables.iter().any(|ext| ext == "subgroups")
    }

    /// Returns `true` when any entry point in the module reads `@builtin(view_index)`.
    pub fn uses_view_index(&self) -> bool {
        self.uses_view_index_in(None)
    }

    pub(crate) fn uses_view_index_in(&self, entry_point: Option<&str>) -> bool {
        let is_view_index = |b: &Option<FieldBinding>| {
            matches!(b, Some(FieldBinding::Builtin(name)) if name == "view_index")
        };
        let io_uses = |io: &EntryPointIo| {
            if is_view_index(&io.binding) {
                return true;
            }
            if let Type::Struct(sn) = &io.ty
                && let Some(sl) = self.struct_layout(sn)
            {
                return sl.fields.iter().any(|f| is_view_index(&f.binding));
            }
            false
        };
        self.entry_points()
            .iter()
            .filter(|ep| entry_point.is_none_or(|name| ep.name == name))
            .any(|ep| ep.inputs.iter().any(io_uses) || ep.output.as_ref().is_some_and(io_uses))
    }
}

/// Returns the computed WGSL/std140/std430 [`StructLayout`] for `name` inside `module`.
#[inline]
pub fn struct_layout(module: &ValidatedModule, name: &str) -> Option<StructLayout> {
    module.struct_layout(name).cloned()
}

/// Translates WGSL `source` to MSL 2.3–3.1 source matching `metal/layout.rs` slot assignments.
#[cfg(feature = "msl")]
pub fn compile_to_msl(source: &str, options: &MslOptions) -> Result<MslOutput, WgslError> {
    let module = parse_and_validate_with_caps(source, WgslCapabilities::all())?;
    msl::emit_msl(&module, options)
}

/// Translates WGSL `source` to HLSL SM 5.1 source matching `Dx12PipelineLayout` register bindings.
#[cfg(feature = "hlsl")]
pub fn compile_to_hlsl(source: &str, options: &HlslOptions) -> Result<HlslOutput, WgslError> {
    let module = parse_and_validate_with_caps(source, WgslCapabilities::all())?;
    hlsl::emit_hlsl(&module, options)
}

/// Translates WGSL `source` to a Vulkan 1.1-conformant SPIR-V 1.3 binary word vector.
#[cfg(feature = "spv")]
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
