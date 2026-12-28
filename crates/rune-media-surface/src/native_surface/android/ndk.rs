//! Dynamic NDK `libandroid.so` symbol loading and RAII `OwnedAhb` reference counting for Android
//! `AHardwareBuffer` (API 26+).
//!
//! Symbols are resolved lazily via `dlsym` rather than linked directly so shared libraries built
//! against older NDK API levels never carry hard undefined references to `AHardwareBuffer_*`.

#![allow(unsafe_code)]

use super::abi::{AHardwareBufferDesc, AhbCacheKey};
use std::ffi::{CStr, c_void};
use std::ptr::NonNull;
use std::sync::OnceLock;

type AcquireFn = unsafe extern "C" fn(*mut c_void);
type ReleaseFn = unsafe extern "C" fn(*mut c_void);
type DescribeFn = unsafe extern "C" fn(*const c_void, *mut AHardwareBufferDesc);
type GetIdFn = unsafe extern "C" fn(*const c_void, *mut u64) -> i32;

#[derive(Clone, Copy)]
struct AhbFns {
    acquire: AcquireFn,
    release: ReleaseFn,
    describe: DescribeFn,
    get_id: Option<GetIdFn>,
}

static AHB_FNS: OnceLock<Option<AhbFns>> = OnceLock::new();

unsafe fn resolve_symbol(handle: *mut c_void, name: &CStr) -> *mut c_void {
    // SAFETY: `handle` is either `RTLD_DEFAULT` or a live handle returned by `dlopen`, and `name`
    // is a NUL-terminated C string.
    unsafe { libc::dlsym(handle, name.as_ptr()) }
}

fn load_ahb_fns() -> Option<AhbFns> {
    *AHB_FNS.get_or_init(|| {
        let mut handle = libc::RTLD_DEFAULT;
        // SAFETY: probes the default symbol table first (libandroid.so is already loaded in most
        // Android processes), falling back to opening `libandroid.so` with `RTLD_NOW | RTLD_LOCAL`.
        let mut acquire = unsafe { resolve_symbol(handle, c"AHardwareBuffer_acquire") };
        if acquire.is_null() {
            // SAFETY: `"libandroid.so"` is a static NUL-terminated string; the returned handle is
            // intentionally kept resident for the lifetime of the process so function pointers
            // cached in `AHB_FNS` remain valid.
            handle = unsafe {
                libc::dlopen(c"libandroid.so".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL)
            };
            if handle.is_null() {
                return None;
            }
            // SAFETY: `handle` is a live `dlopen` handle.
            acquire = unsafe { resolve_symbol(handle, c"AHardwareBuffer_acquire") };
        }
        // SAFETY: `handle` is either `RTLD_DEFAULT` or the live `libandroid.so` handle.
        let release = unsafe { resolve_symbol(handle, c"AHardwareBuffer_release") };
        // SAFETY: `handle` is either `RTLD_DEFAULT` or the live `libandroid.so` handle.
        let describe = unsafe { resolve_symbol(handle, c"AHardwareBuffer_describe") };
        if acquire.is_null() || release.is_null() || describe.is_null() {
            return None;
        }
        // Optional API 31+ unique gralloc buffer ID (null on API 26–30).
        // SAFETY: `handle` is either `RTLD_DEFAULT` or the live `libandroid.so` handle.
        let get_id_sym = unsafe { resolve_symbol(handle, c"AHardwareBuffer_getId") };
        let get_id = (!get_id_sym.is_null()).then(|| {
            // SAFETY: `AHardwareBuffer_getId` matches
            // `int (*)(const AHardwareBuffer*, uint64_t*)` (NDK API 31+).
            unsafe { std::mem::transmute::<*mut c_void, GetIdFn>(get_id_sym) }
        });
        Some(AhbFns {
            // SAFETY: `AHardwareBuffer_acquire` matches `void (*)(AHardwareBuffer*)` (NDK API 26+).
            acquire: unsafe { std::mem::transmute::<*mut c_void, AcquireFn>(acquire) },
            // SAFETY: `AHardwareBuffer_release` matches `void (*)(AHardwareBuffer*)` (NDK API 26+).
            release: unsafe { std::mem::transmute::<*mut c_void, ReleaseFn>(release) },
            // SAFETY: `AHardwareBuffer_describe` matches
            // `void (*)(const AHardwareBuffer*, AHardwareBuffer_Desc*)` (NDK API 26+).
            describe: unsafe { std::mem::transmute::<*mut c_void, DescribeFn>(describe) },
            get_id,
        })
    })
}

/// True when `libandroid.so` exports the API 26+ `AHardwareBuffer` functions in this process.
pub(super) fn is_available() -> bool {
    load_ahb_fns().is_some()
}

