//! Runtime-loaded (`dlopen` / `LoadLibraryW`) C ABI bindings for system `libheif` 1.x.
//!
//! No `libheif-dev` headers or static import libraries are required at compile time. When the
//! system library is absent at runtime, [`load`] returns [`HeifError::CodecUnavailable`].
#![allow(unsafe_code)]
#![cfg_attr(not(feature = "heif"), allow(dead_code))]

use std::ffi::{CStr, c_char, c_int, c_void};
use std::marker::{PhantomData, PhantomPinned};
use std::ops::Deref;
use std::ptr;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, RwLock, RwLockReadGuard, TryLockError};

use super::HeifError;

/// `heif_error_Ok`.
pub(crate) const HEIF_ERROR_OK: c_int = 0;
/// `heif_error_Invalid_input`.
pub(super) const HEIF_ERROR_INVALID_INPUT: c_int = 2;
/// `heif_error_Unsupported_filetype`.
pub(super) const HEIF_ERROR_UNSUPPORTED_FILETYPE: c_int = 3;
/// `heif_error_Memory_allocation_error`.
pub(super) const HEIF_ERROR_MEMORY_ALLOCATION_ERROR: c_int = 6;
/// `heif_suberror_Security_limit_exceeded`.
pub(super) const HEIF_SUBERROR_SECURITY_LIMIT_EXCEEDED: c_int = 1000;

/// `heif_compression_HEVC`.
pub(super) const HEIF_COMPRESSION_HEVC: c_int = 1;
/// `heif_compression_AV1`.
#[cfg_attr(not(all(feature = "avif", not(any(target_vendor = "apple", target_arch = "arm")))), allow(dead_code))]
pub(crate) const HEIF_COMPRESSION_AV1: c_int = 4;

/// `heif_colorspace_RGB`.
pub(crate) const HEIF_COLORSPACE_RGB: c_int = 1;
/// `heif_chroma_interleaved_RGB`.
pub(crate) const HEIF_CHROMA_INTERLEAVED_RGB: c_int = 10;
/// `heif_chroma_interleaved_RGBA`.
pub(crate) const HEIF_CHROMA_INTERLEAVED_RGBA: c_int = 11;
/// `heif_channel_interleaved`.
pub(crate) const HEIF_CHANNEL_INTERLEAVED: c_int = 10;

/// `heif_color_profile_type_nclx` (`'nclx'`).
pub(super) const HEIF_COLOR_PROFILE_TYPE_NCLX: u32 = u32::from_be_bytes(*b"nclx");
/// `heif_color_profile_type_rICC` (`'rICC'`).
pub(super) const HEIF_COLOR_PROFILE_TYPE_RICC: u32 = u32::from_be_bytes(*b"rICC");
/// `heif_color_profile_type_prof` (`'prof'`).
pub(super) const HEIF_COLOR_PROFILE_TYPE_PROF: u32 = u32::from_be_bytes(*b"prof");

