//! Locating the process's running `JavaVM*` through the dynamic loader.

use std::ffi::{c_char, c_int, c_void};
use std::mem::transmute;
use std::ptr::{self, NonNull};

use rune_core::android_ffi::{JNI_OK, JavaVM, jint, jsize};

// Android bionic `<dlfcn.h>` constants (differ between LP64 and ILP32).
const RTLD_NOLOAD: c_int = 0x4;
#[cfg(target_pointer_width = "64")]
const RTLD_NOW: c_int = 2;
#[cfg(target_pointer_width = "32")]
const RTLD_NOW: c_int = 0;
#[cfg(target_pointer_width = "64")]
const RTLD_DEFAULT: *mut c_void = ptr::null_mut();
#[cfg(target_pointer_width = "32")]
const RTLD_DEFAULT: *mut c_void = (-1isize) as *mut c_void;

#[link(name = "dl")]
unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
}

type GetCreatedJavaVmsFn =
    unsafe extern "system" fn(vm_buf: *mut *mut JavaVM, buf_len: jsize, n_vms: *mut jsize) -> jint;

struct DlHandle(NonNull<c_void>);

impl Drop for DlHandle {
    fn drop(&mut self) {
        // SAFETY: `self.0` was returned by `dlopen(..., RTLD_NOLOAD | RTLD_NOW)` and has not
        // yet been closed; `dlclose` balances the dynamic-loader refcount increment.
        unsafe {
            let _ = dlclose(self.0.as_ptr());
        }
    }
}

/// Resolves `JNI_GetCreatedJavaVMs` from `handle` and queries the first running `JavaVM*`.
///
/// # Safety
/// `handle` must be `RTLD_DEFAULT` or a live handle returned by `dlopen` that remains open until
/// this call returns.
unsafe fn query_vm_from_handle(handle: *mut c_void) -> *mut JavaVM {
    let mut vm: *mut JavaVM = ptr::null_mut();
    let mut count: jsize = 0;
    // SAFETY: `handle` is valid per caller contract; `JNI_GetCreatedJavaVMs` has the standard
    // JNI 1.6 Invocation API C signature (`GetCreatedJavaVmsFn`), pointer-sized on bionic ELF;
    // `vm` and `count` are valid aligned out-pointers for 1 element.
    let rc = unsafe {
        let sym = dlsym(handle, c"JNI_GetCreatedJavaVMs".as_ptr());
        if sym.is_null() {
            return ptr::null_mut();
        }
        let get_vms: GetCreatedJavaVmsFn = transmute(sym);
        get_vms(&mut vm, 1, &mut count)
    };
    if rc == JNI_OK && count > 0 {
        vm
    } else {
        ptr::null_mut()
    }
}

/// Attempts to locate an already-running ART `JavaVM*` via `JNI_GetCreatedJavaVMs` without
/// loading new shared libraries (returns null in bare native test binaries).
pub(in super::super) fn discover_java_vm() -> *mut JavaVM {
    // SAFETY: `RTLD_DEFAULT` is a valid read-only pseudo-handle for `dlsym` on bionic.
    let direct = unsafe { query_vm_from_handle(RTLD_DEFAULT) };
    if !direct.is_null() {
        return direct;
    }
    // On Android 12+ (API 31+), `libnativehelper.so` exports `JNI_GetCreatedJavaVMs`.
    // SAFETY: `RTLD_NOLOAD` never loads a missing library; any non-null handle is closed by `DlHandle`.
    let raw = unsafe { dlopen(c"libnativehelper.so".as_ptr(), RTLD_NOLOAD | RTLD_NOW) };
    let Some(handle) = NonNull::new(raw).map(DlHandle) else {
        return ptr::null_mut();
    };
    // SAFETY: `handle.0` stays open until `handle` drops after `query_vm_from_handle` returns.
    unsafe { query_vm_from_handle(handle.0.as_ptr()) }
}