/// RAII owned reference to an Android `AHardwareBuffer`. Always calls `AHardwareBuffer_release`
/// on `Drop`.
pub(in crate::native_surface) struct OwnedAhb {
    ptr: NonNull<c_void>,
    buffer_id: Option<u64>,
    release: ReleaseFn,
}

// SAFETY: Android NDK guarantees `AHardwareBuffer_acquire`, `AHardwareBuffer_release`, and
// `AHardwareBuffer_describe` are thread-safe reference-counted operations.
unsafe impl Send for OwnedAhb {}
// SAFETY: Sharing `&OwnedAhb` only allows reading its pointer and querying immutable metadata.
unsafe impl Sync for OwnedAhb {}

impl std::fmt::Debug for OwnedAhb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnedAhb").field("ptr", &self.ptr).finish()
    }
}

impl Drop for OwnedAhb {
    fn drop(&mut self) {
        // SAFETY: `self.ptr` owns one `AHardwareBuffer` reference acquired via
        // `AHardwareBuffer_acquire` or transferred to `from_raw_owned`; releasing it once on drop
        // balances that reference cleanly.
        unsafe { (self.release)(self.ptr.as_ptr()) };
    }
}

impl OwnedAhb {
    /// Retains a borrowed `AHardwareBuffer*` via `AHardwareBuffer_acquire` and queries its
    /// `AHardwareBuffer_Desc`.
    ///
    /// # Safety
    /// When non-null, `raw` must be a live `AHardwareBuffer*` valid for `AHardwareBuffer_acquire`
    /// and `AHardwareBuffer_describe`.
    pub(super) unsafe fn from_raw_retain(raw: *mut c_void) -> Result<(Self, AHardwareBufferDesc), String> {
        let Some(ptr) = NonNull::new(raw) else {
            return Err("null AHardwareBuffer".into());
        };
        let fns = load_ahb_fns()
            .ok_or_else(|| "AHardwareBuffer requires Android API 26+ (libandroid.so)".to_string())?;
        // SAFETY: caller guarantees `ptr` is a live `AHardwareBuffer*`; acquiring adds +1 refcount.
        unsafe { (fns.acquire)(ptr.as_ptr()) };
        let buffer_id = query_buffer_id(fns, ptr);
        let owned = Self { ptr, buffer_id, release: fns.release };
        let mut desc = AHardwareBufferDesc::default();
        // SAFETY: `owned` holds a live reference and `desc` is a valid writable `AHardwareBuffer_Desc`.
        unsafe { (fns.describe)(owned.ptr.as_ptr(), &mut desc) };
        Ok((owned, desc))
    }

    /// Takes ownership of an already-acquired `AHardwareBuffer*` (without calling
    /// `AHardwareBuffer_acquire`) and queries its `AHardwareBuffer_Desc`.
    ///
    /// # Safety
    /// When non-null, `raw` must be a live `AHardwareBuffer*` with an owned +1 reference
    /// transferred to Rune; the caller must not release `raw` after this call returns `Ok`.
    pub(super) unsafe fn from_raw_owned(raw: *mut c_void) -> Result<(Self, AHardwareBufferDesc), String> {
        let Some(ptr) = NonNull::new(raw) else {
            return Err("null AHardwareBuffer".into());
        };
        let fns = load_ahb_fns()
            .ok_or_else(|| "AHardwareBuffer requires Android API 26+ (libandroid.so)".to_string())?;
        // Wrap immediately so `AHardwareBuffer_release` runs even if anything below fails.
        let mut owned = Self { ptr, buffer_id: None, release: fns.release };
        owned.buffer_id = query_buffer_id(fns, owned.ptr);
        let mut desc = AHardwareBufferDesc::default();
        // SAFETY: `owned` holds a live reference and `desc` is a valid writable `AHardwareBuffer_Desc`.
        unsafe { (fns.describe)(owned.ptr.as_ptr(), &mut desc) };
        Ok((owned, desc))
    }

    pub(super) fn as_ptr(&self) -> *mut c_void {
        self.ptr.as_ptr()
    }

    pub(super) fn cache_key(&self, desc: AHardwareBufferDesc) -> AhbCacheKey {
        AhbCacheKey {
            buffer_id: self.buffer_id,
            raw_ptr: self.ptr.as_ptr().addr(),
            width: desc.width,
            height: desc.height,
            stride: desc.stride,
            ahb_format: desc.format,
            usage: desc.usage,
        }
    }
}

fn query_buffer_id(fns: AhbFns, ptr: NonNull<c_void>) -> Option<u64> {
    let get_id = fns.get_id?;
    let mut id = 0u64;
    // SAFETY: `ptr` holds a live AHB reference and `id` is a valid writable `u64`.
    (unsafe { get_id(ptr.as_ptr(), &mut id) } == 0).then_some(id)
}