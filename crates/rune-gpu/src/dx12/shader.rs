//! DX12 shader module handling: precompiled `.dxbc` / `.dxil` fast path with zero compiler DLL
//! loaded at startup, optional lazy System32 `d3dcompiler_47.dll` HLSL compilation, and an
//! optional `OnceLock` WGSL compiler hook.
//!
//! Per the simplicity architecture, `Dx12RenderPipeline` and `Dx12ComputePipeline` never retain
//! shader bytecode or WGSL IR after `Create*PipelineState` returns.

#![allow(unsafe_code)]

use std::ffi::{CString, c_void};
use std::fmt;
use std::ptr;
use std::sync::OnceLock;

use rune_win32::Win32::Foundation::HMODULE;
use rune_win32::Win32::System::LibraryLoader::GetProcAddress;

use crate::win_com::{DxWrapper, HResult, ID3DBlob, load_system_dll};

/// FourCC magic header shared by both FXC DXBC and DXC DXIL containers (`"DXBC"`).
const DXBC_MAGIC: &[u8; 4] = b"DXBC";
const DXBC_MIN_LEN: usize = 32;

/// Shader stage kind passed to optional WGSL compiler hooks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ShaderStageKind {
    Vertex,
    Fragment,
    Compute,
}

/// Errors produced when loading or compiling a DX12 shader module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShaderError {
    /// Bytecode buffer was too short or lacked the `"DXBC"` container header.
    InvalidBytecode(&'static str),
    /// WGSL source was supplied without a registered [`Dx12WgslCompilerHooks`] implementation.
    NoWgslCompiler,
    /// Lazy `d3dcompiler_47.dll` load failed from System32.
    CompilerUnavailable(String),
    /// HLSL or WGSL compilation returned a diagnostic message.
    CompileFailed(String),
}

impl fmt::Display for ShaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidBytecode(reason) => write!(f, "invalid DXBC/DXIL bytecode: {reason}"),
            Self::NoWgslCompiler => {
                f.write_str("WGSL shader compilation requires enabling `wgsl-compiler` and calling `register_wgsl_compiler()` (or registering Dx12WgslCompilerHooks)")
            }
            Self::CompilerUnavailable(msg) => write!(f, "DX12 shader compiler unavailable: {msg}"),
            Self::CompileFailed(msg) => write!(f, "DX12 shader compile failed: {msg}"),
        }
    }
}

impl std::error::Error for ShaderError {}

/// Register-assignment snapshot exported by [`crate::dx12::Dx12PipelineLayout`] for optional
/// runtime WGSL->HLSL->DXBC compiler hooks.
#[derive(Clone, Debug, Default)]
pub struct RootSignatureBindings {
    /// `(group, binding) -> (register_space, base_register)` for static views and buffers, plus
    /// `(0, ordinal)` for samplers in caller-declared `Dx12BindGroupLayout` order.
    pub resource_map: Vec<((u32, u32), (u32, u32))>,
    /// `group -> (register_space, base_register)` for per-group sampler index SRVs.
    pub sampler_index_buffers: Vec<(u32, (u32, u32))>,
    /// Optional immediate root constant `(space, register, dword_count)`.
    pub immediates: Option<(u32, u32, u32)>,
    /// Optional 3-dword special constants `(space, register)`.
    pub special_constants: Option<(u32, u32)>,
}

/// Optional runtime WGSL -> DXBC/DXIL compiler hook registered via [`register_wgsl_compiler`].
///
/// Apps that render strictly with Rune's precompiled `.dxbc` shaders never register a hook,
/// allowing link-time stripping of WGSL/HLSL compiler dependencies and zero compiler DLL loads
/// at startup.
#[derive(Clone, Copy)]
pub struct Dx12WgslCompilerHooks {
    pub compile: fn(
        source: &str,
        entry_point: &str,
        stage: ShaderStageKind,
        bindings: &RootSignatureBindings,
        constants: &[(&str, f64)],
        paired_vertex: Option<(&str, &str)>,
    ) -> Result<Vec<u8>, String>,
}

static WGSL_HOOKS: OnceLock<Dx12WgslCompilerHooks> = OnceLock::new();

/// Registers the process-wide runtime WGSL compiler hook for the direct DX12 backend.
/// First registration wins; subsequent calls are ignored.
pub fn register_wgsl_compiler(hooks: Dx12WgslCompilerHooks) -> bool {
    WGSL_HOOKS.set(hooks).is_ok()
}

