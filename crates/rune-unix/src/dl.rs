//! Thin RAII wrapper over POSIX `dlopen(3)`, `dlsym(3)`, and `dlclose(3)`.

#![allow(unsafe_code)]

use core::ffi::{CStr, c_int, c_void};
use core::fmt;
use core::marker::PhantomData;
use core::mem::{ManuallyDrop, size_of, transmute_copy};
use core::ops::Deref;
use core::ptr::{self, NonNull};
use std::ffi::{CString, OsStr};
use std::io;
use std::os::unix::ffi::OsStrExt;

/// Owned dynamic-library handle closed via `dlclose(3)` on [`Drop`].
pub struct Library {
    handle: NonNull<c_void>,
}

// SAFETY: POSIX `dlopen` handles are process-global and safe to transfer across threads;
// `dlerror(3)` is only called on targets that guarantee thread-local `dlerror` storage.
unsafe impl Send for Library {}
// SAFETY: POSIX `dlopen` handles are safe to share across threads for concurrent `dlsym`;
// `dlerror(3)` is only called on targets that guarantee thread-local `dlerror` storage.
unsafe impl Sync for Library {}

impl Library {
    /// Opens a shared library by filesystem path or SONAME with `RTLD_LAZY | RTLD_LOCAL`.
    ///
    /// # Safety
    ///
    /// Opening a shared library runs its initialization routines (`.init_array` / constructors),
    /// and dropping the returned [`Library`] runs its termination routines (`.fini_array`). The
    /// caller must ensure initialization is sound and that no pointers, references, or callbacks
    /// originating from the library are used after it is dropped.
    #[inline]
    pub unsafe fn open(path: impl AsRef<OsStr>) -> io::Result<Self> {
        // SAFETY: forwarded to `open_with_flags_os` under the caller's safety contract.
        unsafe { Self::open_with_flags_os(path.as_ref(), libc::RTLD_LAZY | libc::RTLD_LOCAL) }
    }

    /// Opens a shared library by NUL-terminated path or SONAME with `RTLD_LAZY | RTLD_LOCAL`.
    ///
    /// # Safety
    ///
    /// Same safety requirements as [`Self::open`].
    #[inline]
    pub unsafe fn open_cstr(name: &CStr) -> io::Result<Self> {
        // SAFETY: forwarded to `open_cstr_with_flags` under the caller's safety contract.
        unsafe { Self::open_cstr_with_flags(name, libc::RTLD_LAZY | libc::RTLD_LOCAL) }
    }

    /// Opens a shared library by filesystem path or SONAME with explicit `RTLD_*` flags.
    ///
    /// # Safety
    ///
    /// Same safety requirements as [`Self::open`], and `flags` must be valid `RTLD_*` flags for
    /// the target platform.
    #[inline]
    pub unsafe fn open_with_flags(path: impl AsRef<OsStr>, flags: c_int) -> io::Result<Self> {
        // SAFETY: forwarded to `open_with_flags_os` under the caller's safety contract.
        unsafe { Self::open_with_flags_os(path.as_ref(), flags) }
    }

    /// Opens a shared library by NUL-terminated path or SONAME with explicit `RTLD_*` flags.
    ///
    /// # Safety
    ///
    /// Same safety requirements as [`Self::open`], and `flags` must be valid `RTLD_*` flags for
    /// the target platform.
    pub unsafe fn open_cstr_with_flags(name: &CStr, flags: c_int) -> io::Result<Self> {
        // SAFETY: `name` is a valid NUL-terminated C string and the caller guarantees library
        // initialization and `flags` are sound.
        let raw = unsafe { libc::dlopen(name.as_ptr(), flags) };
        match NonNull::new(raw) {
            Some(handle) => Ok(Self { handle }),
            None => Err(io::Error::other(last_dl_error_msg("dlopen failed"))),
        }
    }

