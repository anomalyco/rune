//! Minimal runtime dynamic-library loader (`dlopen` on Unix, `LoadLibraryExW` on Windows) for
//! optional AVIF decoder shared libraries (`libdav1d` / `libheif`) and Windows system DLLs.
#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};

/// Owning handle to a dynamically loaded shared library (`dlopen` / `LoadLibraryExW`).
pub(super) struct DynLib {
    handle: *mut c_void,
}

// SAFETY: `DynLib` owns an OS dynamic-library handle; ownership can move across threads and the
// handle is closed only on `Drop` when no borrows or resolved function pointers remain reachable.
unsafe impl Send for DynLib {}
// SAFETY: Resolved C symbols are immutable plain function pointers while `self` stays alive.
unsafe impl Sync for DynLib {}

impl Drop for DynLib {
    fn drop(&mut self) {
        if self.handle.is_null() {
            return;
        }
        // SAFETY: `self.handle` is a live non-null handle opened by `DynLib::open*` and closed once.
        unsafe { close_library(self.handle) };
        self.handle = std::ptr::null_mut();
    }
}

impl DynLib {
    /// Opens a shared library using the platform's default runtime search order (`RTLD_LAZY |
    /// RTLD_LOCAL` on Unix; `LOAD_LIBRARY_SEARCH_DEFAULT_DIRS` on Windows, excluding the current
    /// working directory).
    pub(super) fn open(name: &CStr) -> Result<Self, String> {
        #[cfg(unix)]
        {
            open_unix(name)
        }
        #[cfg(windows)]
        {
            open_windows(
                name,
                rune_win32::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
            )
        }
    }

    /// Opens a Windows system DLL strictly from `System32` (`LOAD_LIBRARY_SEARCH_SYSTEM32`).
    #[cfg(windows)]
    pub(super) fn open_system(name: &CStr) -> Result<Self, String> {
        open_windows(
            name,
            rune_win32::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    }

    /// Resolves an optional symbol from this library, returning `None` if absent.
    ///
    /// # Safety
    /// `F` must be a `Copy` function pointer type matching `symbol`'s exact C ABI signature, and
    /// any returned function pointer must not outlive `self`.
    pub(super) unsafe fn sym_opt<F: Copy>(&self, symbol: &CStr) -> Option<F> {
        #[cfg(unix)]
        {
            debug_assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*mut c_void>());
            // SAFETY: `self.handle` is a live `dlopen` handle and `symbol` is NUL-terminated.
            let ptr = unsafe { libc::dlsym(self.handle, symbol.as_ptr()) };
            if ptr.is_null() {
                return None;
            }
            // SAFETY: Caller guarantees `F` matches `symbol`'s exact C ABI and `ptr` is non-null.
            Some(unsafe { std::mem::transmute_copy::<*mut c_void, F>(&ptr) })
        }
        #[cfg(windows)]
        {
            type RawProc = unsafe extern "system" fn() -> isize;
            debug_assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<RawProc>());
            // SAFETY: `self.handle` is a live `HMODULE` and `symbol` is a NUL-terminated name.
            let proc = unsafe {
                rune_win32::Win32::System::LibraryLoader::GetProcAddress(
                    self.handle,
                    symbol.as_ptr().cast::<u8>(),
                )
            }?;
            // SAFETY: Caller guarantees `F` matches `symbol`'s exact ABI and `proc` is non-null.
            Some(unsafe { std::mem::transmute_copy::<RawProc, F>(&proc) })
        }
    }

    /// Resolves a required symbol from this library, returning an error naming the symbol if absent.
    ///
    /// # Safety
    /// Same preconditions as [`Self::sym_opt`].
    pub(super) unsafe fn sym_req<F: Copy>(&self, symbol: &CStr) -> Result<F, String> {
        // SAFETY: Caller upholds the `sym_opt` preconditions.
        unsafe { self.sym_opt(symbol) }
            .ok_or_else(|| format!("missing symbol `{}`", symbol.to_string_lossy()))
    }
}

#[cfg(unix)]
fn open_unix(soname: &CStr) -> Result<DynLib, String> {
    // SAFETY: `soname` is NUL-terminated; `RTLD_LAZY | RTLD_LOCAL` loads privately and returns
    // NULL cleanly if the library is absent.
    let handle = unsafe { libc::dlopen(soname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return Err(format!("{}: {}", soname.to_string_lossy(), last_dlerror()));
    }
    Ok(DynLib { handle })
}

#[cfg(unix)]
unsafe fn close_library(handle: *mut c_void) {
    // SAFETY: Caller guarantees `handle` is a live `dlopen` handle with no active symbols in use.
    unsafe {
        libc::dlclose(handle);
    }
}

#[cfg(unix)]
fn last_dlerror() -> String {
    // SAFETY: `libc::dlerror` returns NULL or a thread-local NUL-terminated error string.
    let err = unsafe { libc::dlerror() };
    if err.is_null() {
        "library not found".into()
    } else {
        // SAFETY: `err` is non-null and NUL-terminated per POSIX `dlerror`.
        unsafe { CStr::from_ptr(err) }
            .to_string_lossy()
            .into_owned()
    }
}

#[cfg(windows)]
fn open_windows(dll: &CStr, flags: u32) -> Result<DynLib, String> {
    let name = dll.to_string_lossy();
    let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is a NUL-terminated UTF-16 DLL name; `LoadLibraryExW` returns NULL if absent.
    let handle = unsafe {
        rune_win32::Win32::System::LibraryLoader::LoadLibraryExW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            flags,
        )
    };
    if handle.is_null() {
        return Err(format!("{name}: library not found"));
    }
    Ok(DynLib { handle })
}

#[cfg(windows)]
unsafe fn close_library(handle: *mut c_void) {
    // SAFETY: Caller guarantees `handle` is a live `HMODULE` with no active symbols in use.
    unsafe {
        rune_win32::Win32::Foundation::FreeLibrary(handle);
    }
}
