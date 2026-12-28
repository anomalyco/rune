//! Zero-dependency, bounded SkSL / Android AGSL to WGSL translator.
//!
//! Translates SkSL/AGSL runtime-shader fragment programs (`half4 main(float2 fragCoord)`) into
//! standalone, validated WGSL modules containing a fullscreen-triangle vertex entry point (`vs`)
//! and a fragment entry point (`fs`). All user uniforms and child-shader metadata are packed into
//! 16-byte-aligned `vec4` slots inside a single `@group(0) @binding(0)` uniform buffer so layout
//! matches identically across WGSL, MSL, HLSL SM 5.1, and SPIR-V std140. Child shaders declared
//! with `uniform shader` bind as `texture_2d<f32>` at `@group(0) @binding(1 + index)` and are
//! evaluated via `textureLoad` (safe inside non-uniform control flow, with no sampler bindings).
//!
//! `half` maps to `f32` (matching AGSL's "at least 16-bit" contract without requiring
//! `enable f16;`). Every translated module is validated through [`crate::parse_and_validate`] by
//! default.

#![forbid(unsafe_code)]

mod ast;
mod builtins;
mod emit;
mod expr;
mod lexer;
mod parser;
mod prelude;
#[cfg(test)]
mod tests;

use std::fmt;

use crate::lexer::Span;

/// Maximum accepted SkSL/AGSL source length in bytes.
pub const MAX_SOURCE_BYTES: usize = 64 * 1024;
/// Maximum number of lexical tokens produced from a single shader.
pub const MAX_TOKENS: usize = 16_384;
/// Maximum parser/emitter recursion depth for nested expressions, blocks, and statements.
pub const MAX_NESTING_DEPTH: usize = 64;
/// Maximum AST node count accepted by the parser.
pub const MAX_AST_NODES: usize = 16_384;
/// Maximum number of scalar/vector/matrix `uniform` declarations.
pub const MAX_UNIFORMS: usize = 64;
/// Maximum total byte size of the user-uniform section of `@binding(0)`.
pub const MAX_UNIFORM_BYTES: u32 = 4096;
/// Maximum number of `uniform shader` child bindings.
pub const MAX_CHILD_SHADERS: usize = 8;
/// Maximum number of user-defined functions (including `main`).
pub const MAX_FUNCTIONS: usize = 64;
/// Maximum number of parameters per user-defined function.
pub const MAX_PARAMS: usize = 16;
/// Maximum emitted WGSL source size in bytes.
pub const MAX_OUTPUT_BYTES: usize = 256 * 1024;
/// Default per-loop iteration cap injected into emitted `for`, `while`, and `do-while` loops.
pub const DEFAULT_MAX_LOOP_ITERATIONS: u32 = 4096;

/// Byte size of the fixed header at offset `0` of `@binding(0)`:
/// `origin_flags` (`vec4<f32>`), `inv0`, `inv1`, `inv2` (3 × `vec4<f32>`).
pub const HEADER_BYTES: u32 = 64;
/// Byte size of each child-shader metadata record immediately following the header:
/// `inv0`, `inv1`, `inv2`, `size_origin` (4 × `vec4<f32>`), `modes` (`vec4<u32>`).
pub const CHILD_META_BYTES: u32 = 80;

/// Scalar element type in SkSL/AGSL (with `half` widened to `Float` and `short` to `Int`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SkslScalar {
    /// `float` or `half` (emitted as `f32`).
    Float,
    /// `int` or `short` (emitted as `i32`).
    Int,
    /// `bool` (emitted as `bool`; stored as `u32` inside the uniform buffer).
    Bool,
}

impl SkslScalar {
    /// WGSL scalar type name.
    #[inline]
    pub const fn wgsl_name(self) -> &'static str {
        match self {
            Self::Float => "f32",
            Self::Int => "i32",
            Self::Bool => "bool",
        }
    }
}

