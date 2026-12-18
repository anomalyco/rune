//! Isolated OS cryptographic entropy backend.
//!
//! This is the sole module in `rune-rand` permitted to contain `unsafe` code.

#![allow(unsafe_code)]

use crate::error::EntropyError;

/// Fills `dest` with cryptographically secure random bytes from the operating system.
///
/// - **Linux (`gnu`, `musl`, `ohos`), DragonFly BSD (5.7+), illumos (since Dec 2018
///   `getrandom(2)`), and Android (API 26+):** calls `libc::getrandom` (with `flags = 0`) on
///   Linux, DragonFly BSD, and illumos, and `libc::syscall(libc::SYS_getrandom, ...)` on
///   Android (so API 26+ links without Bionic's API 28 wrapper) in a loop, retrying on `EINTR`,
///   advancing past partial reads, mapping `ENOSYS` to [`EntropyError::Unsupported`], returning
///   other `errno` values as [`EntropyError::Os`], and rejecting zero-byte or out-of-range
///   counts with [`EntropyError::Unavailable`].
/// - **Apple (macOS, iOS, tvOS, watchOS, visionOS), FreeBSD, OpenBSD, and NetBSD:** calls
///   `libc::getentropy` in chunks of at most 256 bytes.
/// - **Windows:** calls `ProcessPrng` from `bcryptprimitives.dll` (`raw-dylib`, `+verbatim`) in
///   chunks of at most `u32::MAX` bytes.
/// - **`wasm32`:** calls the host callback installed via `set_wasm_entropy_hook`, or returns
///   [`EntropyError::Unsupported`] when no hook is installed.
/// - **Other targets:** returns [`EntropyError::Unsupported`].
pub fn fill_os_random(dest: &mut [u8]) -> Result<(), EntropyError> {
    fill_os_random_inner(dest)
}

/// Returns a single `u32` drawn from OS cryptographic entropy.
pub fn os_u32() -> Result<u32, EntropyError> {
    let mut bytes = [0u8; 4];
    fill_os_random(&mut bytes)?;
    Ok(u32::from_le_bytes(bytes))
}

/// Returns a single `u64` drawn from OS cryptographic entropy.
pub fn os_u64() -> Result<u64, EntropyError> {
    let mut bytes = [0u8; 8];
    fill_os_random(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

#[cfg(any(
    all(
        target_os = "linux",
        any(target_env = "gnu", target_env = "musl", target_env = "ohos")
    ),
    target_os = "dragonfly",
    target_os = "illumos",
))]
fn raw_getrandom(buf: &mut [u8]) -> isize {
    // SAFETY: `buf` is a valid, exclusively borrowed writable byte slice with `buf.len() > 0`.
    // With `flags = 0`, `getrandom` writes at most `buf.len()` bytes into `buf` and returns
    // the count written or `-1` on error.
    unsafe { libc::getrandom(buf.as_mut_ptr().cast::<libc::c_void>(), buf.len(), 0) }
}

#[cfg(target_os = "android")]
fn raw_getrandom(buf: &mut [u8]) -> isize {
    let flags: libc::c_ulong = 0;
    // SAFETY: Bionic only exports the `getrandom` wrapper starting at API 28, while
    // `SYS_getrandom` is part of the Linux kernel ABI on API 26+. `buf` is a valid,
    // exclusively borrowed writable byte slice with `buf.len() > 0`, `flags` is zero-extended
    // to the full register width, and the kernel writes at most `buf.len()` bytes.
    let n: libc::c_long = unsafe {
        libc::syscall(
            libc::SYS_getrandom,
            buf.as_mut_ptr().cast::<libc::c_void>(),
            buf.len(),
            flags,
        )
    };
    n as isize
}