/// Returns the currently registered WGSL compiler hook, if any, lazily bridging an installed
/// [`crate::wgsl_hooks`] table when `wgsl-compiler` is enabled.
#[inline]
pub fn wgsl_compiler() -> Option<Dx12WgslCompilerHooks> {
    if let Some(hooks) = WGSL_HOOKS.get().copied() {
        return Some(hooks);
    }
    #[cfg(feature = "wgsl-compiler")]
    if crate::wgsl_hooks::get().is_some() {
        let _installed = install_hook_bridge();
        return WGSL_HOOKS.get().copied();
    }
    None
}

#[cfg(feature = "wgsl-compiler")]
#[cold]
#[inline(never)]
pub(crate) fn install_hook_bridge() -> bool {
    register_wgsl_compiler(Dx12WgslCompilerHooks { compile: compile_dx12_via_hooks })
}

#[cfg(feature = "wgsl-compiler")]
fn compile_dx12_via_hooks(
    source: &str,
    entry_point: &str,
    stage: ShaderStageKind,
    bindings: &RootSignatureBindings,
    constants: &[(&str, f64)],
    paired_vertex: Option<(&str, &str)>,
) -> Result<Vec<u8>, String> {
    let table = crate::wgsl_hooks::get()
        .ok_or_else(|| ShaderError::NoWgslCompiler.to_string())?;
    let req = crate::wgsl_hooks::HlslEmitRequest {
        source,
        entry_point: Some(entry_point),
        resource_map: &bindings.resource_map,
        sampler_index_buffers: &bindings.sampler_index_buffers,
        immediates_register: bindings.immediates.map(|(sp, reg, _)| (sp, reg)),
        special_constants_register: bindings.special_constants,
        constants,
        paired_vertex,
    };
    let hlsl = (table.emit_hlsl)(&req)?;
    let profile = match stage {
        ShaderStageKind::Vertex => "vs_5_1",
        ShaderStageKind::Fragment => "ps_5_1",
        ShaderStageKind::Compute => "cs_5_1",
    };
    compile_hlsl_fxc(&hlsl.source, entry_point, profile).map_err(|e| e.to_string())
}

/// Backing shader payload inside a [`Dx12ShaderModule`].
#[derive(Clone, Debug)]
pub enum Dx12ShaderBinary {
    /// Precompiled FXC DXBC bytecode (SM 5.0 / 5.1) — zero compiler DLL needed.
    Dxbc(Vec<u8>),
    /// Precompiled DXC DXIL bytecode (SM 6.x) — zero compiler DLL needed.
    Dxil(Vec<u8>),
    /// Uncompiled WGSL source resolved on demand via [`Dx12WgslCompilerHooks`].
    Wgsl(String),
}

/// Concrete DX12 shader module holding validated bytecode or WGSL source until pipeline creation.
///
/// Pipelines never retain a reference to `Dx12ShaderModule`; callers may drop it immediately
/// after `create_render_pipeline` / `create_compute_pipeline` returns.
#[derive(Clone, Debug)]
pub struct Dx12ShaderModule {
    pub label: Option<String>,
    pub binary: Dx12ShaderBinary,
}

impl Dx12ShaderModule {
    /// Creates a shader module from precompiled DXBC bytes without loading any shader compiler DLL.
    pub fn from_dxbc(label: Option<&str>, bytes: &[u8]) -> Result<Self, ShaderError> {
        validate_dxbc_container(bytes)?;
        Ok(Self {
            label: label.map(str::to_owned),
            binary: Dx12ShaderBinary::Dxbc(bytes.to_vec()),
        })
    }

    /// Creates a shader module from precompiled DXIL bytes without loading any shader compiler DLL.
    pub fn from_dxil(label: Option<&str>, bytes: &[u8]) -> Result<Self, ShaderError> {
        validate_dxbc_container(bytes)?;
        Ok(Self {
            label: label.map(str::to_owned),
            binary: Dx12ShaderBinary::Dxil(bytes.to_vec()),
        })
    }

    /// Creates a shader module from HLSL source by lazily loading System32 `d3dcompiler_47.dll`.
    pub fn from_hlsl(
        label: Option<&str>,
        hlsl: &str,
        entry_point: &str,
        target_profile: &str,
    ) -> Result<Self, ShaderError> {
        let bytecode = compile_hlsl_fxc(hlsl, entry_point, target_profile)?;
        Ok(Self {
            label: label.map(str::to_owned),
            binary: Dx12ShaderBinary::Dxbc(bytecode),
        })
    }

    /// Creates a shader module from WGSL source (compiled via [`Dx12WgslCompilerHooks`] during
    /// pipeline creation).
    pub fn from_wgsl(label: Option<&str>, wgsl: &str) -> Self {
        Self::from_wgsl_cow(label, std::borrow::Cow::Borrowed(wgsl))
    }