/// Resolved SkSL/AGSL value type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SkslType {
    /// `void` (function return type only).
    Void,
    /// Scalar `float`/`half`, `int`/`short`, or `bool`.
    Scalar(SkslScalar),
    /// Vector of length `2..=4`.
    Vec(u8, SkslScalar),
    /// Column-major floating-point matrix with `(cols, rows)` each in `2..=4`.
    Mat(u8, u8),
}

impl SkslType {
    pub const FLOAT: Self = Self::Scalar(SkslScalar::Float);
    pub const INT: Self = Self::Scalar(SkslScalar::Int);
    pub const BOOL: Self = Self::Scalar(SkslScalar::Bool);
    pub const FLOAT2: Self = Self::Vec(2, SkslScalar::Float);
    pub const FLOAT3: Self = Self::Vec(3, SkslScalar::Float);
    pub const FLOAT4: Self = Self::Vec(4, SkslScalar::Float);

    /// Parses an SkSL/AGSL/GLSL type name or alias.
    pub fn from_name(name: &str) -> Option<Self> {
        use SkslScalar::{Bool, Float, Int};
        Some(match name {
            "void" => Self::Void,
            "float" | "half" => Self::Scalar(Float),
            "int" | "short" => Self::Scalar(Int),
            "bool" => Self::Scalar(Bool),
            "float2" | "half2" | "vec2" => Self::Vec(2, Float),
            "float3" | "half3" | "vec3" => Self::Vec(3, Float),
            "float4" | "half4" | "vec4" => Self::Vec(4, Float),
            "int2" | "short2" | "ivec2" => Self::Vec(2, Int),
            "int3" | "short3" | "ivec3" => Self::Vec(3, Int),
            "int4" | "short4" | "ivec4" => Self::Vec(4, Int),
            "bool2" | "bvec2" => Self::Vec(2, Bool),
            "bool3" | "bvec3" => Self::Vec(3, Bool),
            "bool4" | "bvec4" => Self::Vec(4, Bool),
            "float2x2" | "half2x2" | "mat2" | "mat2x2" => Self::Mat(2, 2),
            "float2x3" | "half2x3" | "mat2x3" => Self::Mat(2, 3),
            "float2x4" | "half2x4" | "mat2x4" => Self::Mat(2, 4),
            "float3x2" | "half3x2" | "mat3x2" => Self::Mat(3, 2),
            "float3x3" | "half3x3" | "mat3" | "mat3x3" => Self::Mat(3, 3),
            "float3x4" | "half3x4" | "mat3x4" => Self::Mat(3, 4),
            "float4x2" | "half4x2" | "mat4x2" => Self::Mat(4, 2),
            "float4x3" | "half4x3" | "mat4x3" => Self::Mat(4, 3),
            "float4x4" | "half4x4" | "mat4" | "mat4x4" => Self::Mat(4, 4),
            _ => return None,
        })
    }