#[cfg(any(
    all(
        target_os = "linux",
        any(target_env = "gnu", target_env = "musl", target_env = "ohos")
    ),
    target_os = "android",
    target_os = "dragonfly",
    target_os = "illumos",
    test,
))]
fn fill_with_getrandom<F, E>(
    dest: &mut [u8],
    eintr: i32,
    enosys: i32,
    mut read_chunk: F,
    mut read_errno: E,
) -> Result<(), EntropyError>
where
    F: FnMut(&mut [u8]) -> isize,
    E: FnMut() -> i32,
{
    let mut remaining = dest;
    while !remaining.is_empty() {
        let n = read_chunk(remaining);
        if n == -1 {
            let code = read_errno();
            if code == eintr {
                continue;
            }
            if code == enosys {
                return Err(EntropyError::Unsupported);
            }
            return Err(EntropyError::Os(code));
        }
        let Ok(written) = usize::try_from(n) else {
            return Err(EntropyError::Unavailable);
        };
        if written == 0 || written > remaining.len() {
            return Err(EntropyError::Unavailable);
        }
        let (_, rest) = remaining.split_at_mut(written);
        remaining = rest;
    }
    Ok(())
}

#[cfg(any(
    all(
        target_os = "linux",
        any(target_env = "gnu", target_env = "musl", target_env = "ohos")
    ),
    target_os = "android",
    target_os = "dragonfly",
    target_os = "illumos",
))]
fn fill_os_random_inner(dest: &mut [u8]) -> Result<(), EntropyError> {
    fill_with_getrandom(dest, libc::EINTR, libc::ENOSYS, raw_getrandom, last_errno)
}

#[cfg(any(
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
))]
fn fill_os_random_inner(dest: &mut [u8]) -> Result<(), EntropyError> {
    const MAX_GETENTROPY_CHUNK: usize = 256;

    for chunk in dest.chunks_mut(MAX_GETENTROPY_CHUNK) {
        // SAFETY: `chunk` is a valid, exclusively borrowed writable byte slice of length
        // `1..=256`, satisfying the POSIX `getentropy` maximum length constraint.
        let rc = unsafe {
            libc::getentropy(chunk.as_mut_ptr().cast::<libc::c_void>(), chunk.len())
        };
        if rc != 0 {
            let code = last_errno();
            if code == libc::ENOSYS {
                return Err(EntropyError::Unsupported);
            }
            return Err(EntropyError::Os(code));
        }
    }
    Ok(())
}

#[cfg(any(
    all(
        target_os = "linux",
        any(target_env = "gnu", target_env = "musl", target_env = "ohos")
    ),
    target_os = "dragonfly",
))]
fn last_errno() -> i32 {
    // SAFETY: `__errno_location` returns the calling thread's `errno` slot pointer.
    let ptr = unsafe { libc::__errno_location() };
    if ptr.is_null() {
        0
    } else {
        // SAFETY: `ptr` is non-null and points to the calling thread's `errno` slot.
        unsafe { *ptr }
    }
}

#[cfg(target_os = "illumos")]
fn last_errno() -> i32 {
    // SAFETY: `___errno` returns the calling thread's `errno` slot pointer.
    let ptr = unsafe { libc::___errno() };
    if ptr.is_null() {
        0
    } else {
        // SAFETY: `ptr` is non-null and points to the calling thread's `errno` slot.
        unsafe { *ptr }
    }
}

#[cfg(any(target_vendor = "apple", target_os = "freebsd"))]
fn last_errno() -> i32 {
    // SAFETY: `__error` returns the calling thread's `errno` slot pointer.
    let ptr = unsafe { libc::__error() };
    if ptr.is_null() {
        0
    } else {
        // SAFETY: `ptr` is non-null and points to the calling thread's `errno` slot.
        unsafe { *ptr }
    }
}

#[cfg(any(target_os = "android", target_os = "openbsd", target_os = "netbsd"))]
fn last_errno() -> i32 {
    // SAFETY: `__errno` returns the calling thread's `errno` slot pointer.
    let ptr = unsafe { libc::__errno() };
    if ptr.is_null() {
        0
    } else {
        // SAFETY: `ptr` is non-null and points to the calling thread's `errno` slot.
        unsafe { *ptr }
    }
}

#[cfg(windows)]
mod win32 {
    use crate::error::EntropyError;

    const MAX_WIN32_CHUNK: usize = u32::MAX as usize;

