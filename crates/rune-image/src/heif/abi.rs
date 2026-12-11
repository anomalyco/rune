//! Runtime-loaded (`dlopen` / `LoadLibraryW`) C ABI bindings for system `libheif` 1.x.
//!
//! No `libheif-dev` headers or static import libraries are required at compile time. When the
//! system library is absent at runtime, [`load`] returns [`HeifError::CodecUnavailable`].
#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_int, c_void};
use std::marker::{PhantomData, PhantomPinned};
use std::ptr;
use std::sync::OnceLock;

use super::HeifError;

/// `heif_error_Ok`.
pub(super) const HEIF_ERROR_OK: c_int = 0;
/// `heif_error_Invalid_input`.
pub(super) const HEIF_ERROR_INVALID_INPUT: c_int = 2;
/// `heif_error_Unsupported_filetype`.
pub(super) const HEIF_ERROR_UNSUPPORTED_FILETYPE: c_int = 3;
/// `heif_error_Memory_allocation_error`.
pub(super) const HEIF_ERROR_MEMORY_ALLOCATION_ERROR: c_int = 6;
/// `heif_suberror_Security_limit_exceeded`.
pub(super) const HEIF_SUBERROR_SECURITY_LIMIT_EXCEEDED: c_int = 1000;

/// `heif_colorspace_RGB`.
pub(super) const HEIF_COLORSPACE_RGB: c_int = 1;
/// `heif_chroma_interleaved_RGB`.
pub(super) const HEIF_CHROMA_INTERLEAVED_RGB: c_int = 10;
/// `heif_chroma_interleaved_RGBA`.
pub(super) const HEIF_CHROMA_INTERLEAVED_RGBA: c_int = 11;
/// `heif_channel_interleaved`.
pub(super) const HEIF_CHANNEL_INTERLEAVED: c_int = 10;

/// `heif_color_profile_type_nclx` (`'nclx'`).
pub(super) const HEIF_COLOR_PROFILE_TYPE_NCLX: u32 = u32::from_be_bytes(*b"nclx");
/// `heif_color_profile_type_rICC` (`'rICC'`).
pub(super) const HEIF_COLOR_PROFILE_TYPE_RICC: u32 = u32::from_be_bytes(*b"rICC");
/// `heif_color_profile_type_prof` (`'prof'`).
pub(super) const HEIF_COLOR_PROFILE_TYPE_PROF: u32 = u32::from_be_bytes(*b"prof");

