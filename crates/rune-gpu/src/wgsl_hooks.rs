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