    // SAFETY: `ProcessPrng` is exported by `bcryptprimitives.dll` (Windows 10+) with C
    // signature `BOOL ProcessPrng(PBYTE pbData, SIZE_T cbData)` using the platform `system`
    // ABI (exported undecorated on 32-bit x86).
    #[cfg_attr(
        target_arch = "x86",
        link(
            name = "bcryptprimitives.dll",
            kind = "raw-dylib",
            modifiers = "+verbatim",
            import_name_type = "undecorated"
        )
    )]
    #[cfg_attr(
        not(target_arch = "x86"),
        link(name = "bcryptprimitives.dll", kind = "raw-dylib", modifiers = "+verbatim")
    )]
    unsafe extern "system" {
        fn ProcessPrng(pb_data: *mut u8, cb_data: usize) -> i32;
    }

    pub(super) fn fill(dest: &mut [u8]) -> Result<(), EntropyError> {
        for chunk in dest.chunks_mut(MAX_WIN32_CHUNK) {
            // SAFETY: `chunk` is a valid, exclusively borrowed writable byte slice of length
            // `1..=u32::MAX`; `ProcessPrng` writes `cb_data` bytes into `pb_data`.
            let ok = unsafe { ProcessPrng(chunk.as_mut_ptr(), chunk.len()) };
            if ok == 0 {
                return Err(EntropyError::Os(0));
            }
        }
        Ok(())
    }
}

#[cfg(windows)]
fn fill_os_random_inner(dest: &mut [u8]) -> Result<(), EntropyError> {
    win32::fill(dest)
}

#[cfg(target_arch = "wasm32")]
mod wasm {
    use core::ptr;
    use core::sync::atomic::{AtomicPtr, Ordering};

    use crate::error::EntropyError;

    /// Callback installed by a `wasm32` host (for example bridging `crypto.getRandomValues`)
    /// to supply cryptographically secure random bytes.
    pub type WasmEntropyHook = fn(&mut [u8]) -> Result<(), EntropyError>;

    static HOOK: AtomicPtr<()> = AtomicPtr::new(ptr::null_mut());

    /// Installs or clears the `wasm32` entropy callback invoked by [`crate::fill_os_random`].
    ///
    /// Pass `Some(hook)` during host initialization and `None` to restore the default
    /// [`EntropyError::Unsupported`] behavior.
    pub fn set_wasm_entropy_hook(hook: Option<WasmEntropyHook>) {
        let raw = match hook {
            Some(f) => f as *mut (),
            None => ptr::null_mut(),
        };
        HOOK.store(raw, Ordering::Release);
    }

    pub(super) fn fill(dest: &mut [u8]) -> Result<(), EntropyError> {
        let raw = HOOK.load(Ordering::Acquire);
        if raw.is_null() {
            return Err(EntropyError::Unsupported);
        }
        if dest.is_empty() {
            return Ok(());
        }
        // SAFETY: `HOOK` is only written by `set_wasm_entropy_hook` with either a null pointer
        // or a valid `WasmEntropyHook` function pointer cast to `*mut ()`. `raw` was checked
        // non-null above, and on `wasm32` both types are 4-byte thin pointers.
        let hook = unsafe { core::mem::transmute::<*mut (), WasmEntropyHook>(raw) };
        hook(dest)
    }
}

#[cfg(target_arch = "wasm32")]
pub use wasm::WasmEntropyHook;
#[cfg(target_arch = "wasm32")]
pub use wasm::set_wasm_entropy_hook;

#[cfg(target_arch = "wasm32")]
fn fill_os_random_inner(dest: &mut [u8]) -> Result<(), EntropyError> {
    wasm::fill(dest)
}

#[cfg(not(any(
    all(
        target_os = "linux",
        any(target_env = "gnu", target_env = "musl", target_env = "ohos")
    ),
    target_os = "android",
    target_os = "dragonfly",
    target_os = "illumos",
    target_vendor = "apple",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    windows,
    target_arch = "wasm32",
)))]
fn fill_os_random_inner(_dest: &mut [u8]) -> Result<(), EntropyError> {
    Err(EntropyError::Unsupported)
}

#[cfg(test)]
#[forbid(unsafe_code)]
#[path = "os_tests.rs"]
mod tests;
