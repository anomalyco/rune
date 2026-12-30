//! Runtime-loaded `libvpx` VP9 decoder C ABI (`VPX_DECODER_ABI_VERSION = 12`, `libvpx` 1.8+).
//!
//! No compile-time C headers or static linkage are required. The shared library is stored in an
//! `Arc<LibVpx>` behind a `Mutex` so active decoders can be `Send` and keep the library pinned
//! until their `vpx_codec_ctx_t` is destroyed, while [`release`] unloads it non-blockingly when no
//! decoder is alive.
#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_int, c_long, c_uint, c_void};
use std::marker::{PhantomData, PhantomPinned};
#[cfg(target_pointer_width = "64")]
use std::mem::offset_of;
use std::mem::size_of;
use std::ptr;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex, TryLockError};

use super::WebmError;

/// `VPX_DECODER_ABI_VERSION = 3 + VPX_CODEC_ABI_VERSION (9) = 12` (`VPX_IMAGE_ABI_VERSION = 5`),
/// stable across `libvpx` 1.8 through 1.17+.
pub(super) const VPX_DECODER_ABI_VERSION: c_int = 12;

pub(super) const VPX_CODEC_OK: c_int = 0;
pub(super) const VPX_CODEC_MEM_ERROR: c_int = 2;
pub(super) const VPX_CODEC_ABI_MISMATCH: c_int = 3;

const VPX_IMG_FMT_PLANAR: c_uint = 0x100;
const VPX_IMG_FMT_UV_FLIP: c_uint = 0x200;
pub(super) const VPX_IMG_FMT_HIGHBITDEPTH: c_uint = 0x800;

pub(super) const VPX_IMG_FMT_YV12: c_uint = VPX_IMG_FMT_PLANAR | VPX_IMG_FMT_UV_FLIP | 1;
pub(super) const VPX_IMG_FMT_I420: c_uint = VPX_IMG_FMT_PLANAR | 2;
pub(super) const VPX_IMG_FMT_I422: c_uint = VPX_IMG_FMT_PLANAR | 5;
pub(super) const VPX_IMG_FMT_I444: c_uint = VPX_IMG_FMT_PLANAR | 6;
pub(super) const VPX_IMG_FMT_I440: c_uint = VPX_IMG_FMT_PLANAR | 7;
pub(super) const VPX_IMG_FMT_I42016: c_uint = VPX_IMG_FMT_I420 | VPX_IMG_FMT_HIGHBITDEPTH;
pub(super) const VPX_IMG_FMT_I42216: c_uint = VPX_IMG_FMT_I422 | VPX_IMG_FMT_HIGHBITDEPTH;
pub(super) const VPX_IMG_FMT_I44416: c_uint = VPX_IMG_FMT_I444 | VPX_IMG_FMT_HIGHBITDEPTH;
pub(super) const VPX_IMG_FMT_I44016: c_uint = VPX_IMG_FMT_I440 | VPX_IMG_FMT_HIGHBITDEPTH;

pub(super) const VPX_CR_FULL_RANGE: c_uint = 1;

pub(super) const VPX_PLANE_Y: usize = 0;
pub(super) const VPX_PLANE_U: usize = 1;
pub(super) const VPX_PLANE_V: usize = 2;