/// Opaque C `struct heif_context`.
#[repr(C)]
pub(super) struct HeifContext {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// Opaque C `struct heif_image_handle`.
#[repr(C)]
pub(super) struct HeifImageHandle {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// Opaque C `struct heif_image`.
#[repr(C)]
pub(super) struct HeifImage {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// C `struct heif_error` returned by value from `libheif` APIs.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct RawHeifError {
    pub(super) code: c_int,
    pub(super) subcode: c_int,
    pub(super) message: *const c_char,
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

/// Resolved `libheif` 1.x function table backed by a process-resident shared library handle.
pub(super) struct LibHeif {
    pub(super) context_alloc: ContextAllocFn,
    pub(super) context_free: ContextFreeFn,
    pub(super) context_read_without_copy: Option<ContextReadFromMemoryFn>,
    pub(super) context_read_copy: Option<ContextReadFromMemoryFn>,
    pub(super) context_set_max_decoding_threads: Option<ContextSetMaxDecodingThreadsFn>,
    pub(super) context_set_max_image_size_limit: Option<ContextSetMaxImageSizeLimitFn>,
    pub(super) context_get_primary_image_handle: ContextGetPrimaryImageHandleFn,
    pub(super) image_handle_release: ImageHandleReleaseFn,
    pub(super) image_handle_get_width: ImageHandleIntFn,
    pub(super) image_handle_get_height: ImageHandleIntFn,
    pub(super) image_handle_get_ispe_width: Option<ImageHandleIntFn>,
    pub(super) image_handle_get_ispe_height: Option<ImageHandleIntFn>,
    pub(super) image_handle_has_alpha_channel: ImageHandleIntFn,
    pub(super) image_handle_is_premultiplied_alpha: Option<ImageHandleIntFn>,
    pub(super) image_handle_get_color_profile_type: Option<ImageHandleColorProfileTypeFn>,
    pub(super) image_handle_get_raw_color_profile_size: Option<ImageHandleRawColorProfileSizeFn>,
    pub(super) image_handle_get_raw_color_profile: Option<ImageHandleRawColorProfileFn>,
    pub(super) image_handle_get_nclx_color_profile: Option<ImageHandleNclxColorProfileFn>,
    pub(super) nclx_color_profile_free: Option<NclxColorProfileFreeFn>,
    pub(super) decode_image: DecodeImageFn,
    pub(super) image_release: ImageReleaseFn,
    pub(super) image_get_width: ImageChannelIntFn,
    pub(super) image_get_height: ImageChannelIntFn,
    pub(super) image_get_plane_readonly: ImageGetPlaneReadonlyFn,
}

// SAFETY: `LibHeif` holds only plain C function pointers resolved from a resident shared library
// handle that stays loaded for the process lifetime.
unsafe impl Send for LibHeif {}
// SAFETY: `LibHeif` is immutable and every `heif_context` is created and used per decode call.
unsafe impl Sync for LibHeif {}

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
pub(super) fn map_error(err: RawHeifError) -> HeifError {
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

/// Loads `libheif` once per process and returns the resolved function table.
pub(super) fn load() -> Result<&'static LibHeif, HeifError> {
    static LIBHEIF: OnceLock<Result<LibHeif, HeifError>> = OnceLock::new();
    LIBHEIF
        .get_or_init(|| try_load_from_names(DEFAULT_CANDIDATES))
        .as_ref()
        .map_err(Clone::clone)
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
/// Windows) that remains open for the process lifetime if this function returns `Ok`.
unsafe fn resolve_table(handle: *mut c_void) -> Result<LibHeif, String> {
    // SAFETY: Caller guarantees `handle` is live; each signature matches `libheif/heif.h` 1.x ABI.
    let init: Option<HeifInitFn> = unsafe { sym_opt(handle, c"heif_init") };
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
    let table = unsafe {
        LibHeif {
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
            decode_image: sym_req(handle, c"heif_decode_image")?,
            image_release: sym_req(handle, c"heif_image_release")?,
            image_get_width: sym_req(handle, c"heif_image_get_width")?,
            image_get_height: sym_req(handle, c"heif_image_get_height")?,
            image_get_plane_readonly: sym_req(handle, c"heif_image_get_plane_readonly")?,
        }
    };

    if let Some(heif_init) = init {
        // SAFETY: `heif_init(NULL)` initializes libheif's modular decoder plugins once on load.
        let err = unsafe { heif_init(ptr::null_mut()) };
        if err.code != HEIF_ERROR_OK {
            return Err(format!("heif_init failed: {}", error_message(err)));
        }
    }
    Ok(table)
}

#[cfg(unix)]
pub(super) fn try_load_from_names(candidates: &[&CStr]) -> Result<LibHeif, HeifError> {
    let mut last_err = String::new();
    for &soname in candidates {
        // SAFETY: `soname` is NUL-terminated; `RTLD_LAZY | RTLD_LOCAL` loads privately and returns
        // NULL cleanly if the library is absent.
        let handle = unsafe { libc::dlopen(soname.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
        if handle.is_null() {
            last_err = format!("{}: {}", soname.to_string_lossy(), last_dlerror());
            continue;
        }
        // SAFETY: `handle` is non-null from `dlopen`; closed below on error or kept resident on Ok.
        match unsafe { resolve_table(handle) } {
            Ok(table) => return Ok(table),
            Err(err) => {
                // SAFETY: `handle` came from `dlopen` above and no symbols from it are retained.
                unsafe {
                    libc::dlclose(handle);
                }
                last_err = format!("{}: {err}", soname.to_string_lossy());
            }
        }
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
pub(super) fn try_load_from_names(candidates: &[&str]) -> Result<LibHeif, HeifError> {
    let mut last_err = String::new();
    for &dll in candidates {
        let wide: Vec<u16> = dll.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 DLL name; `LoadLibraryW` returns NULL if absent.
        let handle = unsafe { LoadLibraryW(wide.as_ptr()) };
        if handle.is_null() {
            last_err = format!("{dll}: library not found");
            continue;
        }
        // SAFETY: `handle` is non-null from `LoadLibraryW`; freed below on error or kept resident on Ok.
        match unsafe { resolve_table(handle) } {
            Ok(table) => return Ok(table),
            Err(err) => {
                // SAFETY: `handle` came from `LoadLibraryW` above and no symbols from it are retained.
                unsafe {
                    FreeLibrary(handle);
                }
                last_err = format!("{dll}: {err}");
            }
        }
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