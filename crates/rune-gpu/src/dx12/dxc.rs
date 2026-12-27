//! Lazy dynamic DirectX Shader Compiler (`dxcompiler.dll`) loader and SM 6.0 HLSL -> DXIL
//! compiler for the direct DX12 backend.
//!
//! Only invoked when runtime WGSL compilation selects `Dx12Compiler::DynamicDxc { dxc_path }`
//! (explicitly via `Dx12BackendOptions::shader_compiler` or via `dx12_compiler::pick()` when
//! `Dx12Compiler::Auto` is active). Precompiled `.dxbc` / `.dxil` paths never load DXC or FXC.

#![allow(unsafe_code)]
#![cfg_attr(not(feature = "wgsl-compiler"), allow(dead_code))]

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr;
use std::sync::Mutex;

use rune_win32::Win32::Foundation::{FreeLibrary, HMODULE};
use rune_win32::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_FLAGS, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};

use crate::dx12::shader::{
    ShaderError, ShaderStageKind, compile_hlsl_fxc_with_flags, fxc_compile_flags,
    validate_dxbc_container,
};
use crate::win_com::{DxWrapper, Guid, HResult, ID3DBlob, IUnknownVtbl};

/// Win32 `LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR` (`0x0000_0100`): searches the directory containing the
/// explicitly named absolute DLL path when resolving its dependencies.
const LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR: LOAD_LIBRARY_FLAGS = 0x0000_0100;

/// `DXC_CP_UTF8` encoding constant from `dxcapi.h`.
const DXC_CP_UTF8: u32 = 65001;
/// `DXC_OUT_OBJECT` output kind from `dxcapi.h`.
const DXC_OUT_OBJECT: u32 = 1;
/// `DXC_OUT_ERRORS` output kind from `dxcapi.h`.
const DXC_OUT_ERRORS: u32 = 2;

/// `CLSID_DxcCompiler` (`73e22d93-e6ce-47f3-b5bf-f0664f39c1b0`).
const CLSID_DXC_COMPILER: Guid = Guid::from_u128(0x73e2_2d93_e6ce_47f3_b5bf_f066_4f39_c1b0);
/// `IID_IDxcCompiler3` (`228b4687-5a6a-4730-900c-9702b2203f54`).
const IID_IDXC_COMPILER3: Guid = Guid::from_u128(0x228b_4687_5a6a_4730_900c_9702_b220_3f54);
/// `IID_IDxcResult` (`58346cda-dde7-4497-9461-6f87af5e0659`).
const IID_IDXC_RESULT: Guid = Guid::from_u128(0x5834_6cda_dde7_4497_9461_6f87_af5e_0659);
/// `IID_IDxcBlob` (`8ba5fb08-5195-40e2-ac58-0d989c3a0102`, alias of `ID3DBlob`).
const IID_IDXC_BLOB: Guid = Guid::from_u128(0x8ba5_fb08_5195_40e2_ac58_0d98_9c3a_0102);
/// `IID_IDxcBlobUtf8` (`3da636c9-ba71-4024-a301-30cbf125305b`, inherits from `IDxcBlob`).
const IID_IDXC_BLOB_UTF8: Guid = Guid::from_u128(0x3da6_36c9_ba71_4024_a301_30cb_f125_305b);

type DxcCreateInstanceFn = unsafe extern "system" fn(
    rclsid: *const Guid,
    riid: *const Guid,
    ppv: *mut *mut c_void,
) -> HResult;

#[repr(C)]
struct DxcBuffer {
    ptr: *const c_void,
    size: usize,
    encoding: u32,
}

#[repr(C)]
struct IDxcCompiler3Vtbl {
    base: IUnknownVtbl,
    compile: unsafe extern "system" fn(
        this: *mut c_void,
        p_source: *const DxcBuffer,
        p_arguments: *const *const u16,
        arg_count: u32,
        p_include_handler: *mut c_void,
        riid: *const Guid,
        pp_result: *mut *mut c_void,
    ) -> HResult,
}

