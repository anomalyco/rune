//! Lazy runtime-WGSL GPU evaluator for SkSL / Android AGSL [`RuntimeShader`] programs.
//!
//! Compiles SkSL/AGSL source through [`rune_wgsl::sksl::translate_to_wgsl`] (validating the emitted
//! WGSL via `rune-wgsl`) and renders into any `TextureView` without touching `shader.wgsl`, the
//! 128-byte `Instance` ABI, or precompiled `.dxbc`, `.spv`, or `.metallib` archives.

#![forbid(unsafe_code)]

mod pass;
#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests;

pub use pass::RuntimeShaderPass;

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use rune_core::Color;
use rune_core::color::extended_srgb_encode;
use rune_paint::{LocalMatrix, PaintShader, ShaderSampling, TileMode};
pub use rune_wgsl::sksl::{
    MAX_CHILD_SHADERS, MAX_UNIFORM_BYTES, MAX_UNIFORMS, SkslChild, SkslError, SkslOptions,
    SkslProgram, SkslScalar, SkslType, SkslUniform,
};

/// Maximum compiled `(program_id, TextureFormat)` pipelines retained by [`RuntimeShaderPass`].
pub const MAX_CACHED_PIPELINES: usize = 32;
/// Maximum cached `ShaderModule` handles retained by [`RuntimeShaderPass`] between idle trims.
pub const MAX_CACHED_MODULES: usize = 16;

static NEXT_PROGRAM_ID: AtomicU64 = AtomicU64::new(1);

/// Error returned when compiling, configuring, or encoding a [`RuntimeShader`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeShaderError {
    /// SkSL/AGSL lexing, parsing, translation, or WGSL validation failed.
    Compile(SkslError),
    /// Referenced uniform name was not declared by the shader.
    UnknownUniform(String),
    /// Supplied value type or component count did not match the declared uniform.
    UniformTypeMismatch {
        name: String,
        expected: SkslType,
        got_len: usize,
    },
    /// Referenced `uniform shader` child name was not declared by the shader.
    UnknownChild(String),
    /// Target size is zero or exceeds `max_texture_dimension_2d`.
    InvalidSize([u32; 2]),
    /// Runtime WGSL compilation is unavailable on this device/build.
    Unavailable,
    /// GPU backend rejected the generated WGSL pipeline.
    PipelineCompile(String),
    /// Rendering a `RuntimeShaderChild::Paint` input failed or lacked a `PaintShaderPass`.
    ChildRenderFailed(String),
}

impl fmt::Display for RuntimeShaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Compile(e) => write!(f, "{e}"),
            Self::UnknownUniform(n) => write!(f, "unknown runtime shader uniform '{n}'"),
            Self::UniformTypeMismatch { name, expected, got_len } => {
                write!(f, "uniform '{name}' expects {expected}, got {got_len} value(s)")
            }
            Self::UnknownChild(n) => write!(f, "unknown runtime shader child '{n}'"),
            Self::InvalidSize([w, h]) => write!(f, "invalid runtime shader target size {w}x{h}"),
            Self::Unavailable => f.write_str("runtime WGSL compilation is unavailable"),
            Self::PipelineCompile(msg) => write!(f, "runtime shader pipeline failed: {msg}"),
            Self::ChildRenderFailed(n) => write!(f, "failed to render child shader '{n}'"),
        }
    }
}

impl std::error::Error for RuntimeShaderError {}

impl From<SkslError> for RuntimeShaderError {
    fn from(err: SkslError) -> Self {
        Self::Compile(err)
    }
}

/// A compiled SkSL/AGSL runtime shader with mutable uniform values and a 3×3 [`LocalMatrix`].
///
/// Cloning is cheap and preserves the underlying program ID so clones with different uniform
/// values share the same cached GPU pipeline in [`RuntimeShaderPass`].
#[derive(Clone, Debug)]
pub struct RuntimeShader {
    id: u64,
    program: Arc<SkslProgram>,
    uniform_bytes: Vec<u8>,
    local_matrix: LocalMatrix,
}

impl RuntimeShader {
    /// Compiles and validates an SkSL/AGSL fragment shader with default [`SkslOptions`].
    pub fn compile(source: &str) -> Result<Self, RuntimeShaderError> {
        Self::compile_with_options(source, &SkslOptions::default())
    }

    /// Compiles an SkSL/AGSL fragment shader with explicit [`SkslOptions`].
    pub fn compile_with_options(
        source: &str,
        options: &SkslOptions,
    ) -> Result<Self, RuntimeShaderError> {
        let program = rune_wgsl::sksl::translate_to_wgsl_with_options(source, options)?;
        Ok(Self::from_program(program))
    }

    /// Wraps an already-translated [`SkslProgram`].
    pub fn from_program(program: SkslProgram) -> Self {
        let len = program.uniform_buffer_bytes as usize;
        Self {
            id: NEXT_PROGRAM_ID.fetch_add(1, Ordering::Relaxed),
            program: Arc::new(program),
            uniform_bytes: vec![0u8; len],
            local_matrix: LocalMatrix::IDENTITY,
        }
    }

