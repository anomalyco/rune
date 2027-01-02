//! Pure-data `OnceLock` hook table decoupling GPU backends from `rune-wgsl`.
//!
//! Every request and response type uses only `std` primitives and type-erased
//! `Box<dyn Any + Send + Sync>` parsed modules (zero AST/IR types, zero platform FFI). Lean
//! binaries that render only precompiled built-in shaders never call [`install_wgsl_hooks`],
//! allowing Thin LTO to dead-strip `rune-wgsl` completely while keeping `rune-gpu.rmeta` free of
//! any `rune-wgsl` dependency edge.

#![forbid(unsafe_code)]

use std::any::Any;
use std::sync::OnceLock;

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
    pub special_constants_register: Option<(u32, u32)>,
    pub constants: &'a [(&'a str, f64)],
    /// Optional paired vertex-stage `(wgsl_source, entry_point)` used when compiling a fragment
    /// stage so its HLSL inputs mirror the vertex output signature for DXBC register linking.
    pub paired_vertex: Option<(&'a str, &'a str)>,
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
    pub shader_f16: bool,
}

/// Pure-data SPIR-V 1.3 binary words returned by [`WgslHookTable::emit_spv`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpvEmitResponse {
    pub words: Vec<u32>,
}

/// Pure-data request for translating a single stage of a parsed WGSL module into SPIR-V 1.3 words.
#[derive(Clone, Copy, Debug)]
pub struct SpvStageEmitRequest<'a> {
    pub stage: HookShaderStage,
    pub entry_point: Option<&'a str>,
    pub constants: &'a [(&'a str, f64)],
    pub shader_f16: bool,
}

/// Pure-data single-stage SPIR-V 1.3 binary words and resolved entry-point name returned by
/// [`WgslHookTable::emit_spv_stage`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpvStageEmitResponse {
    pub words: Vec<u32>,
    pub entry_point: String,
}

/// Function-pointer dispatch table decoupling native GPU backends from `wgsl` internals.
#[derive(Clone, Copy)]
pub struct WgslHookTable {
    pub parse_msl: fn(label: &str, source: &str) -> Result<ParsedWgsl, String>,
    pub emit_msl:
        fn(parsed: &ParsedWgsl, req: &MslEmitRequest<'_>) -> Result<MslEmitResponse, String>,
    pub emit_hlsl: fn(req: &HlslEmitRequest<'_>) -> Result<HlslEmitResponse, String>,
    pub emit_spv: fn(req: &SpvEmitRequest<'_>) -> Result<SpvEmitResponse, String>,
    pub parse_spv: fn(label: &str, source: &str, shader_f16: bool) -> Result<ParsedWgsl, String>,
    pub emit_spv_stage: fn(
        parsed: &ParsedWgsl,
        req: &SpvStageEmitRequest<'_>,
    ) -> Result<SpvStageEmitResponse, String>,
}

static WGSL_HOOKS: OnceLock<WgslHookTable> = OnceLock::new();

/// Installs the process-wide runtime WGSL compiler hook table across all backend slots.
///
/// Publication is atomic via [`OnceLock`]; first registration wins and subsequent calls return
/// `false`.
#[inline]
pub fn install_wgsl_hooks(table: WgslHookTable) -> bool {
    WGSL_HOOKS.set(table).is_ok()
}

/// Returns the currently installed runtime WGSL compiler hook table, if registered.
#[inline]
pub fn get() -> Option<WgslHookTable> {
    WGSL_HOOKS.get().copied()
}

/// Returns the currently installed runtime WGSL compiler hook table (alias of [`get`]).
#[inline]
pub fn wgsl_hooks() -> Option<WgslHookTable> {
    get()
}

/// Sampled texture scalar class reflected from a WGSL shader binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HookTextureSampleType {
    Float,
    Depth,
    Sint,
    Uint,
}

/// Sampled texture view-dimension class reflected from a WGSL shader binding.
///
/// Mirrors the granularity of `rune-wgsl`'s resolved texture types so collapsed forms
/// (`texture_cube_array`, `texture_depth_*`, `texture_multisampled_2d`) are never falsely rejected.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HookTextureDimension {
    D2,
    D2Array,
    D3,
    CubeOrArray,
    AnyDepth,
}

/// Storage texture access mode reflected from a WGSL shader binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HookStorageAccess {
    ReadOnly,
    WriteOnly,
    ReadWrite,
}

/// Pure-data resource kind of one `@group/@binding` global statically used by a WGSL entry point.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum HookBindingKind {
    UniformBuffer,
    StorageBuffer { read_only: bool },
    Sampler,
    ComparisonSampler,
    SampledTexture {
        sample_type: HookTextureSampleType,
        dimension: HookTextureDimension,
    },
    StorageTexture {
        access: HookStorageAccess,
    },
    ExternalTexture,
}