/// Prefix of `IDxcResult`'s vtable (`IUnknown` + `IDxcOperationResult` + `HasOutput`/`GetOutput`).
#[repr(C)]
struct IDxcResultVtbl {
    base: IUnknownVtbl,
    get_status: unsafe extern "system" fn(this: *mut c_void, p_status: *mut HResult) -> HResult,
    get_result: unsafe extern "system" fn(this: *mut c_void, pp_result: *mut *mut c_void) -> HResult,
    get_error_buffer:
        unsafe extern "system" fn(this: *mut c_void, pp_errors: *mut *mut c_void) -> HResult,
    has_output: unsafe extern "system" fn(this: *mut c_void, dxc_out_kind: u32) -> i32,
    get_output: unsafe extern "system" fn(
        this: *mut c_void,
        dxc_out_kind: u32,
        iid: *const Guid,
        ppv_object: *mut *mut c_void,
        pp_output_name: *mut *mut c_void,
    ) -> HResult,
}

/// Minimal RAII owner for a non-null COM interface pointer returned by `dxcompiler.dll`.
struct OwnedCom(*mut c_void);

impl Drop for OwnedCom {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: `self.0` holds one owned COM reference whose first pointer is a valid
            // `IUnknownVtbl` for the lifetime of the process-pinned `dxcompiler.dll`.
            unsafe {
                let vtbl = *(self.0.cast::<*const IUnknownVtbl>());
                ((*vtbl).Release)(self.0);
            }
        }
    }
}

/// Process-lifetime cache of loaded `dxcompiler.dll` paths and their `DxcCreateInstance` entry
/// points. Handles are intentionally never unloaded once cached so returned function pointers and
/// COM vtables remain valid.
static DXC_LIBS: Mutex<Vec<(String, DxcCreateInstanceFn)>> = Mutex::new(Vec::new());

fn wide_nul_str(s: &str) -> Result<Vec<u16>, ShaderError> {
    if s.as_bytes().contains(&0) {
        return Err(ShaderError::CompileFailed("DXC argument contains interior NUL".into()));
    }
    Ok(s.encode_utf16().chain(std::iter::once(0)).collect())
}

fn wide_nul_path(path: &Path) -> Option<Vec<u16>> {
    let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
    if wide.is_empty() || wide.contains(&0) {
        return None;
    }
    wide.push(0);
    Some(wide)
}