/// Opaque C `vpx_codec_iface_t`.
#[repr(C)]
pub(super) struct VpxCodecIface {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// C `vpx_codec_ctx_t` (`vpx/vpx_codec.h`, ABI 9).
#[repr(C)]
pub(super) struct VpxCodecCtx {
    pub(super) name: *const c_char,
    pub(super) iface: *mut VpxCodecIface,
    pub(super) err: c_int,
    pub(super) err_detail: *const c_char,
    pub(super) init_flags: c_long,
    pub(super) config: *const c_void,
    pub(super) priv_: *mut c_void,
}

impl VpxCodecCtx {
    pub(super) const fn zeroed() -> Self {
        Self {
            name: ptr::null(),
            iface: ptr::null_mut(),
            err: 0,
            err_detail: ptr::null(),
            init_flags: 0,
            config: ptr::null(),
            priv_: ptr::null_mut(),
        }
    }
}

/// C `vpx_codec_dec_cfg_t` (`vpx/vpx_decoder.h`, ABI 12).
#[repr(C)]
pub(super) struct VpxCodecDecCfg {
    pub(super) threads: c_uint,
    pub(super) w: c_uint,
    pub(super) h: c_uint,
}

/// C `vpx_codec_stream_info_t` (`vpx/vpx_decoder.h`, ABI 12).
#[repr(C)]
pub(super) struct VpxCodecStreamInfo {
    pub(super) sz: c_uint,
    pub(super) w: c_uint,
    pub(super) h: c_uint,
    pub(super) is_kf: c_uint,
}

/// C `vpx_image_t` (`vpx/vpx_image.h`, ABI 5).
#[repr(C)]
pub(super) struct VpxImage {
    pub(super) fmt: c_uint,
    pub(super) cs: c_uint,
    pub(super) range: c_uint,
    pub(super) w: c_uint,
    pub(super) h: c_uint,
    pub(super) bit_depth: c_uint,
    pub(super) d_w: c_uint,
    pub(super) d_h: c_uint,
    pub(super) r_w: c_uint,
    pub(super) r_h: c_uint,
    pub(super) x_chroma_shift: c_uint,
    pub(super) y_chroma_shift: c_uint,
    pub(super) planes: [*mut u8; 4],
    pub(super) stride: [c_int; 4],
    pub(super) bps: c_int,
    pub(super) user_priv: *mut c_void,
    pub(super) img_data: *mut u8,
    pub(super) img_data_owner: c_int,
    pub(super) self_allocd: c_int,
    pub(super) fb_priv: *mut c_void,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(size_of::<VpxCodecCtx>() == 56);
    assert!(offset_of!(VpxCodecCtx, err) == 16);
    assert!(offset_of!(VpxCodecCtx, init_flags) == 32);
    assert!(offset_of!(VpxCodecCtx, config) == 40);
    assert!(offset_of!(VpxCodecCtx, priv_) == 48);
    assert!(size_of::<VpxCodecDecCfg>() == 12);
    assert!(size_of::<VpxCodecStreamInfo>() == 16);
    assert!(size_of::<VpxImage>() == 136);
    assert!(offset_of!(VpxImage, bit_depth) == 20);
    assert!(offset_of!(VpxImage, d_w) == 24);
    assert!(offset_of!(VpxImage, x_chroma_shift) == 40);
    assert!(offset_of!(VpxImage, planes) == 48);
    assert!(offset_of!(VpxImage, stride) == 80);
    assert!(offset_of!(VpxImage, bps) == 96);
    assert!(offset_of!(VpxImage, fb_priv) == 128);
};

pub(super) type VpxCodecIter = *const c_void;
type Vp9DxFn = unsafe extern "C" fn() -> *mut VpxCodecIface;
type DecInitVerFn = unsafe extern "C" fn(
    *mut VpxCodecCtx,
    *mut VpxCodecIface,
    *const VpxCodecDecCfg,
    c_long,
    c_int,
) -> c_int;
type PeekStreamInfoFn = unsafe extern "C" fn(
    *mut VpxCodecIface,
    *const u8,
    c_uint,
    *mut VpxCodecStreamInfo,
) -> c_int;
type DecodeFn =
    unsafe extern "C" fn(*mut VpxCodecCtx, *const u8, c_uint, *mut c_void, c_long) -> c_int;
type GetFrameFn = unsafe extern "C" fn(*mut VpxCodecCtx, *mut VpxCodecIter) -> *mut VpxImage;
type DestroyFn = unsafe extern "C" fn(*mut VpxCodecCtx) -> c_int;
type ErrorFn = unsafe extern "C" fn(*const VpxCodecCtx) -> *const c_char;

/// Resolved `libvpx` VP9 decoder function table owning the underlying dynamic library handle.
pub(super) struct LibVpx {
    handle: *mut c_void,
    pub(super) vp9_iface: *mut VpxCodecIface,
    pub(super) dec_init_ver: DecInitVerFn,
    pub(super) peek_stream_info: PeekStreamInfoFn,
    pub(super) decode: DecodeFn,
    pub(super) get_frame: GetFrameFn,
    pub(super) destroy: DestroyFn,
    pub(super) error: ErrorFn,
    pub(super) error_detail: Option<ErrorFn>,
}

// SAFETY: `LibVpx` owns an OS dynamic-library handle, an immutable `vpx_codec_iface_t` pointer, and
// plain C function pointers; `close_library` runs only in `Drop` when the last `Arc` is gone.
unsafe impl Send for LibVpx {}
// SAFETY: Every field is immutable after construction and each decoder owns its own `VpxCodecCtx`.
unsafe impl Sync for LibVpx {}

impl Drop for LibVpx {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: `self.handle` is a live non-null handle opened by `open_library` and no
            // `VpxDecoder` holding an `Arc<LibVpx>` remains alive.
            unsafe { close_library(self.handle) };
            self.handle = ptr::null_mut();
        }
    }
}