    unsafe fn open_with_flags_os(path: &OsStr, flags: c_int) -> io::Result<Self> {
        let c_path = CString::new(path.as_bytes()).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "library path contains interior NUL",
            )
        })?;
        // SAFETY: `c_path` is NUL-terminated and the caller upholds `open_cstr_with_flags`.
        unsafe { Self::open_cstr_with_flags(&c_path, flags) }
    }

    /// Opens a handle to the already-loaded current executable image via `dlopen(NULL, RTLD_LAZY)`.
    pub fn open_self() -> io::Result<Self> {
        // SAFETY: `dlopen(NULL, RTLD_LAZY)` references the already-loaded global symbol table
        // without loading new code or running new initializers.
        let raw = unsafe { libc::dlopen(ptr::null(), libc::RTLD_LAZY) };
        match NonNull::new(raw) {
            Some(handle) => Ok(Self { handle }),
            None => Err(io::Error::other(last_dl_error_msg("dlopen(NULL) failed"))),
        }
    }

    /// Resolves `symbol` to a non-null raw address inside this library.
    ///
    /// Returns [`io::ErrorKind::NotFound`] if the symbol is absent or resolves to null.
    pub fn get_raw(&self, symbol: &CStr) -> io::Result<NonNull<c_void>> {
        clear_dl_error();
        // SAFETY: `self.handle` is a live `dlopen` handle and `symbol` is NUL-terminated.
        let raw = unsafe { libc::dlsym(self.handle.as_ptr(), symbol.as_ptr()) };
        match NonNull::new(raw) {
            Some(ptr) => Ok(ptr),
            None => Err(io::Error::new(
                io::ErrorKind::NotFound,
                last_dl_error_msg("symbol not found or null"),
            )),
        }
    }

    /// Resolves a typed symbol (typically an `unsafe extern "C" fn(...)` pointer) whose lifetime
    /// is tied to `&self` so it cannot outlive `dlclose(3)` while held as a [`Symbol`].
    ///
    /// # Safety
    ///
    /// `T` must be a pointer-sized type whose ABI, calling convention, and validity invariants
    /// match `symbol`. If the inner value is copied out of [`Symbol`], it must not be invoked or
    /// dereferenced after `self` is dropped.
    pub unsafe fn get<T: Copy>(&self, symbol: &CStr) -> io::Result<Symbol<'_, T>> {
        if size_of::<T>() != size_of::<*mut c_void>() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "symbol type must be pointer-sized",
            ));
        }
        let ptr = self.get_raw(symbol)?.as_ptr();
        // SAFETY: `size_of::<T>() == size_of::<*mut c_void>()`, `ptr` is non-null, and the caller
        // guarantees `T` matches the symbol's ABI and validity invariants.
        let value = unsafe { transmute_copy::<*mut c_void, T>(&ptr) };
        Ok(Symbol {
            value,
            _marker: PhantomData,
        })
    }

    /// Resolves a typed symbol from a NUL-terminated byte slice (for example `b"dlsym\0"`).
    ///
    /// # Safety
    ///
    /// Same safety requirements as [`Self::get`].
    pub unsafe fn get_bytes<T: Copy>(&self, symbol: &[u8]) -> io::Result<Symbol<'_, T>> {
        let c_name = CStr::from_bytes_with_nul(symbol).map_err(|_| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "symbol name must be NUL-terminated with no interior NULs",
            )
        })?;
        // SAFETY: `c_name` is validated NUL-terminated and caller upholds `Self::get`.
        unsafe { self.get(c_name) }
    }

    /// Leaks this [`Library`] for the rest of the process lifetime so `dlclose(3)` is never
    /// called, yielding a `&'static Library` suitable for process-lifetime `OnceLock` tables.
    #[inline]
    pub fn leak(self) -> &'static Self {
        Box::leak(Box::new(self))
    }

    /// Returns the underlying `dlopen` handle without transferring ownership.
    #[inline]
    pub const fn as_raw(&self) -> NonNull<c_void> {
        self.handle
    }

    /// Consumes this [`Library`] without calling `dlclose(3)` and returns its raw `dlopen` handle.
    #[inline]
    pub fn into_raw(self) -> NonNull<c_void> {
        let this = ManuallyDrop::new(self);
        this.handle
    }
}

impl fmt::Debug for Library {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Library")
            .field("handle", &self.handle)
            .finish()
    }
}

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: `self.handle` was returned by `libc::dlopen` and is closed exactly once here.
        let _ = unsafe { libc::dlclose(self.handle.as_ptr()) };
    }
}

/// Symbol resolved from a [`Library`], borrowing the library so it cannot outlive `dlclose(3)`.
#[derive(Clone, Copy)]
pub struct Symbol<'lib, T> {
    value: T,
    _marker: PhantomData<&'lib Library>,
}

impl<T> Deref for Symbol<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.value
    }
}

impl<T: fmt::Debug> fmt::Debug for Symbol<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("Symbol").field(&self.value).finish()
    }
}

#[inline]
fn clear_dl_error() {
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    ))]
    {
        // SAFETY: these targets guarantee thread-local `dlerror(3)` storage, so clearing any
        // stale error message prior to `dlsym(3)` cannot race with other threads.
        let _ = unsafe { libc::dlerror() };
    }
}

#[cold]
#[inline(never)]
fn last_dl_error_msg(fallback: &'static str) -> String {
    #[cfg(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
    ))]
    {
        // SAFETY: these targets guarantee thread-local `dlerror(3)` storage; the returned pointer
        // is either null or a NUL-terminated error string valid on this thread until the next
        // dynamic-linker call.
        let raw = unsafe { libc::dlerror() };
        if !raw.is_null() {
            // SAFETY: `raw` is non-null and NUL-terminated on this thread.
            return unsafe { CStr::from_ptr(raw.cast_const()) }
                .to_string_lossy()
                .into_owned();
        }
    }
    // On other Unix targets POSIX does not guarantee thread-safe `dlerror(3)`; return the static
    // fallback message instead of risking a concurrent data race.
    fallback.to_owned()
}