/// One `@group(group) @binding(binding)` resource statically used by a WGSL entry point.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HookBinding {
    pub group: u32,
    pub binding: u32,
    pub kind: HookBindingKind,
    /// Fixed element count for `binding_array<T, N>`, or `None` for a single resource.
    pub array_len: Option<u32>,
}

/// Optional pure-data hook table reflecting the `@group/@binding` resources statically used by a
/// single WGSL entry point (including transitive helper calls).
///
/// Registered alongside [`WgslHookTable`] via [`install_wgsl_binding_hooks`] so existing
/// [`WgslHookTable`] and response structs stay source-compatible.
#[derive(Clone, Copy)]
pub struct WgslBindingHookTable {
    /// Reflects bindings from an already-parsed module (`parse_msl` / `parse_spv`).
    pub reflect_parsed: fn(
        parsed: &ParsedWgsl,
        stage: HookShaderStage,
        entry_point: Option<&str>,
    ) -> Result<Vec<HookBinding>, String>,
    /// Reflects bindings from raw WGSL source.
    pub reflect_source: fn(
        source: &str,
        stage: HookShaderStage,
        entry_point: Option<&str>,
    ) -> Result<Vec<HookBinding>, String>,
}

static WGSL_BINDING_HOOKS: OnceLock<WgslBindingHookTable> = OnceLock::new();

/// Installs the process-wide runtime WGSL binding-reflection hook table.
///
/// Publication is atomic via [`OnceLock`]; first registration wins and subsequent calls return
/// `false`.
#[inline]
pub fn install_wgsl_binding_hooks(table: WgslBindingHookTable) -> bool {
    WGSL_BINDING_HOOKS.set(table).is_ok()
}

/// Returns the currently installed runtime WGSL binding-reflection hook table, if registered.
#[inline]
pub fn binding_hooks() -> Option<WgslBindingHookTable> {
    WGSL_BINDING_HOOKS.get().copied()
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(dead_code)]
mod layout_validation {
    use crate::types::{
        BindGroupLayoutEntry, BindingType, BufferBindingType, SamplerBindingType, ShaderStages,
        StorageTextureAccess, TextureSampleType, TextureViewDimension,
    };

    use super::{
        HookBinding, HookBindingKind, HookShaderStage, HookStorageAccess, HookTextureDimension,
        HookTextureSampleType, ParsedWgsl, binding_hooks,
    };

    const fn stage_info(stage: HookShaderStage) -> (ShaderStages, &'static str) {
        match stage {
            HookShaderStage::Vertex => (ShaderStages::VERTEX, "vertex"),
            HookShaderStage::Fragment => (ShaderStages::FRAGMENT, "fragment"),
            HookShaderStage::Compute => (ShaderStages::COMPUTE, "compute"),
        }
    }