enum LibState {
    Unloaded,
    Loaded(Arc<LibVpx>),
    Failed(WebmError),
}

static LIBVPX: Mutex<LibState> = Mutex::new(LibState::Unloaded);

const PROBE_UNKNOWN: u8 = 0;
const PROBE_UNAVAILABLE: u8 = 1;
const PROBE_AVAILABLE: u8 = 2;
static VP9_CACHE: AtomicU8 = AtomicU8::new(PROBE_UNKNOWN);

/// Serializes `webm_release()` lifecycle assertions against concurrent `libvpx` loads in tests.
#[cfg(test)]
pub(super) fn test_lifecycle_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: Mutex<()> = Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Loads `libvpx` on demand (reusing the resident `Arc` when already loaded).
pub(super) fn load() -> Result<Arc<LibVpx>, WebmError> {
    let mut state = LIBVPX.lock().unwrap_or_else(|e| e.into_inner());
    match &*state {
        LibState::Loaded(lib) => return Ok(Arc::clone(lib)),
        LibState::Failed(err) => return Err(err.clone()),
        LibState::Unloaded => {}
    }
    match try_load_candidates() {
        Ok(lib) => {
            let arc = Arc::new(lib);
            *state = LibState::Loaded(Arc::clone(&arc));
            VP9_CACHE.store(PROBE_AVAILABLE, Ordering::Release);
            Ok(arc)
        }
        Err(err) => {
            *state = LibState::Failed(err.clone());
            VP9_CACHE.store(PROBE_UNAVAILABLE, Ordering::Release);
            Err(err)
        }
    }
}

/// Non-blocking unload of `libvpx` when no active decoder holds an `Arc<LibVpx>`.
pub(super) fn release() -> bool {
    let mut state = match LIBVPX.try_lock() {
        Ok(guard) => guard,
        Err(TryLockError::Poisoned(e)) => e.into_inner(),
        Err(TryLockError::WouldBlock) => return false,
    };
    let can_drop = matches!(&*state, LibState::Loaded(arc) if Arc::strong_count(arc) == 1);
    if !can_drop {
        return false;
    }
    let prev = std::mem::replace(&mut *state, LibState::Unloaded);
    drop(prev);
    true
}

/// Probes whether a compatible `libvpx` VP9 decoder can be loaded, caching the result atomically.
pub(super) fn vp9_decoder_available() -> bool {
    match VP9_CACHE.load(Ordering::Acquire) {
        PROBE_AVAILABLE => return true,
        PROBE_UNAVAILABLE => return false,
        _ => {}
    }
    load().is_ok()
}

#[cfg(all(unix, target_os = "macos"))]
const CANDIDATES: &[&CStr] = &[
    c"libvpx.dylib",
    c"libvpx.12.dylib",
    c"libvpx.11.dylib",
    c"libvpx.10.dylib",
    c"libvpx.9.dylib",
    c"libvpx.8.dylib",
    c"libvpx.7.dylib",
    c"libvpx.6.dylib",
    c"/opt/homebrew/lib/libvpx.dylib",
    c"/usr/local/lib/libvpx.dylib",
];