/// Opaque C `struct heif_context`.
#[repr(C)]
pub(crate) struct HeifContext {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// Opaque C `struct heif_image_handle`.
#[repr(C)]
pub(crate) struct HeifImageHandle {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// Opaque C `struct heif_image`.
#[repr(C)]
pub(crate) struct HeifImage {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// Prefix of C `struct heif_decoding_options` (`libheif/heif.h` 1.x; always allocated via
/// `heif_decoding_options_alloc`).
#[repr(C)]
#[allow(dead_code)]
pub(crate) struct HeifDecodingOptions {
    pub(crate) version: u8,
    pub(crate) ignore_transformations: u8,
}

/// C `struct heif_error` returned by value from `libheif` APIs.
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct RawHeifError {
    pub(crate) code: c_int,
    pub(crate) subcode: c_int,
    pub(crate) message: *const c_char,
}

/// C `struct heif_color_profile_nclx` layout (libheif >= 1.4).
///
/// Only the prefix fields (`color_primaries`, `transfer_characteristics`) present in both v0 and
/// v1 structs are read via raw pointer projection.
#[repr(C)]
#[allow(dead_code)]
pub(super) struct HeifColorProfileNclx {
    pub(super) version: u8,
    pub(super) color_primaries: c_int,
    pub(super) transfer_characteristics: c_int,
    pub(super) matrix_coefficients: c_int,
    pub(super) full_range_flag: u8,
    pub(super) color_primary_red_x: f32,
    pub(super) color_primary_red_y: f32,
    pub(super) color_primary_green_x: f32,
    pub(super) color_primary_green_y: f32,
    pub(super) color_primary_blue_x: f32,
    pub(super) color_primary_blue_y: f32,
    pub(super) color_primary_white_x: f32,
    pub(super) color_primary_white_y: f32,
}

type HeifInitFn = unsafe extern "C" fn(*mut c_void) -> RawHeifError;
type HeifDeinitFn = unsafe extern "C" fn();
type HaveDecoderForFormatFn = unsafe extern "C" fn(c_int) -> c_int;
type ContextAllocFn = unsafe extern "C" fn() -> *mut HeifContext;
type ContextFreeFn = unsafe extern "C" fn(*mut HeifContext);
type ContextReadFromMemoryFn =
    unsafe extern "C" fn(*mut HeifContext, *const c_void, usize, *const c_void) -> RawHeifError;
type ContextSetMaxDecodingThreadsFn = unsafe extern "C" fn(*mut HeifContext, c_int);
type ContextSetMaxImageSizeLimitFn = unsafe extern "C" fn(*mut HeifContext, c_int);
type ContextGetPrimaryImageHandleFn =
    unsafe extern "C" fn(*mut HeifContext, *mut *mut HeifImageHandle) -> RawHeifError;
type ImageHandleReleaseFn = unsafe extern "C" fn(*const HeifImageHandle);
type ImageHandleIntFn = unsafe extern "C" fn(*const HeifImageHandle) -> c_int;
type ImageHandleColorProfileTypeFn = unsafe extern "C" fn(*const HeifImageHandle) -> u32;
type ImageHandleRawColorProfileSizeFn = unsafe extern "C" fn(*const HeifImageHandle) -> usize;
type ImageHandleRawColorProfileFn =
    unsafe extern "C" fn(*const HeifImageHandle, *mut c_void) -> RawHeifError;
type ImageHandleNclxColorProfileFn =
    unsafe extern "C" fn(*const HeifImageHandle, *mut *mut HeifColorProfileNclx) -> RawHeifError;
type NclxColorProfileFreeFn = unsafe extern "C" fn(*mut HeifColorProfileNclx);
type DecodingOptionsAllocFn = unsafe extern "C" fn() -> *mut HeifDecodingOptions;
type DecodingOptionsFreeFn = unsafe extern "C" fn(*mut HeifDecodingOptions);
type DecodeImageFn = unsafe extern "C" fn(
    *const HeifImageHandle,
    *mut *mut HeifImage,
    c_int,
    c_int,
    *const c_void,
) -> RawHeifError;
type ImageReleaseFn = unsafe extern "C" fn(*const HeifImage);
type ImageChannelIntFn = unsafe extern "C" fn(*const HeifImage, c_int) -> c_int;
type ImageGetPlaneReadonlyFn =
    unsafe extern "C" fn(*const HeifImage, c_int, *mut c_int) -> *const u8;

/// Resolved `libheif` 1.x function table backed by a releasable dynamic library handle.
pub(crate) struct LibHeif {
    handle: *mut c_void,
    initialized: bool,
    #[allow(dead_code)]
    checked_formats: u32,
    deinit: Option<HeifDeinitFn>,
    pub(crate) have_decoder_for_format: HaveDecoderForFormatFn,
    pub(crate) context_alloc: ContextAllocFn,
    pub(crate) context_free: ContextFreeFn,
    pub(crate) context_read_without_copy: Option<ContextReadFromMemoryFn>,
    pub(crate) context_read_copy: Option<ContextReadFromMemoryFn>,
    pub(crate) context_set_max_decoding_threads: Option<ContextSetMaxDecodingThreadsFn>,
    pub(crate) context_set_max_image_size_limit: Option<ContextSetMaxImageSizeLimitFn>,
    pub(crate) context_get_primary_image_handle: ContextGetPrimaryImageHandleFn,
    pub(crate) image_handle_release: ImageHandleReleaseFn,
    pub(crate) image_handle_get_width: ImageHandleIntFn,
    pub(crate) image_handle_get_height: ImageHandleIntFn,
    pub(crate) image_handle_get_ispe_width: Option<ImageHandleIntFn>,
    pub(crate) image_handle_get_ispe_height: Option<ImageHandleIntFn>,
    pub(crate) image_handle_has_alpha_channel: ImageHandleIntFn,
    pub(crate) image_handle_is_premultiplied_alpha: Option<ImageHandleIntFn>,
    pub(super) image_handle_get_color_profile_type: Option<ImageHandleColorProfileTypeFn>,
    pub(super) image_handle_get_raw_color_profile_size: Option<ImageHandleRawColorProfileSizeFn>,
    pub(super) image_handle_get_raw_color_profile: Option<ImageHandleRawColorProfileFn>,
    pub(super) image_handle_get_nclx_color_profile: Option<ImageHandleNclxColorProfileFn>,
    pub(super) nclx_color_profile_free: Option<NclxColorProfileFreeFn>,
    #[cfg_attr(not(all(feature = "avif", not(any(target_vendor = "apple", target_arch = "arm")))), allow(dead_code))]
    pub(crate) decoding_options_alloc: Option<DecodingOptionsAllocFn>,
    #[cfg_attr(not(all(feature = "avif", not(any(target_vendor = "apple", target_arch = "arm")))), allow(dead_code))]
    pub(crate) decoding_options_free: Option<DecodingOptionsFreeFn>,
    pub(crate) decode_image: DecodeImageFn,
    pub(crate) image_release: ImageReleaseFn,
    pub(crate) image_get_width: ImageChannelIntFn,
    pub(crate) image_get_height: ImageChannelIntFn,
    pub(crate) image_get_plane_readonly: ImageGetPlaneReadonlyFn,
}

impl LibHeif {
    /// Whether [`release`] can unload this handle without leaving `libheif`'s `heif_init`
    /// reference count unbalanced.
    fn can_release(&self) -> bool {
        !self.initialized || self.deinit.is_some()
    }