    /// Unique identifier shared across clones of this compiled program.
    #[inline]
    pub const fn id(&self) -> u64 {
        self.id
    }

    /// Returns the translated [`SkslProgram`] and reflection metadata.
    #[inline]
    pub fn program(&self) -> &SkslProgram {
        &self.program
    }

    /// Returns the generated WGSL source.
    #[inline]
    pub fn wgsl(&self) -> &str {
        &self.program.wgsl
    }

    /// Declared value uniforms in declaration order.
    #[inline]
    pub fn uniforms(&self) -> &[SkslUniform] {
        &self.program.uniforms
    }

    /// Declared `uniform shader` children in declaration order.
    #[inline]
    pub fn children(&self) -> &[SkslChild] {
        &self.program.children
    }

    /// Returns the shader's 3×3 local matrix.
    #[inline]
    pub const fn local_matrix(&self) -> LocalMatrix {
        self.local_matrix
    }

    /// Sets the 3×3 local matrix mapping shader-local coordinates to canvas coordinates.
    #[inline]
    pub fn set_local_matrix(&mut self, matrix: LocalMatrix) -> &mut Self {
        self.local_matrix = matrix;
        self
    }

    fn require_uniform(&self, name: &str) -> Result<SkslUniform, RuntimeShaderError> {
        self.program
            .uniform(name)
            .cloned()
            .ok_or_else(|| RuntimeShaderError::UnknownUniform(name.to_owned()))
    }

    /// Sets a float scalar, vector, or column-major matrix uniform.
    pub fn set_floats(&mut self, name: &str, values: &[f32]) -> Result<&mut Self, RuntimeShaderError> {
        let u = self.require_uniform(name)?;
        if !self.program.write_floats(&mut self.uniform_bytes, &u, values) {
            return Err(RuntimeShaderError::UniformTypeMismatch {
                name: name.to_owned(),
                expected: u.ty,
                got_len: values.len(),
            });
        }
        Ok(self)
    }

    #[inline]
    pub fn set_float(&mut self, name: &str, v: f32) -> Result<&mut Self, RuntimeShaderError> {
        self.set_floats(name, &[v])
    }

    #[inline]
    pub fn set_float2(&mut self, name: &str, v: [f32; 2]) -> Result<&mut Self, RuntimeShaderError> {
        self.set_floats(name, &v)
    }

    #[inline]
    pub fn set_float3(&mut self, name: &str, v: [f32; 3]) -> Result<&mut Self, RuntimeShaderError> {
        self.set_floats(name, &v)
    }

    #[inline]
    pub fn set_float4(&mut self, name: &str, v: [f32; 4]) -> Result<&mut Self, RuntimeShaderError> {
        self.set_floats(name, &v)
    }

    /// Sets a column-major 2×2 matrix uniform.
    #[inline]
    pub fn set_mat2(&mut self, name: &str, cols: [f32; 4]) -> Result<&mut Self, RuntimeShaderError> {
        self.set_floats(name, &cols)
    }

    /// Sets a column-major 3×3 matrix uniform.
    #[inline]
    pub fn set_mat3(&mut self, name: &str, cols: [f32; 9]) -> Result<&mut Self, RuntimeShaderError> {
        self.set_floats(name, &cols)
    }

    /// Sets a column-major 4×4 matrix uniform.
    #[inline]
    pub fn set_mat4(&mut self, name: &str, cols: [f32; 16]) -> Result<&mut Self, RuntimeShaderError> {
        self.set_floats(name, &cols)
    }

    /// Sets a `layout(color)` (or plain) `float3`/`half3`/`float4`/`half4` uniform from RGBA.
    pub fn set_color(&mut self, name: &str, rgba: [f32; 4]) -> Result<&mut Self, RuntimeShaderError> {
        let u = self.require_uniform(name)?;
        match u.ty {
            SkslType::FLOAT4 => self.set_floats(name, &rgba),
            SkslType::FLOAT3 => self.set_floats(name, &rgba[..3]),
            other => Err(RuntimeShaderError::UniformTypeMismatch {
                name: name.to_owned(),
                expected: other,
                got_len: 4,
            }),
        }
    }

    /// Sets a colour uniform from a linear-light [`Color`], encoding RGB to sRGB when `srgb` is `true`.
    pub fn set_rune_color(
        &mut self,
        name: &str,
        color: Color,
        srgb: bool,
    ) -> Result<&mut Self, RuntimeShaderError> {
        let rgba = if srgb {
            [
                extended_srgb_encode(color.r),
                extended_srgb_encode(color.g),
                extended_srgb_encode(color.b),
                color.a,
            ]
        } else {
            [color.r, color.g, color.b, color.a]
        };
        self.set_color(name, rgba)
    }