    /// Creates a shader module from borrowed or owned WGSL source without cloning `Cow::Owned`.
    pub(crate) fn from_wgsl_cow(label: Option<&str>, wgsl: std::borrow::Cow<'_, str>) -> Self {
        Self {
            label: label.map(str::to_owned),
            binary: Dx12ShaderBinary::Wgsl(wgsl.into_owned()),
        }
    }

    /// Returns a compatible precompiled DXBC/DXIL slice for `entry_point` and `constants`, or
    /// `None` when a WGSL module has no matching archive entry (or its `RDEF` conflicts with
    /// `bindings.sampler_index_buffers`) and must compile via [`wgsl_compiler`].
    pub(crate) fn try_resolve_precompiled<'a>(
        &'a self,
        entry_point: &str,
        bindings: &RootSignatureBindings,
        constants: &[(&str, f64)],
    ) -> Option<&'a [u8]> {
        match &self.binary {
            Dx12ShaderBinary::Dxbc(bytes) | Dx12ShaderBinary::Dxil(bytes) => Some(bytes.as_slice()),
            Dx12ShaderBinary::Wgsl(src) => {
                crate::builtin_dxbc::lookup_builtin_dxbc_with_constants(src, entry_point, constants)
                    .filter(|precompiled| {
                        dxbc_matches_sampler_index_buffers(
                            precompiled,
                            &bindings.sampler_index_buffers,
                        )
                    })
            }
        }
    }

    /// Resolves this shader module into raw DXBC/DXIL bytes for a specific entry point,
    /// pipeline layout, and optional pipeline override `constants`.
    pub(crate) fn resolve_bytecode<'a>(
        &'a self,
        entry_point: &str,
        stage: ShaderStageKind,
        bindings: &RootSignatureBindings,
        constants: &[(&str, f64)],
    ) -> Result<std::borrow::Cow<'a, [u8]>, ShaderError> {
        let precompiled = self.try_resolve_precompiled(entry_point, bindings, constants);
        self.resolve_bytecode_with_precompiled(entry_point, stage, bindings, constants, precompiled, None)
    }

    /// Like [`Self::resolve_bytecode`], reusing caller-validated `precompiled` bytes when
    /// `Some` and compiling WGSL via [`wgsl_compiler`] when `None`.
    pub(crate) fn resolve_bytecode_with_precompiled<'a>(
        &'a self,
        entry_point: &str,
        stage: ShaderStageKind,
        bindings: &RootSignatureBindings,
        constants: &[(&str, f64)],
        precompiled: Option<&'a [u8]>,
        paired_vertex: Option<(&str, &str)>,
    ) -> Result<std::borrow::Cow<'a, [u8]>, ShaderError> {
        match &self.binary {
            Dx12ShaderBinary::Dxbc(bytes) | Dx12ShaderBinary::Dxil(bytes) => {
                Ok(std::borrow::Cow::Borrowed(bytes.as_slice()))
            }
            Dx12ShaderBinary::Wgsl(src) => {
                if let Some(bytes) = precompiled {
                    return Ok(std::borrow::Cow::Borrowed(bytes));
                }
                let hook = wgsl_compiler().ok_or(ShaderError::NoWgslCompiler)?;
                let compiled = (hook.compile)(src, entry_point, stage, bindings, constants, paired_vertex)
                    .map_err(ShaderError::CompileFailed)?;
                validate_dxbc_container(&compiled)?;
                Ok(std::borrow::Cow::Owned(compiled))
            }
        }
    }
}