fn load_dxc_create_instance(dxc_path: &str) -> Result<DxcCreateInstanceFn, ShaderError> {
    let path = Path::new(dxc_path);
    if dxc_path.is_empty() || !path.is_absolute() {
        return Err(ShaderError::CompilerUnavailable(format!(
            "dxcompiler.dll path must be absolute, got {dxc_path:?}"
        )));
    }
    let wide = wide_nul_path(path).ok_or_else(|| {
        ShaderError::CompilerUnavailable("dxcompiler.dll path contains interior NUL".into())
    })?;

    if let Some(&(_, func)) = DXC_LIBS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(p, _)| p == dxc_path)
    {
        return Ok(func);
    }

    let flags = LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32;

    // Pre-load a sibling `dxil.dll` from the same directory (when present) so DXC finds its
    // matching DXIL validator/signer even when the directory is outside `PATH` and the exe folder.
    let mut dxil_module: HMODULE = ptr::null_mut();
    if let Some(dir) = path.parent() {
        let dxil_path = dir.join("dxil.dll");
        if dxil_path.is_file()
            && let Some(dxil_wide) = wide_nul_path(&dxil_path)
        {
            // SAFETY: `dxil_wide` is a NUL-terminated absolute path and `flags` restricts
            // dependency resolution to the DLL's own directory and System32.
            dxil_module = unsafe { LoadLibraryExW(dxil_wide.as_ptr(), ptr::null_mut(), flags) };
        }
    }

    // SAFETY: `wide` is a NUL-terminated absolute path and `flags` restricts dependency
    // resolution to the DLL's own directory and System32 (never `PATH` or CWD).
    let module: HMODULE = unsafe { LoadLibraryExW(wide.as_ptr(), ptr::null_mut(), flags) };
    if module.is_null() {
        if !dxil_module.is_null() {
            // SAFETY: `dxil_module` is a live handle just returned by `LoadLibraryExW`.
            unsafe { FreeLibrary(dxil_module) };
        }
        return Err(ShaderError::CompilerUnavailable(format!(
            "failed to load dxcompiler.dll from {dxc_path:?}"
        )));
    }

    // SAFETY: `module` is a live `HMODULE` and the symbol name is NUL-terminated.
    let Some(sym) = (unsafe { GetProcAddress(module, c"DxcCreateInstance".as_ptr().cast()) })
    else {
        // SAFETY: `module` (and optional `dxil_module`) were just loaded and are not cached.
        unsafe {
            FreeLibrary(module);
            if !dxil_module.is_null() {
                FreeLibrary(dxil_module);
            }
        }
        return Err(ShaderError::CompilerUnavailable(format!(
            "DxcCreateInstance export missing in {dxc_path:?}"
        )));
    };

    // SAFETY: `DxcCreateInstance` matches `DxcCreateInstanceFn` (`HRESULT __stdcall(REFCLSID, REFIID, LPVOID*)`).
    let func: DxcCreateInstanceFn = unsafe { std::mem::transmute_copy(&sym) };

    let duplicate = {
        let mut guard = DXC_LIBS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&(_, existing)) = guard.iter().find(|(p, _)| p == dxc_path) {
            Some(existing)
        } else {
            guard.push((dxc_path.to_owned(), func));
            None
        }
    };
    if let Some(existing) = duplicate {
        // SAFETY: release redundant loader references from a racing load; the winning entry keeps
        // the DLL pinned for the process lifetime.
        unsafe {
            FreeLibrary(module);
            if !dxil_module.is_null() {
                FreeLibrary(dxil_module);
            }
        }
        return Ok(existing);
    }
    Ok(func)
}

fn read_blob_bytes(blob: &ID3DBlob) -> Vec<u8> {
    // SAFETY: `blob` is a live `IDxcBlob` (ABI-identical to `ID3DBlob`).
    let (data, len) = unsafe { (blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) };
    if data.is_null() || len == 0 {
        return Vec::new();
    }
    // SAFETY: `data` is non-null and valid for `len` contiguous bytes owned by `blob`.
    unsafe { std::slice::from_raw_parts(data, len) }.to_vec()
}

fn build_dxc_args(entry_point: &str, target_profile: &str) -> Result<[Vec<u16>; 7], ShaderError> {
    Ok([
        wide_nul_str("-E")?,
        wide_nul_str(entry_point)?,
        wide_nul_str("-T")?,
        wide_nul_str(target_profile)?,
        wide_nul_str("-HV")?,
        wide_nul_str("2018")?,
        wide_nul_str("-O3")?,
    ])
}

