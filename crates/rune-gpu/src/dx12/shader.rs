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
    if crate::wgsl_hooks::wgsl_hooks_for(crate::wgsl_hooks::HOOK_HLSL).is_some() {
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
) -> Result<Vec<u8>, String> {
    let table = crate::wgsl_hooks::wgsl_hooks_for(crate::wgsl_hooks::HOOK_HLSL)
        .ok_or_else(|| ShaderError::NoWgslCompiler.to_string())?;
    let req = crate::wgsl_hooks::HlslEmitRequest {
        source,
        entry_point: Some(entry_point),
        resource_map: &bindings.resource_map,
        sampler_index_buffers: &bindings.sampler_index_buffers,
        immediates_register: bindings.immediates.map(|(sp, reg, _)| (sp, reg)),
        constants,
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
        Self {
            label: label.map(str::to_owned),
            binary: Dx12ShaderBinary::Wgsl(wgsl.to_owned()),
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
        match &self.binary {
            Dx12ShaderBinary::Dxbc(bytes) | Dx12ShaderBinary::Dxil(bytes) => {
                Ok(std::borrow::Cow::Borrowed(bytes.as_slice()))
            }
            Dx12ShaderBinary::Wgsl(src) => {
                if let Some(precompiled) =
                    crate::builtin_dxbc::lookup_builtin_dxbc_with_constants(src, entry_point, constants)
                {
                    return Ok(std::borrow::Cow::Borrowed(precompiled));
                }
                let hook = wgsl_compiler().ok_or(ShaderError::NoWgslCompiler)?;
                let compiled = (hook.compile)(src, entry_point, stage, bindings, constants)
                    .map_err(ShaderError::CompileFailed)?;
                validate_dxbc_container(&compiled)?;
                Ok(std::borrow::Cow::Owned(compiled))
            }
        }
    }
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