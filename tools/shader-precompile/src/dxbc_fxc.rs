//! Windows System32 `d3dcompiler_47.dll` FXC compiler wrapper for offline `.dxbc` precompilation.

#[cfg(target_os = "windows")]
mod imp {
    #![allow(unsafe_code)]

    use std::ffi::{CString, c_void};
    use std::ptr;
    use std::sync::OnceLock;

    use windows_sys::Win32::Foundation::HMODULE;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };

    const DXBC_MAGIC: &[u8; 4] = b"DXBC";
    const DXBC_MIN_LEN: usize = 32;
    const D3DCOMPILE_OPTIMIZATION_LEVEL3: u32 = 1 << 15;

    #[repr(C)]
    struct ID3DBlobVtbl {
        _query_interface: *const c_void,
        _add_ref: *const c_void,
        release: unsafe extern "system" fn(this: *mut ID3DBlob) -> u32,
        get_buffer_pointer: unsafe extern "system" fn(this: *mut ID3DBlob) -> *mut c_void,
        get_buffer_size: unsafe extern "system" fn(this: *mut ID3DBlob) -> usize,
    }

    #[repr(C)]
    struct ID3DBlob {
        vtbl: *const ID3DBlobVtbl,
    }

    struct OwnedBlob(*mut ID3DBlob);

    impl OwnedBlob {
        unsafe fn from_raw(raw: *mut c_void) -> Option<Self> {
            if raw.is_null() { None } else { Some(Self(raw.cast())) }
        }

        fn as_slice(&self) -> &[u8] {
            // SAFETY: `self.0` is a valid non-null `ID3DBlob` COM object returned by `D3DCompile`.
            unsafe {
                let vtbl = &*(*self.0).vtbl;
                let ptr = (vtbl.get_buffer_pointer)(self.0).cast::<u8>();
                let len = (vtbl.get_buffer_size)(self.0);
                if ptr.is_null() || len == 0 {
                    &[]
                } else {
                    std::slice::from_raw_parts(ptr, len)
                }
            }
        }
    }

    impl Drop for OwnedBlob {
        fn drop(&mut self) {
            // SAFETY: `self.0` holds one COM reference owned by `OwnedBlob`.
            unsafe {
                let vtbl = &*(*self.0).vtbl;
                let _ = (vtbl.release)(self.0);
            }
        }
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
    ) -> i32;

    static FXC_FN: OnceLock<D3DCompileFn> = OnceLock::new();

    fn load_fxc() -> Result<D3DCompileFn, String> {
        if let Some(&f) = FXC_FN.get() {
            return Ok(f);
        }
        let dll_wide: Vec<u16> = "d3dcompiler_47.dll\0".encode_utf16().collect();
        // SAFETY: NUL-terminated UTF-16 System32 DLL name.
        let module: HMODULE =
            unsafe { LoadLibraryExW(dll_wide.as_ptr(), ptr::null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if module.is_null() {
            return Err("d3dcompiler_47.dll not found in System32".to_owned());
        }
        // SAFETY: `module` is a valid loaded DLL handle and symbol name is NUL-terminated.
        let sym = unsafe { GetProcAddress(module, b"D3DCompile\0".as_ptr()) }
            .ok_or_else(|| "D3DCompile export missing in d3dcompiler_47.dll".to_owned())?;
        // SAFETY: `D3DCompile` matches `D3DCompileFn` ABI.
        let func: D3DCompileFn = unsafe { std::mem::transmute_copy(&sym) };
        let _ = FXC_FN.set(func);
        Ok(func)
    }

    pub fn compile_hlsl(
        label: &str,
        hlsl: &str,
        entry_point: &str,
        profile: &str,
    ) -> Result<Vec<u8>, String> {
        let compile = load_fxc()?;
        let entry_c = CString::new(entry_point)
            .map_err(|_| format!("{label}: entry point contains NUL"))?;
        let profile_c = CString::new(profile)
            .map_err(|_| format!("{label}: profile contains NUL"))?;

        let mut code_raw: *mut c_void = ptr::null_mut();
        let mut err_raw: *mut c_void = ptr::null_mut();
        // SAFETY: buffers and NUL-terminated strings stay alive for the synchronous call.
        let hr = unsafe {
            compile(
                hlsl.as_ptr().cast(),
                hlsl.len(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                entry_c.as_ptr().cast(),
                profile_c.as_ptr().cast(),
                D3DCOMPILE_OPTIMIZATION_LEVEL3,
                0,
                &mut code_raw,
                &mut err_raw,
            )
        };
        // SAFETY: `D3DCompile` transfers COM ownership of non-null output blobs.
        let err_blob = unsafe { OwnedBlob::from_raw(err_raw) };
        // SAFETY: `D3DCompile` transfers COM ownership of non-null code blob.
        let code_blob = unsafe { OwnedBlob::from_raw(code_raw) };

        if hr < 0 || code_blob.is_none() {
            let msg = err_blob
                .as_ref()
                .map(|b| String::from_utf8_lossy(b.as_slice()).trim().to_owned())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("D3DCompile HRESULT {:#010x}", hr as u32));
            return Err(format!("{label} ({entry_point}/{profile}): {msg}"));
        }
        let bytes = code_blob.unwrap().as_slice().to_vec();
        if bytes.len() < DXBC_MIN_LEN || &bytes[..4] != DXBC_MAGIC {
            return Err(format!("{label} ({entry_point}): invalid DXBC container header"));
        }
        Ok(bytes)
    }
}

#[cfg(not(target_os = "windows"))]
mod imp {
    pub fn compile_hlsl(
        label: &str,
        _hlsl: &str,
        entry_point: &str,
        profile: &str,
    ) -> Result<Vec<u8>, String> {
        Err(format!(
            "{label} ({entry_point}/{profile}): --dxbc requires Windows (System32 d3dcompiler_47.dll)"
        ))
    }
}

pub use imp::compile_hlsl;