/// Compiles HLSL source into DXIL bytecode (in a `DXBC` container) via a lazily loaded
/// `dxcompiler.dll` at the explicit absolute path `dxc_path`.
pub(crate) fn compile_hlsl_dxc(
    dxc_path: &str,
    hlsl: &str,
    entry_point: &str,
    target_profile: &str,
) -> Result<Vec<u8>, ShaderError> {
    let create_instance = load_dxc_create_instance(dxc_path)?;
    let args = build_dxc_args(entry_point, target_profile)?;
    let arg_ptrs: [*const u16; 7] = [
        args[0].as_ptr(),
        args[1].as_ptr(),
        args[2].as_ptr(),
        args[3].as_ptr(),
        args[4].as_ptr(),
        args[5].as_ptr(),
        args[6].as_ptr(),
    ];

    // Create a fresh `IDxcCompiler3` per compile because a single instance is not guaranteed
    // thread-safe across concurrent `Compile` calls.
    let mut compiler_raw: *mut c_void = ptr::null_mut();
    // SAFETY: `CLSID_DXC_COMPILER`, `IID_IDXC_COMPILER3`, and `compiler_raw` are valid pointers.
    let hr = unsafe { create_instance(&CLSID_DXC_COMPILER, &IID_IDXC_COMPILER3, &mut compiler_raw) };
    if hr.is_err() || compiler_raw.is_null() {
        return Err(ShaderError::CompilerUnavailable(format!(
            "DxcCreateInstance(IDxcCompiler3) failed with HRESULT {:#010x}",
            hr.0 as u32
        )));
    }
    let compiler = OwnedCom(compiler_raw);

    let source = DxcBuffer {
        ptr: hlsl.as_ptr().cast(),
        size: hlsl.len(),
        encoding: DXC_CP_UTF8,
    };
    let mut result_raw: *mut c_void = ptr::null_mut();
    // SAFETY: `compiler.0` is a live `IDxcCompiler3`; `source`, `arg_ptrs` (all NUL-terminated
    // UTF-16 strings owned by `args`), `IID_IDXC_RESULT`, and `result_raw` remain valid for the
    // synchronous `Compile` call.
    let hr = unsafe {
        let vtbl = *(compiler.0.cast::<*const IDxcCompiler3Vtbl>());
        ((*vtbl).compile)(
            compiler.0,
            &source,
            arg_ptrs.as_ptr(),
            arg_ptrs.len() as u32,
            ptr::null_mut(),
            &IID_IDXC_RESULT,
            &mut result_raw,
        )
    };
    if hr.is_err() || result_raw.is_null() {
        return Err(ShaderError::CompileFailed(format!(
            "IDxcCompiler3::Compile failed with HRESULT {:#010x}",
            hr.0 as u32
        )));
    }
    let result = OwnedCom(result_raw);

    let mut status = HResult::S_OK;
    // SAFETY: `result.0` is a live `IDxcResult` and `status` is a valid out-pointer.
    let status_hr = unsafe {
        let vtbl = *(result.0.cast::<*const IDxcResultVtbl>());
        ((*vtbl).get_status)(result.0, &mut status)
    };
    if status_hr.is_err() || status.is_err() {
        let mut err_raw: *mut c_void = ptr::null_mut();
        // SAFETY: `result.0` is a live `IDxcResult`; `err_raw` is a valid out-pointer and
        // `ppOutputName` is optional (`null`).
        let err_hr = unsafe {
            let vtbl = *(result.0.cast::<*const IDxcResultVtbl>());
            ((*vtbl).get_output)(
                result.0,
                DXC_OUT_ERRORS,
                &IID_IDXC_BLOB_UTF8,
                &mut err_raw,
                ptr::null_mut(),
            )
        };
        let msg = if err_hr.is_ok() && !err_raw.is_null() {
            // SAFETY: `IDxcBlobUtf8` inherits from `IDxcBlob` (alias of `ID3DBlob`) and `err_raw`
            // is an owned non-null COM reference.
            let blob = unsafe { ID3DBlob::from_raw(err_raw) };
            let raw = read_blob_bytes(&blob);
            String::from_utf8_lossy(&raw).trim_matches('\0').trim().to_owned()
        } else {
            String::new()
        };
        let code = if status_hr.is_err() { status_hr.0 } else { status.0 };
        let msg = if msg.is_empty() {
            format!("DXC compile failed with HRESULT {:#010x}", code as u32)
        } else {
            msg
        };
        return Err(ShaderError::CompileFailed(msg));
    }

    let mut obj_raw: *mut c_void = ptr::null_mut();
    // SAFETY: `result.0` is a live `IDxcResult`; `obj_raw` is a valid out-pointer and
    // `ppOutputName` is optional (`null`).
    let obj_hr = unsafe {
        let vtbl = *(result.0.cast::<*const IDxcResultVtbl>());
        ((*vtbl).get_output)(
            result.0,
            DXC_OUT_OBJECT,
            &IID_IDXC_BLOB,
            &mut obj_raw,
            ptr::null_mut(),
        )
    };
    if obj_hr.is_err() || obj_raw.is_null() {
        return Err(ShaderError::CompileFailed(format!(
            "IDxcResult::GetOutput(DXC_OUT_OBJECT) failed with HRESULT {:#010x}",
            obj_hr.0 as u32
        )));
    }
    // SAFETY: `obj_raw` is a non-null owned `IDxcBlob` (alias of `ID3DBlob`).
    let obj_blob = unsafe { ID3DBlob::from_raw(obj_raw) };
    let bytes = read_blob_bytes(&obj_blob);
    validate_dxbc_container(&bytes)?;
    Ok(bytes)
}