    /// Resolves an optional symbol from this loaded `libheif` handle.
    ///
    /// # Safety
    /// `F` must match `symbol`'s exact C ABI and must not outlive this `LibHeif` handle.
    #[cfg(feature = "heif")]
    pub(super) unsafe fn lookup_symbol<F: Copy>(&self, symbol: &CStr) -> Option<F> {
        // SAFETY: `self.handle` is a live non-null library handle; caller checks `F`'s ABI.
        unsafe { sym_opt(self.handle, symbol) }
    }
}

impl Drop for LibHeif {
    fn drop(&mut self) {
        if self.handle.is_null() {
            return;
        }
        if self.initialized {
            let Some(deinit) = self.deinit else {
                // `heif_init` succeeded without a matching `heif_deinit`; keep the library
                // resident rather than unloading with an unbalanced init refcount.
                return;
            };
            // SAFETY: `heif_init(NULL)` succeeded when `self` was created and exclusive
            // ownership (`RwLockWriteGuard` in `release` or unshared owner) guarantees no
            // concurrent `libheif` calls are in flight.
            unsafe { deinit() };
        }
        // SAFETY: `self.handle` was returned non-null by `dlopen` / `LoadLibraryW` and no
        // resolved function pointers from `self` remain reachable once `self` drops.
        unsafe { close_library(self.handle) };
    }
}

// SAFETY: `LibHeif` owns a dynamic library handle (`dlopen` / `LoadLibraryW`) and plain C function
// pointers resolved from it; ownership can move across threads and closing happens only under
// exclusive access when no borrows exist.
unsafe impl Send for LibHeif {}
// SAFETY: `LibHeif` is immutable while shared under `RwLockReadGuard`, and every `heif_context` is
// created and used independently per decode call.
unsafe impl Sync for LibHeif {}

enum LibState {
    Unloaded,
    Loaded(LibHeif),
    Failed(HeifError),
}

static LIBHEIF: RwLock<LibState> = RwLock::new(LibState::Unloaded);

/// Read-locked guard pinning the loaded `libheif` function table for the duration of a decode or
/// capability check so [`release`] cannot unload the dynamic library while symbols are in use.
pub(crate) struct LibGuard(RwLockReadGuard<'static, LibState>);

impl Deref for LibGuard {
    type Target = LibHeif;

    fn deref(&self) -> &Self::Target {
        match &*self.0 {
            LibState::Loaded(lib) => lib,
            LibState::Unloaded | LibState::Failed(_) => {
                unreachable!("LibGuard is constructed only while LibState::Loaded is held")
            }
        }
    }
}

/// Extracts a safe owned Rust message from a `libheif` error struct.
pub(super) fn error_message(err: RawHeifError) -> String {
    if err.message.is_null() {
        return format!("libheif error {} (subcode {})", err.code, err.subcode);
    }
    // SAFETY: `libheif` guarantees `err.message` is a NUL-terminated static C string when non-null.
    let msg = unsafe { CStr::from_ptr(err.message) }.to_string_lossy();
    if msg.is_empty() {
        format!("libheif error {} (subcode {})", err.code, err.subcode)
    } else {
        msg.into_owned()
    }
}

/// Converts a non-zero `RawHeifError` into the appropriate [`HeifError`] variant.
pub(crate) fn map_error(err: RawHeifError) -> HeifError {
    if err.code == HEIF_ERROR_MEMORY_ALLOCATION_ERROR
        && err.subcode == HEIF_SUBERROR_SECURITY_LIMIT_EXCEEDED
    {
        return HeifError::OverBudget { width: 0, height: 0 };
    }
    let msg = error_message(err);
    match err.code {
        HEIF_ERROR_INVALID_INPUT | HEIF_ERROR_UNSUPPORTED_FILETYPE => HeifError::InvalidInput(msg),
        _ => HeifError::DecodeFailed(msg),
    }
}

/// Serializes `heif_release()` lifecycle assertions against concurrent `libheif` loads in the
/// same `cargo test` process. Strictly test-only (zero production overhead).
#[cfg(test)]
pub(crate) fn test_lifecycle_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

fn has_decoder(lib: &LibHeif, compression: c_int) -> bool {
    // SAFETY: `lib` owns a live `libheif` handle and `compression` is a valid
    // `heif_compression_format` enumerator.
    unsafe { (lib.have_decoder_for_format)(compression) != 0 }
}

const HEVC_UNKNOWN: u8 = 0;
const HEVC_UNAVAILABLE: u8 = 1;
const HEVC_AVAILABLE: u8 = 2;
static HEVC_CACHE: AtomicU8 = AtomicU8::new(HEVC_UNKNOWN);

fn hevc_cached_available() -> bool {
    HEVC_CACHE.load(Ordering::Acquire) == HEVC_AVAILABLE
}

fn format_bit(compression: c_int) -> u32 {
    u32::try_from(compression)
        .ok()
        .filter(|&c| c < u32::BITS)
        .map_or(0, |c| 1u32 << c)
}

fn supports_mask(lib: &LibHeif, mut mask: u32) -> bool {
    while mask != 0 {
        let fmt = mask.trailing_zeros() as c_int;
        if !has_decoder(lib, fmt) {
            return false;
        }
        mask &= mask - 1;
    }
    true
}

fn retain_fallback(fallback: &mut Option<LibHeif>, table: LibHeif, required_formats: u32) {
    let prefer_hevc = (required_formats & format_bit(HEIF_COMPRESSION_HEVC)) != 0;
    let replace = match fallback {
        None => true,
        Some(prev) => {
            prefer_hevc
                && !has_decoder(prev, HEIF_COMPRESSION_HEVC)
                && has_decoder(&table, HEIF_COMPRESSION_HEVC)
        }
    };
    if replace {
        *fallback = Some(table);
    }
}

#[cfg_attr(not(all(feature = "avif", not(any(target_vendor = "apple", target_arch = "arm")))), allow(dead_code))]
fn no_decoder_err(compression: c_int) -> HeifError {
    let msg = if compression == HEIF_COMPRESSION_AV1 {
        "libheif has no AV1 decoder plugin".into()
    } else {
        format!("libheif has no decoder plugin for format {compression}")
    };
    HeifError::CodecUnavailable(msg)
}

/// Loads `libheif` on demand (reusing the resident handle when already loaded) and returns a read
/// guard keeping the library pinned until dropped.
pub(crate) fn load() -> Result<LibGuard, HeifError> {
    loop {
        {
            let guard = LIBHEIF.read().unwrap_or_else(|e| e.into_inner());
            match &*guard {
                LibState::Loaded(_) => return Ok(LibGuard(guard)),
                LibState::Failed(err) => return Err(err.clone()),
                LibState::Unloaded => {}
            }
        }
        let mut guard = LIBHEIF.write().unwrap_or_else(|e| e.into_inner());
        match &*guard {
            LibState::Loaded(_) => {}
            LibState::Failed(err) => return Err(err.clone()),
            LibState::Unloaded => {
                let keep_hevc = hevc_cached_available();
                let required = if keep_hevc { format_bit(HEIF_COMPRESSION_HEVC) } else { 0 };
                match try_load_from_names_for_format(DEFAULT_CANDIDATES, required) {
                    Ok(lib) => {
                        if keep_hevc && !has_decoder(&lib, HEIF_COMPRESSION_HEVC) {
                            HEVC_CACHE.store(HEVC_UNAVAILABLE, Ordering::Release);
                        }
                        *guard = LibState::Loaded(lib);
                    }
                    Err(err) => {
                        if keep_hevc {
                            HEVC_CACHE.store(HEVC_UNAVAILABLE, Ordering::Release);
                        }
                        *guard = LibState::Failed(err.clone());
                        return Err(err);
                    }
                }
            }
        }
    }
}

/// Loads `libheif` on demand, preferring a candidate that advertises a decoder plugin for
/// `compression` (for example [`HEIF_COMPRESSION_AV1`]).
///
/// Shares [`LIBHEIF`] and [`release`] with [`load`]. If an ABI-compatible library is loaded
/// without `compression`, later candidates are tried first (without dropping HEVC support if the
/// already-loaded library provides it); if none support `compression`, the first ABI-compatible
/// fallback stays resident and `compression` is recorded in `checked_formats` so repeated calls
/// return [`HeifError::CodecUnavailable`] without re-probing until [`release`] runs.
#[cfg_attr(not(all(feature = "avif", not(any(target_vendor = "apple", target_arch = "arm")))), allow(dead_code))]
pub(crate) fn load_for_format(compression: c_int) -> Result<LibGuard, HeifError> {
    let bit = format_bit(compression);
    loop {
        {
            let guard = LIBHEIF.read().unwrap_or_else(|e| e.into_inner());
            match &*guard {
                LibState::Loaded(lib) if has_decoder(lib, compression) => {
                    return Ok(LibGuard(guard));
                }
                LibState::Loaded(lib) if bit != 0 && (lib.checked_formats & bit) != 0 => {
                    return Err(no_decoder_err(compression));
                }
                LibState::Failed(err) => return Err(err.clone()),
                LibState::Unloaded | LibState::Loaded(_) => {}
            }
        }
        let mut guard = LIBHEIF.write().unwrap_or_else(|e| e.into_inner());
        match &mut *guard {
            LibState::Failed(err) => return Err(err.clone()),
            LibState::Loaded(lib) => {
                if has_decoder(lib, compression) {
                    continue;
                }
                if bit != 0 && (lib.checked_formats & bit) != 0 {
                    return Err(no_decoder_err(compression));
                }
                lib.checked_formats |= bit;
                if !lib.can_release() {
                    return Err(no_decoder_err(compression));
                }
                let hevc_bit = format_bit(HEIF_COMPRESSION_HEVC);
                let keep_hevc = has_decoder(lib, HEIF_COMPRESSION_HEVC) || hevc_cached_available();
                let required = bit | if keep_hevc { hevc_bit } else { 0 };
                if let Ok(mut better) =
                    try_load_from_names_for_format(DEFAULT_CANDIDATES, required)
                    && has_decoder(&better, compression)
                    && supports_mask(&better, required)
                {
                    better.checked_formats |= bit;
                    // Replaces and drops the previous handle under the write lock, matching `release`.
                    *guard = LibState::Loaded(better);
                    continue;
                }
                return Err(no_decoder_err(compression));
            }
            LibState::Unloaded => {
                let keep_hevc = hevc_cached_available();
                let required = bit | if keep_hevc { format_bit(HEIF_COMPRESSION_HEVC) } else { 0 };
                match try_load_from_names_for_format(DEFAULT_CANDIDATES, required) {
                    Ok(mut lib) => {
                        lib.checked_formats |= bit;
                        let has_hevc = has_decoder(&lib, HEIF_COMPRESSION_HEVC);
                        if keep_hevc && !has_hevc {
                            HEVC_CACHE.store(HEVC_UNAVAILABLE, Ordering::Release);
                        }
                        let supported = has_decoder(&lib, compression);
                        *guard = LibState::Loaded(lib);
                        if !supported {
                            return Err(no_decoder_err(compression));
                        }
                    }
                    Err(err) => {
                        if keep_hevc {
                            HEVC_CACHE.store(HEVC_UNAVAILABLE, Ordering::Release);
                        }
                        *guard = LibState::Failed(err.clone());
                        return Err(err);
                    }
                }
            }
        }
    }
}

/// Non-blocking unload of `libheif` when no decode or probe currently holds a read lock.
///
/// Returns `false` without unloading if `heif_init` succeeded without a matching `heif_deinit`
/// symbol, so `libheif`'s internal initialization reference count is never left unbalanced.
pub(super) fn release() -> bool {
    let mut guard = match LIBHEIF.try_write() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return false,
    };
    match &*guard {
        LibState::Loaded(lib) if lib.can_release() => {}
        _ => return false,
    }
    let prev = std::mem::replace(&mut *guard, LibState::Unloaded);
    // Drop under the write lock so `heif_deinit` + `dlclose`/`FreeLibrary` cannot race with a
    // concurrent `load()`.
    drop(prev);
    true
}

/// Probes whether system `libheif` can load and has an HEVC decoder plugin, caching the boolean
/// result in an `AtomicU8` so subsequent calls take a single atomic load without re-`dlopen`ing
/// `libheif`, even after [`release`]. Cold initialization is serialized by a lightweight mutex so
/// concurrent first calls cannot race with [`release`] and reopen `libheif` after caching.
pub(super) fn hevc_decoder_available() -> bool {
    static PROBE_LOCK: Mutex<()> = Mutex::new(());
    match HEVC_CACHE.load(Ordering::Acquire) {
        HEVC_AVAILABLE => return true,
        HEVC_UNAVAILABLE => return false,
        _ => {}
    }
    let _probe_guard = PROBE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    match HEVC_CACHE.load(Ordering::Acquire) {
        HEVC_AVAILABLE => return true,
        HEVC_UNAVAILABLE => return false,
        _ => {}
    }
    let available = load().is_ok_and(|lib| has_decoder(&lib, HEIF_COMPRESSION_HEVC));
    HEVC_CACHE.store(if available { HEVC_AVAILABLE } else { HEVC_UNAVAILABLE }, Ordering::Release);
    available
}

#[cfg(all(unix, target_os = "macos"))]
const DEFAULT_CANDIDATES: &[&CStr] = &[
    c"libheif.1.dylib",
    c"/opt/homebrew/lib/libheif.1.dylib",
    c"/usr/local/lib/libheif.1.dylib",
    c"libheif.dylib",
];

#[cfg(all(unix, not(target_os = "macos")))]
const DEFAULT_CANDIDATES: &[&CStr] = &[c"libheif.so.1", c"libheif.so"];

#[cfg(windows)]
const DEFAULT_CANDIDATES: &[&str] = &["heif.dll", "libheif.dll", "libheif-1.dll"];

/// Resolves all required and optional `libheif` symbols from an already-opened library handle.
///
/// # Safety
/// `handle` must be a live non-null dynamic library handle (`dlopen` on Unix, `LoadLibraryW` on
/// Windows). Ownership of `handle` transfers to the returned [`LibHeif`] on `Ok`; on `Err` the
/// caller remains responsible for closing `handle`.
unsafe fn resolve_table(handle: *mut c_void) -> Result<LibHeif, String> {
    // SAFETY: Caller guarantees `handle` is live; each signature matches `libheif/heif.h` 1.x ABI.
    let init: Option<HeifInitFn> = unsafe { sym_opt(handle, c"heif_init") };
    let deinit: Option<HeifDeinitFn> = if init.is_some() {
        // SAFETY: Caller guarantees `handle` is live and `heif_deinit` matches `libheif/heif.h` 1.x C ABI.
        unsafe { sym_opt(handle, c"heif_deinit") }
    } else {
        None
    };
    // SAFETY: Each symbol signature matches `libheif/heif.h` 1.x C ABI.
    let context_read_without_copy: Option<ContextReadFromMemoryFn> =
        unsafe { sym_opt(handle, c"heif_context_read_from_memory_without_copy") };
    // SAFETY: Symbol signature matches `libheif/heif.h` 1.x C ABI.
    let context_read_copy: Option<ContextReadFromMemoryFn> =
        unsafe { sym_opt(handle, c"heif_context_read_from_memory") };
    if context_read_without_copy.is_none() && context_read_copy.is_none() {
        return Err("missing symbol `heif_context_read_from_memory`".into());
    }

    // SAFETY: Every required and optional symbol signature below matches `libheif/heif.h` 1.x ABI.
    let mut table = unsafe {
        LibHeif {
            handle: ptr::null_mut(),
            initialized: false,
            checked_formats: 0,
            deinit: None,
            have_decoder_for_format: sym_req(handle, c"heif_have_decoder_for_format")?,
            context_alloc: sym_req(handle, c"heif_context_alloc")?,
            context_free: sym_req(handle, c"heif_context_free")?,
            context_read_without_copy,
            context_read_copy,
            context_set_max_decoding_threads: sym_opt(
                handle,
                c"heif_context_set_max_decoding_threads",
            ),
            context_set_max_image_size_limit: sym_opt(
                handle,
                c"heif_context_set_maximum_image_size_limit",
            ),
            context_get_primary_image_handle: sym_req(
                handle,
                c"heif_context_get_primary_image_handle",
            )?,
            image_handle_release: sym_req(handle, c"heif_image_handle_release")?,
            image_handle_get_width: sym_req(handle, c"heif_image_handle_get_width")?,
            image_handle_get_height: sym_req(handle, c"heif_image_handle_get_height")?,
            image_handle_get_ispe_width: sym_opt(handle, c"heif_image_handle_get_ispe_width"),
            image_handle_get_ispe_height: sym_opt(handle, c"heif_image_handle_get_ispe_height"),
            image_handle_has_alpha_channel: sym_req(handle, c"heif_image_handle_has_alpha_channel")?,
            image_handle_is_premultiplied_alpha: sym_opt(
                handle,
                c"heif_image_handle_is_premultiplied_alpha",
            ),
            image_handle_get_color_profile_type: sym_opt(
                handle,
                c"heif_image_handle_get_color_profile_type",
            ),
            image_handle_get_raw_color_profile_size: sym_opt(
                handle,
                c"heif_image_handle_get_raw_color_profile_size",
            ),
            image_handle_get_raw_color_profile: sym_opt(
                handle,
                c"heif_image_handle_get_raw_color_profile",
            ),
            image_handle_get_nclx_color_profile: sym_opt(
                handle,
                c"heif_image_handle_get_nclx_color_profile",
            ),
            nclx_color_profile_free: sym_opt(handle, c"heif_nclx_color_profile_free"),
            decoding_options_alloc: sym_opt(handle, c"heif_decoding_options_alloc"),
            decoding_options_free: sym_opt(handle, c"heif_decoding_options_free"),
            decode_image: sym_req(handle, c"heif_decode_image")?,
            image_release: sym_req(handle, c"heif_image_release")?,
            image_get_width: sym_req(handle, c"heif_image_get_width")?,
            image_get_height: sym_req(handle, c"heif_image_get_height")?,
            image_get_plane_readonly: sym_req(handle, c"heif_image_get_plane_readonly")?,
        }
    };

    let mut initialized = false;
    if let Some(heif_init) = init {
        // SAFETY: `heif_init(NULL)` initializes libheif's modular decoder plugins once on load.
        let err = unsafe { heif_init(ptr::null_mut()) };
        if err.code != HEIF_ERROR_OK {
            return Err(format!("heif_init failed: {}", error_message(err)));
        }
        initialized = true;
    }
    table.initialized = initialized;
    table.deinit = deinit;
    table.handle = handle;
    Ok(table)
}

#[cfg(unix)]
unsafe fn close_library(handle: *mut c_void) {
    // SAFETY: Caller guarantees `handle` is a live non-null handle returned by `dlopen` and no
    // symbols resolved from it remain in use.
    unsafe {
        libc::dlclose(handle);
    }
}

#[cfg(all(test, unix))]
pub(super) fn try_load_from_names(candidates: &[&CStr]) -> Result<LibHeif, HeifError> {
    try_load_from_names_for_format(candidates, 0)
}

#[cfg(unix)]
fn try_load_from_names_for_format(
    candidates: &[&CStr],
    required_formats: u32,
) -> Result<LibHeif, HeifError> {
    let mut last_err = String::new();
    let mut fallback: Option<LibHeif> = None;
    for &soname in candidates {
        // SAFETY: `soname` is NUL-terminated; `RTLD_LAZY | RTLD_LOCAL` loads privately and returns
        // NULL cleanly if the library is absent.
        let handle = unsafe { libc::dlopen(soname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if handle.is_null() {
            last_err = format!("{}: {}", soname.to_string_lossy(), last_dlerror());
            continue;
        }
        // SAFETY: `handle` is non-null from `dlopen`; closed below on error or owned by `LibHeif` on Ok.
        match unsafe { resolve_table(handle) } {
            Ok(table) => {
                if supports_mask(&table, required_formats) {
                    return Ok(table);
                }
                retain_fallback(&mut fallback, table, required_formats);
            }
            Err(err) => {
                // SAFETY: `handle` came from `dlopen` above and no symbols from it are retained.
                unsafe {
                    close_library(handle);
                }
                last_err = format!("{}: {err}", soname.to_string_lossy());
            }
        }
    }
    if let Some(table) = fallback {
        return Ok(table);
    }
    if last_err.is_empty() {
        last_err = "no libheif candidates configured".into();
    }
    Err(HeifError::CodecUnavailable(format!(
        "could not load system libheif ({last_err})"
    )))
}

#[cfg(unix)]
unsafe fn sym_req<F: Copy>(handle: *mut c_void, symbol: &CStr) -> Result<F, String> {
    // SAFETY: Caller upholds the `sym_opt` preconditions.
    unsafe { sym_opt(handle, symbol) }
        .ok_or_else(|| format!("missing symbol `{}`", symbol.to_string_lossy()))
}

#[cfg(unix)]
unsafe fn sym_opt<F: Copy>(handle: *mut c_void, symbol: &CStr) -> Option<F> {
    debug_assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*mut c_void>());
    // SAFETY: `handle` is a live `dlopen` handle and `symbol` is NUL-terminated.
    let ptr = unsafe { libc::dlsym(handle, symbol.as_ptr()) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `F` matches `symbol`'s exact C ABI and `ptr` is non-null.
    Some(unsafe { std::mem::transmute_copy::<*mut c_void, F>(&ptr) })
}

#[cfg(unix)]
fn last_dlerror() -> String {
    // SAFETY: `libc::dlerror` returns NULL or a thread-local NUL-terminated error string.
    let err = unsafe { libc::dlerror() };
    if err.is_null() {
        "library not found".into()
    } else {
        // SAFETY: `err` is non-null and NUL-terminated per POSIX `dlerror`.
        unsafe { CStr::from_ptr(err) }.to_string_lossy().into_owned()
    }
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryW(lp_lib_file_name: *const u16) -> *mut c_void;
    fn GetProcAddress(h_module: *mut c_void, lp_proc_name: *const u8) -> *const c_void;
    fn FreeLibrary(h_module: *mut c_void) -> c_int;
}

#[cfg(windows)]
unsafe fn close_library(handle: *mut c_void) {
    // SAFETY: Caller guarantees `handle` is a live non-null `HMODULE` returned by `LoadLibraryW`
    // and no symbols resolved from it remain in use.
    unsafe {
        FreeLibrary(handle);
    }
}

#[cfg(all(test, windows))]
pub(super) fn try_load_from_names(candidates: &[&str]) -> Result<LibHeif, HeifError> {
    try_load_from_names_for_format(candidates, 0)
}

#[cfg(windows)]
fn try_load_from_names_for_format(
    candidates: &[&str],
    required_formats: u32,
) -> Result<LibHeif, HeifError> {
    let mut last_err = String::new();
    let mut fallback: Option<LibHeif> = None;
    for &dll in candidates {
        let wide: Vec<u16> = dll.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 DLL name; `LoadLibraryW` returns NULL if absent.
        let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
        if handle.is_null() {
            last_err = format!("{dll}: library not found");
            continue;
        }
        // SAFETY: `handle` is non-null from `LoadLibraryW`; freed below on error or owned by `LibHeif` on Ok.
        match unsafe { resolve_table(handle) } {
            Ok(table) => {
                if supports_mask(&table, required_formats) {
                    return Ok(table);
                }
                retain_fallback(&mut fallback, table, required_formats);
            }
            Err(err) => {
                // SAFETY: `handle` came from `LoadLibraryW` above and no symbols from it are retained.
                unsafe {
                    close_library(handle);
                }
                last_err = format!("{dll}: {err}");
            }
        }
    }
    if let Some(table) = fallback {
        return Ok(table);
    }
    if last_err.is_empty() {
        last_err = "no libheif candidates configured".into();
    }
    Err(HeifError::CodecUnavailable(format!(
        "could not load system libheif ({last_err})"
    )))
}

#[cfg(windows)]
unsafe fn sym_req<F: Copy>(handle: *mut c_void, symbol: &CStr) -> Result<F, String> {
    // SAFETY: Caller upholds the `sym_opt` preconditions.
    unsafe { sym_opt(handle, symbol) }
        .ok_or_else(|| format!("missing symbol `{}`", symbol.to_string_lossy()))
}

#[cfg(windows)]
unsafe fn sym_opt<F: Copy>(handle: *mut c_void, symbol: &CStr) -> Option<F> {
    debug_assert_eq!(std::mem::size_of::<F>(), std::mem::size_of::<*const c_void>());
    // SAFETY: `handle` is a live `HMODULE` and `symbol` is a NUL-terminated ASCII procedure name.
    let ptr = unsafe { GetProcAddress(handle, symbol.as_ptr().cast::<u8>()) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `F` matches `symbol`'s exact C ABI and `ptr` is non-null.
    Some(unsafe { std::mem::transmute_copy::<*const c_void, F>(&ptr) })
}

#[cfg(test)]
#[cfg(feature = "heif")]
impl LibHeif {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new_for_test(
        have_decoder_for_format: HaveDecoderForFormatFn,
        context_alloc: ContextAllocFn,
        context_free: ContextFreeFn,
        context_read_without_copy: Option<ContextReadFromMemoryFn>,
        context_set_max_decoding_threads: Option<ContextSetMaxDecodingThreadsFn>,
        context_set_max_image_size_limit: Option<ContextSetMaxImageSizeLimitFn>,
        context_get_primary_image_handle: ContextGetPrimaryImageHandleFn,
        image_handle_release: ImageHandleReleaseFn,
        image_handle_get_width: ImageHandleIntFn,
        image_handle_get_height: ImageHandleIntFn,
        image_handle_get_ispe_width: Option<ImageHandleIntFn>,
        image_handle_get_ispe_height: Option<ImageHandleIntFn>,
        image_handle_has_alpha_channel: ImageHandleIntFn,
        image_handle_is_premultiplied_alpha: Option<ImageHandleIntFn>,
        image_handle_get_color_profile_type: Option<ImageHandleColorProfileTypeFn>,
        image_handle_get_raw_color_profile_size: Option<ImageHandleRawColorProfileSizeFn>,
        image_handle_get_raw_color_profile: Option<ImageHandleRawColorProfileFn>,
        image_handle_get_nclx_color_profile: Option<ImageHandleNclxColorProfileFn>,
        nclx_color_profile_free: Option<NclxColorProfileFreeFn>,
        decode_image: DecodeImageFn,
        image_release: ImageReleaseFn,
        image_get_width: ImageChannelIntFn,
        image_get_height: ImageChannelIntFn,
        image_get_plane_readonly: ImageGetPlaneReadonlyFn,
    ) -> Self {
        Self {
            handle: ptr::null_mut(),
            initialized: false,
            checked_formats: 0,
            deinit: None,
            have_decoder_for_format,
            context_alloc,
            context_free,
            context_read_without_copy,
            context_read_copy: None,
            context_set_max_decoding_threads,
            context_set_max_image_size_limit,
            context_get_primary_image_handle,
            image_handle_release,
            image_handle_get_width,
            image_handle_get_height,
            image_handle_get_ispe_width,
            image_handle_get_ispe_height,
            image_handle_has_alpha_channel,
            image_handle_is_premultiplied_alpha,
            image_handle_get_color_profile_type,
            image_handle_get_raw_color_profile_size,
            image_handle_get_raw_color_profile,
            image_handle_get_nclx_color_profile,
            nclx_color_profile_free,
            decoding_options_alloc: None,
            decoding_options_free: None,
            decode_image,
            image_release,
            image_get_width,
            image_get_height,
            image_get_plane_readonly,
        }
    }
}