    const fn binding_kind_label(kind: HookBindingKind) -> &'static str {
        match kind {
            HookBindingKind::UniformBuffer => "uniform buffer",
            HookBindingKind::StorageBuffer { read_only: true } => "read-only storage buffer",
            HookBindingKind::StorageBuffer { read_only: false } => "read-write storage buffer",
            HookBindingKind::Sampler => "sampler",
            HookBindingKind::ComparisonSampler => "comparison sampler",
            HookBindingKind::SampledTexture { sample_type: HookTextureSampleType::Depth, .. } => {
                "depth texture"
            }
            HookBindingKind::SampledTexture { .. } => "sampled texture",
            HookBindingKind::StorageTexture { access: HookStorageAccess::ReadOnly } => {
                "read-only storage texture"
            }
            HookBindingKind::StorageTexture { access: HookStorageAccess::WriteOnly } => {
                "write-only storage texture"
            }
            HookBindingKind::StorageTexture { access: HookStorageAccess::ReadWrite } => {
                "read-write storage texture"
            }
            HookBindingKind::ExternalTexture => "external texture",
        }
    }

    fn binding_kind_matches(kind: HookBindingKind, layout_ty: &BindingType) -> bool {
        match (kind, layout_ty) {
            (
                HookBindingKind::UniformBuffer,
                BindingType::Buffer { ty: BufferBindingType::Uniform, .. },
            ) => true,
            (
                HookBindingKind::StorageBuffer { read_only },
                BindingType::Buffer { ty: BufferBindingType::Storage { read_only: layout_ro }, .. },
            ) => read_only == *layout_ro,
            (
                HookBindingKind::Sampler,
                BindingType::Sampler(
                    SamplerBindingType::Filtering | SamplerBindingType::NonFiltering,
                ),
            ) => true,
            (
                HookBindingKind::ComparisonSampler,
                BindingType::Sampler(SamplerBindingType::Comparison),
            ) => true,
            (
                HookBindingKind::SampledTexture { sample_type, dimension },
                BindingType::Texture { sample_type: layout_st, view_dimension, .. },
            ) => {
                let sample_ok = matches!(
                    (sample_type, layout_st),
                    (HookTextureSampleType::Float, TextureSampleType::Float { .. })
                        | (HookTextureSampleType::Depth, TextureSampleType::Depth)
                        | (HookTextureSampleType::Sint, TextureSampleType::Sint)
                        | (HookTextureSampleType::Uint, TextureSampleType::Uint)
                );
                let dim_ok = matches!(
                    (dimension, view_dimension),
                    (HookTextureDimension::D2, TextureViewDimension::D2)
                        | (HookTextureDimension::D2Array, TextureViewDimension::D2Array)
                        | (HookTextureDimension::D3, TextureViewDimension::D3)
                        | (
                            HookTextureDimension::CubeOrArray,
                            TextureViewDimension::Cube | TextureViewDimension::CubeArray,
                        )
                        | (
                            HookTextureDimension::AnyDepth,
                            TextureViewDimension::D2
                                | TextureViewDimension::D2Array
                                | TextureViewDimension::Cube
                                | TextureViewDimension::CubeArray,
                        )
                );
                sample_ok && dim_ok
            }
            (
                HookBindingKind::StorageTexture { access },
                BindingType::StorageTexture { access: layout_access, .. },
            ) => matches!(
                (access, layout_access),
                (HookStorageAccess::ReadOnly, StorageTextureAccess::ReadOnly)
                    | (HookStorageAccess::WriteOnly, StorageTextureAccess::WriteOnly)
                    | (HookStorageAccess::ReadWrite, StorageTextureAccess::ReadWrite)
            ),
            (HookBindingKind::ExternalTexture, BindingType::ExternalTexture) => true,
            _ => false,
        }
    }

    #[cold]
    #[inline(never)]
    fn invalid(args: std::fmt::Arguments<'_>) -> String {
        std::fmt::format(args)
    }

    /// Validates that every `@group/@binding` in `bindings` exists in the pipeline layout, is
    /// visible to `stage`, and has a compatible resource type and binding-array count.
    pub(crate) fn validate_stage_bindings<'a>(
        stage: HookShaderStage,
        bindings: &[HookBinding],
        mut group_entries: impl FnMut(u32) -> Option<&'a [BindGroupLayoutEntry]>,
    ) -> Result<(), String> {
        let (stage_flag, stage_name) = stage_info(stage);
        for b in bindings {
            let Some(entries) = group_entries(b.group) else {
                return Err(invalid(format_args!(
                    "{stage_name} stage uses @group({}) @binding({}), but bind group {} is missing from the pipeline layout",
                    b.group, b.binding, b.group
                )));
            };
            let Some(entry) = entries.iter().find(|e| e.binding == b.binding) else {
                return Err(invalid(format_args!(
                    "{stage_name} stage uses @group({}) @binding({}), which is missing from the pipeline layout",
                    b.group, b.binding
                )));
            };
            if !entry.visibility.contains(stage_flag) {
                return Err(invalid(format_args!(
                    "{stage_name} stage uses @group({}) @binding({}), which is not visible to the {stage_name} stage (layout visibility: {:?})",
                    b.group, b.binding, entry.visibility
                )));
            }
            match (b.array_len, entry.count) {
                (None, Some(count)) => {
                    return Err(invalid(format_args!(
                        "{stage_name} stage uses @group({}) @binding({}) as a single resource, but the pipeline layout declares a binding array of count {count}",
                        b.group, b.binding
                    )));
                }
                (Some(len), None) => {
                    return Err(invalid(format_args!(
                        "{stage_name} stage uses @group({}) @binding({}) as a binding_array of length {len}, but the pipeline layout declares a single resource",
                        b.group, b.binding
                    )));
                }
                (Some(len), Some(count)) if count.get() < len => {
                    return Err(invalid(format_args!(
                        "{stage_name} stage uses @group({}) @binding({}) as a binding_array of length {len}, but the pipeline layout only declares count {count}",
                        b.group, b.binding
                    )));
                }
                (None, None) | (Some(_), Some(_)) => {}
            }
            if !binding_kind_matches(b.kind, &entry.ty) {
                return Err(invalid(format_args!(
                    "{stage_name} stage uses @group({}) @binding({}) as {}, which is incompatible with pipeline layout binding {:?}",
                    b.group,
                    b.binding,
                    binding_kind_label(b.kind),
                    entry.ty
                )));
            }
        }
        Ok(())
    }

    /// Reflects `parsed` for `(stage, entry_point)` and validates its bindings against
    /// `group_entries`. When no binding hook is installed or reflection cannot resolve the entry
    /// point, returns `Ok(())` so the backend's own compile path reports entry-point errors.
    pub(crate) fn validate_parsed_stage_bindings<'a>(
        parsed: &ParsedWgsl,
        stage: HookShaderStage,
        entry_point: Option<&str>,
        group_entries: impl FnMut(u32) -> Option<&'a [BindGroupLayoutEntry]>,
    ) -> Result<(), String> {
        let Some(hooks) = binding_hooks() else {
            return Ok(());
        };
        let Ok(bindings) = (hooks.reflect_parsed)(parsed, stage, entry_point) else {
            return Ok(());
        };
        validate_stage_bindings(stage, &bindings, group_entries)
    }

    /// Reflects raw WGSL `source` for `(stage, entry_point)` and validates its bindings against
    /// `group_entries`. When no binding hook is installed or `source` fails to parse/resolve,
    /// returns `Ok(())` so the backend's own compile path reports parse/entry-point errors.
    pub(crate) fn validate_source_stage_bindings<'a>(
        source: &str,
        stage: HookShaderStage,
        entry_point: Option<&str>,
        group_entries: impl FnMut(u32) -> Option<&'a [BindGroupLayoutEntry]>,
    ) -> Result<(), String> {
        let Some(hooks) = binding_hooks() else {
            return Ok(());
        };
        let Ok(bindings) = (hooks.reflect_source)(source, stage, entry_point) else {
            return Ok(());
        };
        validate_stage_bindings(stage, &bindings, group_entries)
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(unused_imports)]
pub(crate) use layout_validation::{
    validate_parsed_stage_bindings, validate_source_stage_bindings, validate_stage_bindings,
};