#[cfg(all(unix, not(target_os = "macos")))]
const CANDIDATES: &[&CStr] = &[
    c"libvpx.so.12",
    c"libvpx.so.11",
    c"libvpx.so.10",
    c"libvpx.so.9",
    c"libvpx.so.8",
    c"libvpx.so.7",
    c"libvpx.so.6",
    c"libvpx.so",
];

#[cfg(windows)]
const CANDIDATES: &[&CStr] = &[c"vpx.dll", c"libvpx.dll", c"libvpx-1.dll", c"vpx-1.dll"];

fn try_load_candidates() -> Result<LibVpx, WebmError> {
    let mut last_err = String::from("no libvpx candidate found");
    for &name in CANDIDATES {
        let handle = match open_library(name) {
            Ok(h) => h,
            Err(err) => {
                last_err = err;
                continue;
            }
        };
        // SAFETY: `handle` is a live non-null library handle returned by `open_library`.
        match unsafe { resolve_and_verify(handle) } {
            Ok(lib) => return Ok(lib),
            Err(err) => {
                // SAFETY: `resolve_and_verify` failed without taking ownership of `handle`.
                unsafe { close_library(handle) };
                last_err = format!("{}: {err}", name.to_string_lossy());
            }
        }
    }
    Err(WebmError::CodecUnavailable(last_err))
}

/// Resolves required `libvpx` symbols and verifies `VPX_DECODER_ABI_VERSION` with a probe init.
///
/// # Safety
/// `handle` must be a live non-null dynamic library handle. Ownership transfers to the returned
/// `LibVpx` only on `Ok`.
unsafe fn resolve_and_verify(handle: *mut c_void) -> Result<LibVpx, String> {
    // SAFETY: Caller guarantees `handle` is live; signatures match `libvpx` decoder ABI 12.
    let (vp9_dx, dec_init_ver, peek_stream_info, decode, get_frame, destroy, error, error_detail) =
        unsafe {
            (
                sym_req::<Vp9DxFn>(handle, c"vpx_codec_vp9_dx")?,
                sym_req::<DecInitVerFn>(handle, c"vpx_codec_dec_init_ver")?,
                sym_req::<PeekStreamInfoFn>(handle, c"vpx_codec_peek_stream_info")?,
                sym_req::<DecodeFn>(handle, c"vpx_codec_decode")?,
                sym_req::<GetFrameFn>(handle, c"vpx_codec_get_frame")?,
                sym_req::<DestroyFn>(handle, c"vpx_codec_destroy")?,
                sym_req::<ErrorFn>(handle, c"vpx_codec_error")?,
                sym_opt::<ErrorFn>(handle, c"vpx_codec_error_detail"),
            )
        };
    // SAFETY: `vpx_codec_vp9_dx` takes no arguments and returns a static `vpx_codec_iface_t *`.
    let vp9_iface = unsafe { vp9_dx() };
    if vp9_iface.is_null() {
        return Err("vpx_codec_vp9_dx returned null".into());
    }
    let mut probe_ctx = VpxCodecCtx::zeroed();
    let cfg = VpxCodecDecCfg {
        threads: 1,
        w: 0,
        h: 0,
    };
    // SAFETY: `probe_ctx` is zero-initialized and matches `vpx_codec_ctx_t`; `libvpx` validates
    // `ver` against `VPX_DECODER_ABI_VERSION` before writing algorithm-private state.
    let rc = unsafe { dec_init_ver(&mut probe_ctx, vp9_iface, &cfg, 0, VPX_DECODER_ABI_VERSION) };
    if rc != VPX_CODEC_OK {
        return Err(if rc == VPX_CODEC_ABI_MISMATCH {
            format!("incompatible libvpx decoder ABI (expected {VPX_DECODER_ABI_VERSION})")
        } else {
            format!("vpx_codec_dec_init_ver probe failed (code {rc})")
        });
    }
    // SAFETY: `probe_ctx` was just initialized by `dec_init_ver` returning `VPX_CODEC_OK`.
    unsafe {
        destroy(&mut probe_ctx);
    }
    Ok(LibVpx {
        handle,
        vp9_iface,
        dec_init_ver,
        peek_stream_info,
        decode,
        get_frame,
        destroy,
        error,
        error_detail,
    })
}