    /// Returns the WGSL spelling of this type.
    pub const fn wgsl_name(self) -> &'static str {
        use SkslScalar::{Bool, Float, Int};
        match self {
            Self::Void => "void",
            Self::Scalar(Float) => "f32",
            Self::Scalar(Int) => "i32",
            Self::Scalar(Bool) => "bool",
            Self::Vec(2, Float) => "vec2<f32>",
            Self::Vec(3, Float) => "vec3<f32>",
            Self::Vec(4, Float) => "vec4<f32>",
            Self::Vec(2, Int) => "vec2<i32>",
            Self::Vec(3, Int) => "vec3<i32>",
            Self::Vec(4, Int) => "vec4<i32>",
            Self::Vec(2, Bool) => "vec2<bool>",
            Self::Vec(3, Bool) => "vec3<bool>",
            Self::Vec(4, Bool) => "vec4<bool>",
            Self::Mat(2, 2) => "mat2x2<f32>",
            Self::Mat(2, 3) => "mat2x3<f32>",
            Self::Mat(2, 4) => "mat2x4<f32>",
            Self::Mat(3, 2) => "mat3x2<f32>",
            Self::Mat(3, 3) => "mat3x3<f32>",
            Self::Mat(3, 4) => "mat3x4<f32>",
            Self::Mat(4, 2) => "mat4x2<f32>",
            Self::Mat(4, 3) => "mat4x3<f32>",
            Self::Mat(4, 4) => "mat4x4<f32>",
            Self::Vec(_, _) | Self::Mat(_, _) => "f32",
        }
    }

    /// Total scalar component count (`1` for scalars, `n` for `vecN`, `cols * rows` for matrices).
    #[inline]
    pub const fn component_count(self) -> usize {
        match self {
            Self::Void => 0,
            Self::Scalar(_) => 1,
            Self::Vec(n, _) => n as usize,
            Self::Mat(c, r) => (c as usize) * (r as usize),
        }
    }

    /// Number of 16-byte `vec4` slots occupied in the uniform buffer.
    #[inline]
    pub const fn uniform_slots(self) -> u32 {
        match self {
            Self::Void => 0,
            Self::Scalar(_) | Self::Vec(_, _) => 1,
            Self::Mat(c, _) => c as u32,
        }
    }

    /// Byte size occupied in the uniform buffer (`uniform_slots() * 16`).
    #[inline]
    pub const fn uniform_bytes(self) -> u32 {
        self.uniform_slots() * 16
    }

    /// Underlying scalar type, or `None` for `Void`.
    #[inline]
    pub const fn scalar(self) -> Option<SkslScalar> {
        match self {
            Self::Void => None,
            Self::Scalar(s) | Self::Vec(_, s) => Some(s),
            Self::Mat(_, _) => Some(SkslScalar::Float),
        }
    }

    /// Returns `true` for `float` scalars and `float` vectors (not matrices).
    #[inline]
    pub const fn is_float_scalar_or_vec(self) -> bool {
        matches!(self, Self::Scalar(SkslScalar::Float) | Self::Vec(_, SkslScalar::Float))
    }

    /// Returns `true` for `float`/`int` scalars and vectors.
    #[inline]
    pub const fn is_numeric_scalar_or_vec(self) -> bool {
        matches!(
            self,
            Self::Scalar(SkslScalar::Float | SkslScalar::Int)
                | Self::Vec(_, SkslScalar::Float | SkslScalar::Int)
        )
    }

    /// Returns `true` when this type is valid for `layout(color) uniform`.
    #[inline]
    pub const fn is_color_uniform_type(self) -> bool {
        matches!(self, Self::Vec(3 | 4, SkslScalar::Float))
    }
}

impl fmt::Display for SkslType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.wgsl_name())
    }
}

/// Layout metadata for one declared scalar, vector, or matrix `uniform`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkslUniform {
    /// Original SkSL identifier.
    pub name: String,
    /// Resolved value type.
    pub ty: SkslType,
    /// `true` when annotated with `layout(color)`.
    pub is_color: bool,
    /// 16-byte-aligned byte offset inside the `@group(0) @binding(0)` uniform buffer.
    pub offset: u32,
    /// Packed byte size (`ty.uniform_bytes()`, always a multiple of 16).
    pub size: u32,
}

/// Binding metadata for one declared `uniform shader` child.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkslChild {
    /// Original SkSL identifier.
    pub name: String,
    /// Zero-based child index (`0..MAX_CHILD_SHADERS`).
    pub index: u32,
    /// WGSL `@binding` slot in `@group(0)` (`1 + index`).
    pub binding: u32,
    /// 16-byte-aligned byte offset of this child's [`CHILD_META_BYTES`] record in `@binding(0)`.
    pub meta_offset: u32,
}

/// Options controlling SkSL/AGSL translation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SkslOptions {
    /// Optional per-loop iteration cap injected into `for`, `while`, and `do-while` loops to
    /// prevent runaway GPU shaders. Defaults to `Some(DEFAULT_MAX_LOOP_ITERATIONS)`.
    pub max_loop_iterations: Option<u32>,
    /// When `true` (default), validates the emitted WGSL with [`crate::parse_and_validate`].
    pub validate: bool,
}