/// Crate-internal shader reference allowing `dx12::exports::ShaderModule` to borrow `'static`
/// precompiled DXBC slices zero-copy without altering the public `Dx12ShaderBinary` or
/// `Dx12ShaderModule` types.
#[derive(Clone, Copy)]
pub(crate) enum Dx12ShaderRef<'a> {
    Module(&'a Dx12ShaderModule),
    StaticDxbc(&'static [u8]),
}

impl<'a> Dx12ShaderRef<'a> {
    pub(crate) fn wgsl_source(self) -> Option<&'a str> {
        match self {
            Self::Module(Dx12ShaderModule { binary: Dx12ShaderBinary::Wgsl(src), .. }) => Some(src.as_str()),
            _ => None,
        }
    }

    pub(crate) fn try_resolve_precompiled(
        self,
        entry_point: &str,
        bindings: &RootSignatureBindings,
        constants: &[(&str, f64)],
    ) -> Option<&'a [u8]> {
        match self {
            Self::Module(module) => module.try_resolve_precompiled(entry_point, bindings, constants),
            Self::StaticDxbc(bytes) => Some(bytes),
        }
    }

    pub(crate) fn resolve_bytecode(
        self,
        entry_point: &str,
        stage: ShaderStageKind,
        bindings: &RootSignatureBindings,
        constants: &[(&str, f64)],
    ) -> Result<std::borrow::Cow<'a, [u8]>, ShaderError> {
        match self {
            Self::Module(module) => module.resolve_bytecode(entry_point, stage, bindings, constants),
            Self::StaticDxbc(bytes) => Ok(std::borrow::Cow::Borrowed(bytes)),
        }
    }

    pub(crate) fn resolve_bytecode_with_precompiled(
        self,
        entry_point: &str,
        stage: ShaderStageKind,
        bindings: &RootSignatureBindings,
        constants: &[(&str, f64)],
        precompiled: Option<&'a [u8]>,
        paired_vertex: Option<(&str, &str)>,
    ) -> Result<std::borrow::Cow<'a, [u8]>, ShaderError> {
        match self {
            Self::Module(module) => module.resolve_bytecode_with_precompiled(
                entry_point,
                stage,
                bindings,
                constants,
                precompiled,
                paired_vertex,
            ),
            Self::StaticDxbc(bytes) => Ok(std::borrow::Cow::Borrowed(bytes)),
        }
    }
}

/// FourCC identifier for the DXBC resource-definition reflection chunk (`"RDEF"`).
const RDEF_FOURCC: &[u8; 4] = b"RDEF";
const RDEF_MIN_LEN: usize = 28;
const RDEF_BIND_STRIDE_SM50: usize = 32;
const RDEF_BIND_STRIDE_SM51: usize = 40;
/// `D3D_SHADER_INPUT_TYPE` discriminants that consume SRV (`t#`) registers.
const D3D_SIT_TBUFFER: u32 = 1;
const D3D_SIT_TEXTURE: u32 = 2;
const D3D_SIT_STRUCTURED: u32 = 5;
const D3D_SIT_BYTEADDRESS: u32 = 7;