    /// Sets an `int`/`short` scalar or vector uniform.
    pub fn set_ints(&mut self, name: &str, values: &[i32]) -> Result<&mut Self, RuntimeShaderError> {
        let u = self.require_uniform(name)?;
        if !self.program.write_ints(&mut self.uniform_bytes, &u, values) {
            return Err(RuntimeShaderError::UniformTypeMismatch {
                name: name.to_owned(),
                expected: u.ty,
                got_len: values.len(),
            });
        }
        Ok(self)
    }

    #[inline]
    pub fn set_int(&mut self, name: &str, v: i32) -> Result<&mut Self, RuntimeShaderError> {
        self.set_ints(name, &[v])
    }

    #[inline]
    pub fn set_int2(&mut self, name: &str, v: [i32; 2]) -> Result<&mut Self, RuntimeShaderError> {
        self.set_ints(name, &v)
    }

    #[inline]
    pub fn set_int3(&mut self, name: &str, v: [i32; 3]) -> Result<&mut Self, RuntimeShaderError> {
        self.set_ints(name, &v)
    }

    #[inline]
    pub fn set_int4(&mut self, name: &str, v: [i32; 4]) -> Result<&mut Self, RuntimeShaderError> {
        self.set_ints(name, &v)
    }

    /// Sets a `bool` scalar or vector uniform.
    pub fn set_bools(&mut self, name: &str, values: &[bool]) -> Result<&mut Self, RuntimeShaderError> {
        let u = self.require_uniform(name)?;
        if !self.program.write_bools(&mut self.uniform_bytes, &u, values) {
            return Err(RuntimeShaderError::UniformTypeMismatch {
                name: name.to_owned(),
                expected: u.ty,
                got_len: values.len(),
            });
        }
        Ok(self)
    }

    #[inline]
    pub fn set_bool(&mut self, name: &str, v: bool) -> Result<&mut Self, RuntimeShaderError> {
        self.set_bools(name, &[v])
    }

    #[inline]
    pub fn set_bool2(&mut self, name: &str, v: [bool; 2]) -> Result<&mut Self, RuntimeShaderError> {
        self.set_bools(name, &v)
    }

    #[inline]
    pub fn set_bool3(&mut self, name: &str, v: [bool; 3]) -> Result<&mut Self, RuntimeShaderError> {
        self.set_bools(name, &v)
    }

    #[inline]
    pub fn set_bool4(&mut self, name: &str, v: [bool; 4]) -> Result<&mut Self, RuntimeShaderError> {
        self.set_bools(name, &v)
    }
}

/// Input bound to a `uniform shader` child of a [`RuntimeShader`].
#[derive(Clone, Copy)]
pub enum RuntimeShaderChild<'a> {
    /// Pre-existing 2D texture sampled in pixel coordinates with tile modes and a 3×3 local matrix.
    Texture {
        view: &'a rune_gpu::TextureView,
        size: [u32; 2],
        origin: [f32; 2],
        tile_x: TileMode,
        tile_y: TileMode,
        sampling: ShaderSampling,
        local_matrix: LocalMatrix,
    },
    /// Fixed-function [`PaintShader`] rendered into a scratch target before sampling (requires
    /// [`RuntimeShaderPass::encode_with_paint_shaders`]).
    Paint(&'a PaintShader),
}

impl<'a> RuntimeShaderChild<'a> {
    /// Creates a clamped, bilinearly sampled texture child rooted at `(0, 0)`.
    #[inline]
    pub const fn image(view: &'a rune_gpu::TextureView, size: [u32; 2]) -> Self {
        Self::Texture {
            view,
            size,
            origin: [0.0, 0.0],
            tile_x: TileMode::Clamp,
            tile_y: TileMode::Clamp,
            sampling: ShaderSampling::Linear,
            local_matrix: LocalMatrix::IDENTITY,
        }
    }

    /// Overrides the canvas origin of a [`Self::Texture`] child.
    #[inline]
    pub const fn with_origin(mut self, origin: [f32; 2]) -> Self {
        if let Self::Texture { origin: o, .. } = &mut self {
            *o = origin;
        }
        self
    }

    /// Overrides per-axis tile modes of a [`Self::Texture`] child.
    #[inline]
    pub const fn with_tile_mode(mut self, tile_x: TileMode, tile_y: TileMode) -> Self {
        if let Self::Texture { tile_x: tx, tile_y: ty, .. } = &mut self {
            *tx = tile_x;
            *ty = tile_y;
        }
        self
    }

    /// Overrides the texel filtering mode of a [`Self::Texture`] child.
    #[inline]
    pub const fn with_sampling(mut self, sampling: ShaderSampling) -> Self {
        if let Self::Texture { sampling: s, .. } = &mut self {
            *s = sampling;
        }
        self
    }

    /// Overrides the 3×3 local matrix of a [`Self::Texture`] child.
    #[inline]
    pub const fn with_local_matrix(mut self, matrix: LocalMatrix) -> Self {
        if let Self::Texture { local_matrix: m, .. } = &mut self {
            *m = matrix;
        }
        self
    }
}