impl Default for SkslOptions {
    #[inline]
    fn default() -> Self {
        Self {
            max_loop_iterations: Some(DEFAULT_MAX_LOOP_ITERATIONS),
            validate: true,
        }
    }
}

/// Diagnostic error produced while lexing, parsing, translating, or validating SkSL/AGSL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkslError {
    /// 1-based source location when available.
    pub span: Option<Span>,
    /// Human-readable error message.
    pub message: String,
}

impl SkslError {
    #[cold]
    pub fn msg(message: impl Into<String>) -> Self {
        Self { span: None, message: message.into() }
    }

    #[cold]
    pub fn at(span: Span, message: impl Into<String>) -> Self {
        Self { span: Some(span), message: message.into() }
    }
}

impl fmt::Display for SkslError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(span) = self.span {
            write!(f, "sksl error at {span}: {}", self.message)
        } else {
            write!(f, "sksl error: {}", self.message)
        }
    }
}

impl std::error::Error for SkslError {}

/// Translated and (by default) validated WGSL module plus uniform/child reflection metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkslProgram {
    /// Complete WGSL source containing `vs` and `fs` entry points.
    pub wgsl: String,
    /// Declared value uniforms in declaration order.
    pub uniforms: Vec<SkslUniform>,
    /// Declared `uniform shader` children in declaration order.
    pub children: Vec<SkslChild>,
    /// Total byte size of the `@group(0) @binding(0)` uniform buffer (multiple of 16, `>= 64`).
    pub uniform_buffer_bytes: u32,
    /// Byte offset where user uniforms begin (`HEADER_BYTES + children.len() * CHILD_META_BYTES`).
    pub user_uniform_offset: u32,
    /// Vertex entry point name (`"vs"`).
    pub entry_vertex: &'static str,
    /// Fragment entry point name (`"fs"`).
    pub entry_fragment: &'static str,
}

#[inline]
fn put_f32(buf: &mut [u8], off: usize, v: f32) {
    if let Some(dst) = buf.get_mut(off..off + 4) {
        dst.copy_from_slice(&v.to_le_bytes());
    }
}

#[inline]
fn put_u32(buf: &mut [u8], off: usize, v: u32) {
    if let Some(dst) = buf.get_mut(off..off + 4) {
        dst.copy_from_slice(&v.to_le_bytes());
    }
}

#[inline]
fn put_vec4_f32(buf: &mut [u8], off: usize, v: [f32; 4]) {
    for (i, x) in v.into_iter().enumerate() {
        put_f32(buf, off + i * 4, x);
    }
}

impl SkslProgram {
    /// Looks up a declared value uniform by its original SkSL name.
    pub fn uniform(&self, name: &str) -> Option<&SkslUniform> {
        self.uniforms.iter().find(|u| u.name == name)
    }

    /// Looks up a declared `uniform shader` child by its original SkSL name.
    pub fn child(&self, name: &str) -> Option<&SkslChild> {
        self.children.iter().find(|c| c.name == name)
    }

    /// Writes the fixed 64-byte header (`origin` and row-major inverse 3×3 local matrix) into `buf`.
    pub fn write_header(&self, buf: &mut [u8], origin: [f32; 2], inv_rows: [[f32; 4]; 3]) -> bool {
        if buf.len() < HEADER_BYTES as usize {
            return false;
        }
        put_vec4_f32(buf, 0, [origin[0], origin[1], 0.0, 0.0]);
        put_vec4_f32(buf, 16, inv_rows[0]);
        put_vec4_f32(buf, 32, inv_rows[1]);
        put_vec4_f32(buf, 48, inv_rows[2]);
        true
    }