#[cfg_attr(
    not(any(
        all(target_vendor = "apple", feature = "metal-backend"),
        target_os = "linux",
        target_os = "android",
        test,
    )),
    allow(dead_code)
)]
fn skip_ws_and_comments(b: &[u8], mut i: usize) -> usize {
    while i < b.len() {
        if b[i].is_ascii_whitespace() {
            i += 1;
        } else if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'/' {
            i += 2;
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
            i += 2;
            let mut depth = 1usize;
            while i < b.len() && depth > 0 {
                if i + 1 < b.len() && b[i] == b'/' && b[i + 1] == b'*' {
                    depth += 1;
                    i += 2;
                } else if i + 1 < b.len() && b[i] == b'*' && b[i + 1] == b'/' {
                    depth -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
        } else {
            break;
        }
    }
    i
}

#[cfg_attr(
    not(any(
        all(target_vendor = "apple", feature = "metal-backend"),
        target_os = "linux",
        target_os = "android",
        test,
    )),
    allow(dead_code)
)]
fn read_ascii_ident(b: &[u8], start: usize) -> (&[u8], usize) {
    if start >= b.len() || !(b[start].is_ascii_alphabetic() || b[start] == b'_') {
        return (&[], start);
    }
    let mut i = start + 1;
    while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
        i += 1;
    }
    (&b[start..i], i)
}

/// Returns `true` when WGSL `source` begins with a global `enable` directive listing `target`
/// (ignoring `//` line comments, nested `/* ... */` block comments, and sibling `requires` /
/// `diagnostic` directives, and stopping at the first non-directive declaration token).
#[cfg_attr(
    not(any(
        all(target_vendor = "apple", feature = "metal-backend"),
        target_os = "linux",
        target_os = "android",
        test,
    )),
    allow(dead_code)
)]
pub(crate) fn wgsl_enables_extension(source: &str, target: &[u8]) -> bool {
    let b = source.as_bytes();
    let mut i = 0usize;
    loop {
        i = skip_ws_and_comments(b, i);
        if i >= b.len() {
            return false;
        }
        if b[i] == b';' {
            i += 1;
            continue;
        }
        let (kw, next) = read_ascii_ident(b, i);
        if kw.is_empty() {
            return false;
        }
        i = next;
        match kw {
            b"enable" => loop {
                i = skip_ws_and_comments(b, i);
                if i < b.len() && b[i] == b';' {
                    i += 1;
                    break;
                }
                let (ext, after) = read_ascii_ident(b, i);
                if ext.is_empty() {
                    return false;
                }
                if ext == target {
                    return true;
                }
                i = skip_ws_and_comments(b, after);
                if i < b.len() && b[i] == b',' {
                    i += 1;
                } else if i < b.len() && b[i] == b';' {
                    i += 1;
                    break;
                } else {
                    return false;
                }
            },
            b"requires" | b"diagnostic" => loop {
                i = skip_ws_and_comments(b, i);
                if i >= b.len() {
                    return false;
                }
                let ch = b[i];
                i += 1;
                if ch == b';' {
                    break;
                }
            },
            _ => return false,
        }
    }
}