#[inline]
const fn dxc_profile(stage: ShaderStageKind) -> &'static str {
    match stage {
        ShaderStageKind::Vertex => "vs_6_0",
        ShaderStageKind::Fragment => "ps_6_0",
        ShaderStageKind::Compute => "cs_6_0",
    }
}

#[inline]
const fn fxc_profile(stage: ShaderStageKind) -> &'static str {
    match stage {
        ShaderStageKind::Vertex => "vs_5_1",
        ShaderStageKind::Fragment => "ps_5_1",
        ShaderStageKind::Compute => "cs_5_1",
    }
}

/// Compiles `hlsl` for `stage` using the configured [`crate::Dx12Compiler`], falling back to FXC
/// (and latching the process-wide fallback diagnostic) only when `dxcompiler.dll` cannot be loaded
/// or instantiated.
pub(crate) fn compile_hlsl_for_stage(
    hlsl: &str,
    entry_point: &str,
    stage: ShaderStageKind,
    compiler: &crate::Dx12Compiler,
    is_software: bool,
) -> Result<Vec<u8>, ShaderError> {
    let picked;
    let effective = match compiler {
        crate::Dx12Compiler::Auto => {
            picked = crate::dx12_compiler::pick();
            &picked
        }
        other => other,
    };
    if let crate::Dx12Compiler::DynamicDxc { dxc_path } = effective {
        match compile_hlsl_dxc(dxc_path, hlsl, entry_point, dxc_profile(stage)) {
            Ok(bytes) => return Ok(bytes),
            Err(ShaderError::CompilerUnavailable(_)) => {
                crate::dx12_compiler::latch_fxc_fallback(dxc_path);
                crate::dx12_compiler::flush_fallback_notice();
            }
            Err(err) => return Err(err),
        }
    }
    compile_hlsl_fxc_with_flags(
        hlsl,
        entry_point,
        fxc_profile(stage),
        fxc_compile_flags(is_software),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_match_shader_models() {
        assert_eq!(dxc_profile(ShaderStageKind::Vertex), "vs_6_0");
        assert_eq!(dxc_profile(ShaderStageKind::Fragment), "ps_6_0");
        assert_eq!(dxc_profile(ShaderStageKind::Compute), "cs_6_0");
        assert_eq!(fxc_profile(ShaderStageKind::Vertex), "vs_5_1");
        assert_eq!(fxc_profile(ShaderStageKind::Fragment), "ps_5_1");
        assert_eq!(fxc_profile(ShaderStageKind::Compute), "cs_5_1");
    }

    #[test]
    fn build_dxc_args_encodes_expected_flags_and_rejects_nul() {
        let args = build_dxc_args("fs", "ps_6_0").expect("valid args");
        let decoded: Vec<String> = args
            .iter()
            .map(|w| {
                assert_eq!(w.last(), Some(&0));
                String::from_utf16(&w[..w.len() - 1]).expect("valid utf-16")
            })
            .collect();
        assert_eq!(decoded, ["-E", "fs", "-T", "ps_6_0", "-HV", "2018", "-O3"]);
        assert!(build_dxc_args("bad\0ep", "ps_6_0").is_err());
    }

    #[test]
    fn compile_hlsl_dxc_rejects_relative_and_missing_paths() {
        assert!(matches!(
            compile_hlsl_dxc("dxcompiler.dll", "", "vs", "vs_6_0"),
            Err(ShaderError::CompilerUnavailable(_))
        ));
        assert!(matches!(
            compile_hlsl_dxc(r"C:\nonexistent-rune-dxc-dir\dxcompiler.dll", "", "vs", "vs_6_0"),
            Err(ShaderError::CompilerUnavailable(_))
        ));
    }
}