    /// Writes one child shader's 80-byte metadata record into `buf`.
    #[allow(clippy::too_many_arguments)]
    pub fn write_child_meta(
        &self,
        buf: &mut [u8],
        child_index: usize,
        inv_rows: [[f32; 4]; 3],
        size: [u32; 2],
        origin: [f32; 2],
        tile_x: u32,
        tile_y: u32,
        sampling: u32,
        bound: bool,
    ) -> bool {
        let Some(child) = self.children.get(child_index) else {
            return false;
        };
        let base = child.meta_offset as usize;
        if buf.len() < base + CHILD_META_BYTES as usize {
            return false;
        }
        put_vec4_f32(buf, base, inv_rows[0]);
        put_vec4_f32(buf, base + 16, inv_rows[1]);
        put_vec4_f32(buf, base + 32, inv_rows[2]);
        put_vec4_f32(buf, base + 48, [size[0] as f32, size[1] as f32, origin[0], origin[1]]);
        put_u32(buf, base + 64, tile_x);
        put_u32(buf, base + 68, tile_y);
        put_u32(buf, base + 72, sampling);
        put_u32(buf, base + 76, u32::from(bound));
        true
    }

    /// Packs column-major `f32` values for a float scalar, vector, or matrix uniform into `buf`.
    pub fn write_floats(&self, buf: &mut [u8], uniform: &SkslUniform, values: &[f32]) -> bool {
        if uniform.ty.scalar() != Some(SkslScalar::Float)
            || values.len() != uniform.ty.component_count()
        {
            return false;
        }
        let base = uniform.offset as usize;
        let end = base + uniform.size as usize;
        let Some(slot) = buf.get_mut(base..end) else {
            return false;
        };
        slot.fill(0);
        match uniform.ty {
            SkslType::Scalar(_) | SkslType::Vec(_, _) => {
                for (i, &v) in values.iter().enumerate() {
                    put_f32(slot, i * 4, v);
                }
            }
            SkslType::Mat(cols, rows) => {
                let (c, r) = (cols as usize, rows as usize);
                for col in 0..c {
                    for row in 0..r {
                        put_f32(slot, col * 16 + row * 4, values[col * r + row]);
                    }
                }
            }
            SkslType::Void => return false,
        }
        true
    }

    /// Packs `i32` values for an `int`/`short` scalar or vector uniform into `buf`.
    pub fn write_ints(&self, buf: &mut [u8], uniform: &SkslUniform, values: &[i32]) -> bool {
        if uniform.ty.scalar() != Some(SkslScalar::Int)
            || values.len() != uniform.ty.component_count()
        {
            return false;
        }
        let base = uniform.offset as usize;
        let Some(slot) = buf.get_mut(base..base + uniform.size as usize) else {
            return false;
        };
        slot.fill(0);
        for (i, &v) in values.iter().enumerate() {
            put_u32(slot, i * 4, v as u32);
        }
        true
    }

    /// Packs `bool` values (stored as `0u`/`1u` lanes) for a `bool` scalar or vector uniform.
    pub fn write_bools(&self, buf: &mut [u8], uniform: &SkslUniform, values: &[bool]) -> bool {
        if uniform.ty.scalar() != Some(SkslScalar::Bool)
            || values.len() != uniform.ty.component_count()
        {
            return false;
        }
        let base = uniform.offset as usize;
        let Some(slot) = buf.get_mut(base..base + uniform.size as usize) else {
            return false;
        };
        slot.fill(0);
        for (i, &v) in values.iter().enumerate() {
            put_u32(slot, i * 4, u32::from(v));
        }
        true
    }
}

/// Translates an SkSL/AGSL fragment shader to validated WGSL using default [`SkslOptions`].
pub fn translate_to_wgsl(source: &str) -> Result<SkslProgram, SkslError> {
    translate_to_wgsl_with_options(source, &SkslOptions::default())
}

/// Translates an SkSL/AGSL fragment shader to WGSL using explicit [`SkslOptions`].
pub fn translate_to_wgsl_with_options(
    source: &str,
    options: &SkslOptions,
) -> Result<SkslProgram, SkslError> {
    let tokens = lexer::lex(source)?;
    let program = parser::parse(source, &tokens)?;
    let compiled = emit::emit_program(&program, options)?;
    if options.validate {
        crate::parse_and_validate(&compiled.wgsl).map_err(|e| {
            SkslError::msg(format!("generated WGSL failed validation: {e}"))
        })?;
    }
    Ok(compiled)
}