#[inline]
fn read_u32_le(bytes: &[u8], offset: usize) -> Option<u32> {
    let end = offset.checked_add(4)?;
    let slice = bytes.get(offset..end)?;
    Some(u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
}

/// Parses the bind-group index from a synthesized DX12 sampler-index SRV name
/// (`nagaGroup<G>SamplerIndexArray` or `_SamplerIdx_<G>`).
fn parse_sampler_index_group(name: &[u8]) -> Option<u32> {
    let digits = name
        .strip_prefix(b"nagaGroup")
        .and_then(|rest| rest.strip_suffix(b"SamplerIndexArray"))
        .or_else(|| name.strip_prefix(b"_SamplerIdx_"))?;
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse::<u32>().ok()
}

/// Returns `true` when `bytes`'s DXBC `RDEF` chunk (if present) agrees with `sampler_index_buffers`.
///
/// Built-in DXBC lookups are keyed only by WGSL hash and entry point, so a WGSL shader shared
/// across distinct root signatures (for example Windfoil with group 0's sampler-index SRV at
/// `(space 0, t4)` versus Classic at `(space 0, t3)`) can hit bytecode compiled for the wrong
/// layout. Returns `false` on any mismatched sampler-index SRV, any other SRV overlapping a
/// reserved sampler-index slot, or any malformed `RDEF`/container offset so
/// [`Dx12ShaderModule::resolve_bytecode`] falls through to [`wgsl_compiler`].
fn dxbc_matches_sampler_index_buffers(
    bytes: &[u8],
    sampler_index_buffers: &[(u32, (u32, u32))],
) -> bool {
    if bytes.len() < DXBC_MIN_LEN || &bytes[..4] != DXBC_MAGIC {
        return false;
    }
    let Some(chunk_count) = read_u32_le(bytes, 28).and_then(|n| usize::try_from(n).ok()) else {
        return false;
    };
    let Some(table_end) = chunk_count.checked_mul(4).and_then(|n| DXBC_MIN_LEN.checked_add(n)) else {
        return false;
    };
    if table_end > bytes.len() {
        return false;
    }
    for i in 0..chunk_count {
        let Some(chunk_off) =
            read_u32_le(bytes, DXBC_MIN_LEN + i * 4).and_then(|n| usize::try_from(n).ok())
        else {
            return false;
        };
        let Some(header_end) = chunk_off.checked_add(8) else {
            return false;
        };
        let Some(fourcc) = bytes.get(chunk_off..chunk_off + 4) else {
            return false;
        };
        let Some(chunk_len) =
            read_u32_le(bytes, chunk_off + 4).and_then(|n| usize::try_from(n).ok())
        else {
            return false;
        };
        let Some(chunk_end) = header_end.checked_add(chunk_len) else {
            return false;
        };
        let Some(payload) = bytes.get(header_end..chunk_end) else {
            return false;
        };
        if fourcc == RDEF_FOURCC {
            return rdef_matches_sampler_index_buffers(payload, sampler_index_buffers);
        }
    }
    true
}

fn rdef_matches_sampler_index_buffers(
    rdef: &[u8],
    sampler_index_buffers: &[(u32, (u32, u32))],
) -> bool {
    if rdef.len() < RDEF_MIN_LEN {
        return false;
    }
    let Some(rb_count) = read_u32_le(rdef, 8).and_then(|n| usize::try_from(n).ok()) else {
        return false;
    };
    if rb_count == 0 {
        return true;
    }
    let Some(rb_off) = read_u32_le(rdef, 12).and_then(|n| usize::try_from(n).ok()) else {
        return false;
    };
    let minor = rdef[16];
    let major = rdef[17];
    let is_sm51 = major > 5 || (major == 5 && minor >= 1);
    let stride = if is_sm51 { RDEF_BIND_STRIDE_SM51 } else { RDEF_BIND_STRIDE_SM50 };
    let Some(rb_end) = rb_count.checked_mul(stride).and_then(|n| rb_off.checked_add(n)) else {
        return false;
    };
    if rb_end > rdef.len() {
        return false;
    }
    for i in 0..rb_count {
        let entry_off = rb_off + i * stride;
        let Some(name_off) = read_u32_le(rdef, entry_off).and_then(|n| usize::try_from(n).ok()) else {
            return false;
        };
        let Some(name_tail) = rdef.get(name_off..) else {
            return false;
        };
        let Some(nul_pos) = name_tail.iter().position(|&b| b == 0) else {
            return false;
        };
        let name = &name_tail[..nul_pos];
        let Some(res_type) = read_u32_le(rdef, entry_off + 4) else {
            return false;
        };
        let Some(bind_point) = read_u32_le(rdef, entry_off + 20) else {
            return false;
        };
        let Some(bind_count) = read_u32_le(rdef, entry_off + 24) else {
            return false;
        };
        let space = if is_sm51 {
            let Some(sp) = read_u32_le(rdef, entry_off + 32) else {
                return false;
            };
            sp
        } else {
            0
        };
        if res_type == D3D_SIT_STRUCTURED
            && let Some(group) = parse_sampler_index_group(name)
        {
            let matches = sampler_index_buffers
                .iter()
                .find(|&&(g, _)| g == group)
                .is_some_and(|&(_, expected)| expected == (space, bind_point) && bind_count == 1);
            if !matches {
                return false;
            }
            continue;
        }
        if matches!(
            res_type,
            D3D_SIT_TBUFFER | D3D_SIT_TEXTURE | D3D_SIT_STRUCTURED | D3D_SIT_BYTEADDRESS
        ) {
            let overlaps = sampler_index_buffers.iter().any(|&(_, (sp, reg))| {
                sp == space
                    && reg >= bind_point
                    && (bind_count == 0 || reg - bind_point < bind_count)
            });
            if overlaps {
                return false;
            }
        }
    }
    true
}

/// Validates minimal DXBC/DXIL container framing (`"DXBC"` magic + 32-byte header).
pub fn validate_dxbc_container(bytes: &[u8]) -> Result<(), ShaderError> {
    if bytes.len() < DXBC_MIN_LEN {
        return Err(ShaderError::InvalidBytecode("bytecode shorter than 32-byte DXBC header"));
    }
    if &bytes[..4] != DXBC_MAGIC {
        return Err(ShaderError::InvalidBytecode("missing DXBC container magic"));
    }
    Ok(())
}

type D3DCompileFn = unsafe extern "system" fn(
    p_src_data: *const c_void,
    src_data_size: usize,
    p_source_name: *const u8,
    p_defines: *const c_void,
    p_include: *const c_void,
    p_entrypoint: *const u8,
    p_target: *const u8,
    flags1: u32,
    flags2: u32,
    pp_code: *mut *mut c_void,
    pp_error_msgs: *mut *mut c_void,
) -> HResult;

static FXC_COMPILE_FN: OnceLock<D3DCompileFn> = OnceLock::new();

fn load_fxc_compile() -> Result<D3DCompileFn, ShaderError> {
    if let Some(&func) = FXC_COMPILE_FN.get() {
        return Ok(func);
    }
    // Load strictly from System32 (`LOAD_LIBRARY_SEARCH_SYSTEM32`); failed loads are NOT cached
    // in `OnceLock` so transient failures never poison FXC permanently.
    let module: HMODULE = load_system_dll("d3dcompiler_47.dll")
        .ok_or_else(|| ShaderError::CompilerUnavailable("d3dcompiler_47.dll missing in System32".into()))?;
    // SAFETY: `module` is a process-lifetime System32 `HMODULE` and symbol name is NUL-terminated.
    let sym = unsafe { GetProcAddress(module, c"D3DCompile".as_ptr().cast()) }
        .ok_or_else(|| ShaderError::CompilerUnavailable("D3DCompile export missing".into()))?;
    // SAFETY: `D3DCompile` matches `D3DCompileFn` ABI.
    let func: D3DCompileFn = unsafe { std::mem::transmute_copy(&sym) };
    FXC_COMPILE_FN.set(func).ok();
    Ok(func)
}

/// Compiles HLSL source into DXBC bytecode via lazily loaded System32 `d3dcompiler_47.dll`.
///
/// Only invoked when a caller explicitly requests HLSL compilation; precompiled `.dxbc` paths
/// never touch `d3dcompiler_47.dll`.
pub fn compile_hlsl_fxc(
    hlsl: &str,
    entry_point: &str,
    target_profile: &str,
) -> Result<Vec<u8>, ShaderError> {
    let compile = load_fxc_compile()?;
    let entry_c = CString::new(entry_point)
        .map_err(|_| ShaderError::CompileFailed("entry point contains interior NUL".into()))?;
    let target_c = CString::new(target_profile)
        .map_err(|_| ShaderError::CompileFailed("target profile contains interior NUL".into()))?;

    let mut code_raw: *mut c_void = ptr::null_mut();
    let mut err_raw: *mut c_void = ptr::null_mut();
    // D3DCOMPILE_OPTIMIZATION_LEVEL3 = (1 << 15)
    const D3DCOMPILE_OPT3: u32 = 1 << 15;
    // SAFETY: `hlsl` slice, NUL-terminated `entry_c` and `target_c`, and out pointers are valid
    // for the duration of the synchronous `D3DCompile` call.
    let hr = unsafe {
        compile(
            hlsl.as_ptr().cast(),
            hlsl.len(),
            ptr::null(),
            ptr::null(),
            ptr::null(),
            entry_c.as_ptr().cast(),
            target_c.as_ptr().cast(),
            D3DCOMPILE_OPT3,
            0,
            &mut code_raw,
            &mut err_raw,
        )
    };
    let err_blob = if err_raw.is_null() {
        None
    } else {
        // SAFETY: `D3DCompile` returned an owned `ID3DBlob` COM reference.
        Some(unsafe { ID3DBlob::from_raw(err_raw) })
    };
    if hr.is_err() || code_raw.is_null() {
        if !code_raw.is_null() {
            // SAFETY: release partial blob on failure.
            drop(unsafe { ID3DBlob::from_raw(code_raw) });
        }
        let msg = err_blob
            .as_ref()
            .map(|b| {
                // SAFETY: `ID3DBlob` exposes a contiguous buffer of `GetBufferSize()` bytes.
                let slice = unsafe {
                    std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize())
                };
                String::from_utf8_lossy(slice).trim().to_owned()
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("D3DCompile failed with HRESULT {:#010x}", hr.0 as u32));
        return Err(ShaderError::CompileFailed(msg));
    }
    // SAFETY: `code_raw` is a non-null owned `ID3DBlob` returned by `D3DCompile`.
    let code_blob = unsafe { ID3DBlob::from_raw(code_raw) };
    // SAFETY: `code_blob` owns a contiguous buffer of `GetBufferSize()` bytes.
    let bytes = unsafe {
        std::slice::from_raw_parts(
            code_blob.GetBufferPointer().cast::<u8>(),
            code_blob.GetBufferSize(),
        )
    }
    .to_vec();
    validate_dxbc_container(&bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_dxbc_with_rdef(
        major: u8,
        minor: u8,
        entries: &[(&[u8], u32, u32, u32, u32)],
    ) -> Vec<u8> {
        let is_sm51 = major > 5 || (major == 5 && minor >= 1);
        let stride = if is_sm51 { RDEF_BIND_STRIDE_SM51 } else { RDEF_BIND_STRIDE_SM50 };
        let rb_off = RDEF_MIN_LEN;
        let names_base = rb_off + entries.len() * stride;
        let mut names = Vec::new();
        let mut rdef = Vec::new();
        rdef.extend_from_slice(&0u32.to_le_bytes()); // cb_count
        rdef.extend_from_slice(&0u32.to_le_bytes()); // cb_off
        rdef.extend_from_slice(&(entries.len() as u32).to_le_bytes());
        rdef.extend_from_slice(&(rb_off as u32).to_le_bytes());
        rdef.push(minor);
        rdef.push(major);
        rdef.extend_from_slice(&0xffffu16.to_le_bytes()); // pixel shader
        rdef.extend_from_slice(&0u32.to_le_bytes()); // flags
        rdef.extend_from_slice(&0u32.to_le_bytes()); // creator_off
        for &(name, res_type, space, bind_point, bind_count) in entries {
            let name_off = (names_base + names.len()) as u32;
            names.extend_from_slice(name);
            names.push(0);
            rdef.extend_from_slice(&name_off.to_le_bytes());
            rdef.extend_from_slice(&res_type.to_le_bytes());
            rdef.extend_from_slice(&0u32.to_le_bytes()); // return_type
            rdef.extend_from_slice(&1u32.to_le_bytes()); // dimension
            rdef.extend_from_slice(&0u32.to_le_bytes()); // num_samples
            rdef.extend_from_slice(&bind_point.to_le_bytes());
            rdef.extend_from_slice(&bind_count.to_le_bytes());
            rdef.extend_from_slice(&0u32.to_le_bytes()); // flags
            if is_sm51 {
                rdef.extend_from_slice(&space.to_le_bytes());
                rdef.extend_from_slice(&0u32.to_le_bytes()); // id
            }
        }
        rdef.extend_from_slice(&names);

        let chunk_off = (DXBC_MIN_LEN + 4) as u32;
        let total_len = (chunk_off as usize + 8 + rdef.len()) as u32;
        let mut blob = Vec::with_capacity(total_len as usize);
        blob.extend_from_slice(DXBC_MAGIC);
        blob.extend_from_slice(&[0u8; 16]); // digest
        blob.extend_from_slice(&1u32.to_le_bytes()); // version
        blob.extend_from_slice(&total_len.to_le_bytes());
        blob.extend_from_slice(&1u32.to_le_bytes()); // chunk_count
        blob.extend_from_slice(&chunk_off.to_le_bytes());
        blob.extend_from_slice(RDEF_FOURCC);
        blob.extend_from_slice(&(rdef.len() as u32).to_le_bytes());
        blob.extend_from_slice(&rdef);
        blob
    }

    #[test]
    fn rdef_guard_checks_sampler_index_buffers_and_srv_overlaps() {
        let windfoil = make_dxbc_with_rdef(
            5,
            1,
            &[
                (b"images", D3D_SIT_TEXTURE, 0, 1, 1),
                (b"nagaGroup0SamplerIndexArray", D3D_SIT_STRUCTURED, 0, 4, 1),
            ],
        );
        assert!(dxbc_matches_sampler_index_buffers(&windfoil, &[(0, (0, 4))]));
        assert!(!dxbc_matches_sampler_index_buffers(&windfoil, &[(0, (0, 3))]));
        assert!(!dxbc_matches_sampler_index_buffers(&windfoil, &[(0, (1, 4))]));
        assert!(!dxbc_matches_sampler_index_buffers(&windfoil, &[]));

        let wgsl_idx = make_dxbc_with_rdef(5, 1, &[(b"_SamplerIdx_1", D3D_SIT_STRUCTURED, 2, 6, 1)]);
        assert!(dxbc_matches_sampler_index_buffers(&wgsl_idx, &[(0, (0, 3)), (1, (2, 6))]));
        assert!(!dxbc_matches_sampler_index_buffers(&wgsl_idx, &[(0, (0, 3)), (1, (2, 5))]));

        // Regular SRV overlapping the sampler-index slot is rejected; CBV (type 0) is not.
        let srv_overlap = make_dxbc_with_rdef(5, 1, &[(b"tex", D3D_SIT_TEXTURE, 0, 3, 1)]);
        assert!(!dxbc_matches_sampler_index_buffers(&srv_overlap, &[(0, (0, 3))]));
        let cbv_same_reg = make_dxbc_with_rdef(5, 1, &[(b"g", 0, 0, 3, 1)]);
        assert!(dxbc_matches_sampler_index_buffers(&cbv_same_reg, &[(0, (0, 3))]));

        // SM 5.0 (32-byte entries, implicit space 0) and malformed/empty containers.
        let sm50 = make_dxbc_with_rdef(5, 0, &[(b"nagaGroup0SamplerIndexArray", D3D_SIT_STRUCTURED, 9, 3, 1)]);
        assert!(dxbc_matches_sampler_index_buffers(&sm50, &[(0, (0, 3))]));
        assert!(!dxbc_matches_sampler_index_buffers(&sm50, &[(0, (0, 4))]));
        assert!(!dxbc_matches_sampler_index_buffers(&windfoil[..windfoil.len() - 4], &[(0, (0, 4))]));
        assert!(!dxbc_matches_sampler_index_buffers(&windfoil[..16], &[]));

        let mut no_rdef = vec![0u8; DXBC_MIN_LEN];
        no_rdef[..4].copy_from_slice(DXBC_MAGIC);
        assert!(dxbc_matches_sampler_index_buffers(&no_rdef, &[(0, (0, 3))]));

        let dxbc_mod = Dx12ShaderModule::from_dxbc(None, &windfoil).unwrap();
        let bindings = RootSignatureBindings { sampler_index_buffers: vec![(0, (0, 3))], ..Default::default() };
        assert_eq!(dxbc_mod.try_resolve_precompiled("fs", &bindings, &[]), Some(windfoil.as_slice()));
        let wgsl_mod = Dx12ShaderModule::from_wgsl(None, "");
        assert!(matches!(
            wgsl_mod.resolve_bytecode_with_precompiled("fs", ShaderStageKind::Fragment, &bindings, &[], Some(&windfoil), None),
            Ok(std::borrow::Cow::Borrowed(b)) if b == windfoil.as_slice(),
        ));
    }

    #[test]
    fn from_wgsl_cow_moves_owned_source_without_cloning() {
        let owned = String::from("@vertex fn vs() -> @builtin(position) vec4<f32> { return vec4<f32>(0.0); }");
        let ptr = owned.as_ptr();
        let len = owned.len();
        let module = Dx12ShaderModule::from_wgsl_cow(Some("owned"), std::borrow::Cow::Owned(owned));
        assert_eq!(module.label.as_deref(), Some("owned"));
        assert!(matches!(
            module.binary,
            Dx12ShaderBinary::Wgsl(ref src) if src.as_ptr() == ptr && src.len() == len
        ));
    }

    #[test]
    fn shader_ref_static_dxbc_borrows_without_cloning_and_preserves_public_layout() {
        static VALID: [u8; DXBC_MIN_LEN] = {
            let mut buf = [0u8; DXBC_MIN_LEN];
            buf[0] = b'D';
            buf[1] = b'X';
            buf[2] = b'B';
            buf[3] = b'C';
            buf
        };
        assert!(validate_dxbc_container(&VALID).is_ok());
        assert!(matches!(validate_dxbc_container(b"DXBC"), Err(ShaderError::InvalidBytecode(_))));
        assert!(matches!(validate_dxbc_container(&[0u8; DXBC_MIN_LEN]), Err(ShaderError::InvalidBytecode(_))));

        let bindings = RootSignatureBindings::default();
        let static_ref = Dx12ShaderRef::StaticDxbc(&VALID);
        let pre = static_ref.try_resolve_precompiled("vs", &bindings, &[]).expect("static pre");
        assert_eq!(pre.as_ptr(), VALID.as_ptr());
        assert_eq!(pre.len(), VALID.len());
        assert!(matches!(
            static_ref.resolve_bytecode("cs", ShaderStageKind::Compute, &bindings, &[]),
            Ok(std::borrow::Cow::Borrowed(b)) if b.as_ptr() == VALID.as_ptr() && b.len() == VALID.len()
        ));
        assert!(matches!(
            static_ref.resolve_bytecode_with_precompiled("vs", ShaderStageKind::Vertex, &bindings, &[], None, None),
            Ok(std::borrow::Cow::Borrowed(b)) if b.as_ptr() == VALID.as_ptr() && b.len() == VALID.len()
        ));

        let owned = Dx12ShaderModule::from_dxbc(Some("owned"), &VALID).expect("owned dxbc");
        assert!(matches!(
            Dx12ShaderRef::Module(&owned).resolve_bytecode("vs", ShaderStageKind::Vertex, &bindings, &[]),
            Ok(std::borrow::Cow::Borrowed(b)) if b == VALID
        ));

        // Public `Dx12ShaderModule` fields and exhaustive `Dx12ShaderBinary` variants stay unchanged.
        let literal = Dx12ShaderModule {
            label: Some(String::from("lit")),
            binary: Dx12ShaderBinary::Dxbc(Vec::new()),
        };
        let label_ref: Option<&String> = literal.label.as_ref();
        assert_eq!(label_ref.map(String::as_str), Some("lit"));
        match literal.binary {
            Dx12ShaderBinary::Dxbc(v) => assert!(v.is_empty()),
            Dx12ShaderBinary::Dxil(_) | Dx12ShaderBinary::Wgsl(_) => panic!("unexpected variant"),
        }
    }
}