unsafe fn sym_req<F: Copy>(handle: *mut c_void, symbol: &CStr) -> Result<F, String> {
    // SAFETY: Caller guarantees `handle` is live and `F` matches `symbol`'s C ABI.
    unsafe { sym_opt(handle, symbol) }
        .ok_or_else(|| format!("missing symbol `{}`", symbol.to_string_lossy()))
}

#[cfg(unix)]
unsafe fn sym_opt<F: Copy>(handle: *mut c_void, symbol: &CStr) -> Option<F> {
    debug_assert_eq!(size_of::<F>(), size_of::<*mut c_void>());
    // SAFETY: `handle` is a live `dlopen` handle and `symbol` is NUL-terminated.
    let ptr = unsafe { libc::dlsym(handle, symbol.as_ptr()) };
    if ptr.is_null() {
        return None;
    }
    // SAFETY: Caller guarantees `F` matches `symbol`'s C ABI and `ptr` is non-null.
    Some(unsafe { std::mem::transmute_copy::<*mut c_void, F>(&ptr) })
}

#[cfg(windows)]
unsafe fn sym_opt<F: Copy>(handle: *mut c_void, symbol: &CStr) -> Option<F> {
    type RawProc = unsafe extern "system" fn() -> isize;
    debug_assert_eq!(size_of::<F>(), size_of::<RawProc>());
    // SAFETY: `handle` is a live `HMODULE` and `symbol` is NUL-terminated.
    let proc = unsafe {
        rune_win32::Win32::System::LibraryLoader::GetProcAddress(
            handle,
            symbol.as_ptr().cast::<u8>(),
        )
    }?;
    // SAFETY: Caller guarantees `F` matches `symbol`'s C ABI and `proc` is non-null.
    Some(unsafe { std::mem::transmute_copy::<RawProc, F>(&proc) })
}

#[cfg(unix)]
fn open_library(name: &CStr) -> Result<*mut c_void, String> {
    // SAFETY: `name` is NUL-terminated; `RTLD_LAZY | RTLD_LOCAL` loads privately.
    let handle = unsafe { libc::dlopen(name.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    if handle.is_null() {
        // SAFETY: `dlerror` returns NULL or a thread-local NUL-terminated string.
        let err = unsafe { libc::dlerror() };
        let msg = if err.is_null() {
            "library not found".into()
        } else {
            // SAFETY: `err` is non-null and NUL-terminated per POSIX `dlerror`.
            unsafe { CStr::from_ptr(err) }.to_string_lossy().into_owned()
        };
        return Err(format!("{}: {msg}", name.to_string_lossy()));
    }
    Ok(handle)
}

#[cfg(windows)]
fn open_library(name: &CStr) -> Result<*mut c_void, String> {
    let label = name.to_string_lossy();
    let wide: Vec<u16> = label.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: `wide` is NUL-terminated UTF-16; `LOAD_LIBRARY_SEARCH_DEFAULT_DIRS` excludes CWD.
    let handle = unsafe {
        rune_win32::Win32::System::LibraryLoader::LoadLibraryExW(
            wide.as_ptr(),
            ptr::null_mut(),
            rune_win32::Win32::System::LibraryLoader::LOAD_LIBRARY_SEARCH_DEFAULT_DIRS,
        )
    };
    if handle.is_null() {
        return Err(format!("{label}: library not found"));
    }
    Ok(handle)
}

#[cfg(unix)]
unsafe fn close_library(handle: *mut c_void) {
    // SAFETY: Caller guarantees `handle` is a live `dlopen` handle with no active users.
    unsafe {
        libc::dlclose(handle);
    }
}

#[cfg(windows)]
unsafe fn close_library(handle: *mut c_void) {
    // SAFETY: Caller guarantees `handle` is a live `HMODULE` with no active users.
    unsafe {
        rune_win32::Win32::Foundation::FreeLibrary(handle);
    }
}
