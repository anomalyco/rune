//! Fallback runtime-loaded `libheif` 1.x (`libheif.so.1` / `heif.dll`) AVIF still decoder.
//!
//! Used on non-Apple Unix and Windows when `libdav1d` API 7.x is absent (for example distros still
//! shipping `libdav1d.so.6`). Kept self-contained over [`super::dynlib::DynLib`] so `avif` works
//! even when the separate `heif` Cargo feature is disabled, without changing `heif_available()`.
#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_int, c_void};
use std::marker::{PhantomData, PhantomPinned};
use std::mem::ManuallyDrop;
use std::ptr;
use std::sync::OnceLock;

use super::super::limits::too_large;
use super::super::{checked_rgba_bytes_with, unpremultiply_row};
use super::dynlib::DynLib;
use super::{BackendError, DecodedAvif, invalid};
use crate::ImageLimits;

const HEIF_ERROR_OK: c_int = 0;
const HEIF_ERROR_MEMORY_ALLOCATION_ERROR: c_int = 6;
const HEIF_SUBERROR_SECURITY_LIMIT_EXCEEDED: c_int = 1000;
const HEIF_COMPRESSION_AV1: c_int = 4;
const HEIF_COLORSPACE_RGB: c_int = 1;
const HEIF_CHROMA_INTERLEAVED_RGB: c_int = 10;
const HEIF_CHROMA_INTERLEAVED_RGBA: c_int = 11;
const HEIF_CHANNEL_INTERLEAVED: c_int = 10;

#[cfg(unix)]
const CANDIDATES: &[&CStr] = &[c"libheif.so.1", c"libheif.so"];

#[cfg(windows)]
const CANDIDATES: &[&CStr] = &[c"heif.dll", c"libheif.dll", c"libheif-1.dll"];

#[repr(C)]
struct HeifContext {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

#[repr(C)]
struct HeifImageHandle {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

#[repr(C)]
struct HeifImage {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// Prefix of C `struct heif_decoding_options` (`libheif/heif.h` 1.x; always allocated via
/// `heif_decoding_options_alloc`).
#[repr(C)]
#[allow(dead_code)]
struct HeifDecodingOptions {
    version: u8,
    ignore_transformations: u8,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawHeifError {
    code: c_int,
    subcode: c_int,
    message: *const c_char,
}

type HeifInitFn = unsafe extern "C" fn(*mut c_void) -> RawHeifError;
type HeifDeinitFn = unsafe extern "C" fn();
type HaveDecoderFn = unsafe extern "C" fn(c_int) -> c_int;
type ContextAllocFn = unsafe extern "C" fn() -> *mut HeifContext;
type ContextFreeFn = unsafe extern "C" fn(*mut HeifContext);
type ContextReadFn =
    unsafe extern "C" fn(*mut HeifContext, *const c_void, usize, *const c_void) -> RawHeifError;
type ContextSetIntFn = unsafe extern "C" fn(*mut HeifContext, c_int);
type GetPrimaryHandleFn =
    unsafe extern "C" fn(*mut HeifContext, *mut *mut HeifImageHandle) -> RawHeifError;
type HandleReleaseFn = unsafe extern "C" fn(*const HeifImageHandle);
type HandleIntFn = unsafe extern "C" fn(*const HeifImageHandle) -> c_int;
type DecodingOptionsAllocFn = unsafe extern "C" fn() -> *mut HeifDecodingOptions;
type DecodingOptionsFreeFn = unsafe extern "C" fn(*mut HeifDecodingOptions);
type DecodeImageFn = unsafe extern "C" fn(
    *const HeifImageHandle,
    *mut *mut HeifImage,
    c_int,
    c_int,
    *const HeifDecodingOptions,
) -> RawHeifError;
type ImageReleaseFn = unsafe extern "C" fn(*const HeifImage);
type ImageChannelIntFn = unsafe extern "C" fn(*const HeifImage, c_int) -> c_int;
type ImageGetPlaneFn = unsafe extern "C" fn(*const HeifImage, c_int, *mut c_int) -> *const u8;

struct Scoped<T, F: FnOnce(T)> {
    value: Option<T>,
    release: Option<F>,
}

impl<T, F: FnOnce(T)> Scoped<T, F> {
    fn new(value: T, release: F) -> Self {
        Self {
            value: Some(value),
            release: Some(release),
        }
    }

    fn get(&self) -> &T {
        self.value
            .as_ref()
            .expect("Scoped value is live until Drop")
    }
}

impl<T, F: FnOnce(T)> Drop for Scoped<T, F> {
    fn drop(&mut self) {
        if let (Some(value), Some(release)) = (self.value.take(), self.release.take()) {
            release(value);
        }
    }
}

struct LibHeif {
    lib: ManuallyDrop<DynLib>,
    initialized: bool,
    deinit: Option<HeifDeinitFn>,
    context_alloc: ContextAllocFn,
    context_free: ContextFreeFn,
    context_read_without_copy: Option<ContextReadFn>,
    context_read_copy: Option<ContextReadFn>,
    context_set_max_decoding_threads: Option<ContextSetIntFn>,
    context_set_max_image_size_limit: Option<ContextSetIntFn>,
    context_get_primary_image_handle: GetPrimaryHandleFn,
    image_handle_release: HandleReleaseFn,
    image_handle_get_width: HandleIntFn,
    image_handle_get_height: HandleIntFn,
    image_handle_get_ispe_width: Option<HandleIntFn>,
    image_handle_get_ispe_height: Option<HandleIntFn>,
    image_handle_has_alpha_channel: HandleIntFn,
    image_handle_is_premultiplied_alpha: Option<HandleIntFn>,
    decoding_options_alloc: Option<DecodingOptionsAllocFn>,
    decoding_options_free: Option<DecodingOptionsFreeFn>,
    decode_image: DecodeImageFn,
    image_release: ImageReleaseFn,
    image_get_width: ImageChannelIntFn,
    image_get_height: ImageChannelIntFn,
    image_get_plane_readonly: ImageGetPlaneFn,
}

impl Drop for LibHeif {
    fn drop(&mut self) {
        if self.initialized {
            let Some(deinit) = self.deinit else {
                // Keep the library resident if `heif_init` succeeded without `heif_deinit`.
                return;
            };
            // SAFETY: `heif_init(NULL)` succeeded when `self` was created and `self` owns it.
            unsafe { deinit() };
        }
        // SAFETY: `self.lib` has not been dropped yet and no resolved symbols outlive `self`.
        unsafe { ManuallyDrop::drop(&mut self.lib) };
    }
}

static LIB: OnceLock<Result<LibHeif, String>> = OnceLock::new();

fn load() -> Result<&'static LibHeif, String> {
    LIB.get_or_init(try_load).as_ref().map_err(Clone::clone)
}

fn try_load() -> Result<LibHeif, String> {
    let mut last_err = String::new();
    for &name in CANDIDATES {
        let lib = match DynLib::open(name) {
            Ok(lib) => lib,
            Err(err) => {
                last_err = err;
                continue;
            }
        };
        match resolve(lib) {
            Ok(table) => return Ok(table),
            Err(err) => last_err = format!("{}: {err}", name.to_string_lossy()),
        }
    }
    Err(last_err)
}

fn error_message(err: RawHeifError) -> String {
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

fn map_error(err: RawHeifError) -> BackendError {
    if err.code == HEIF_ERROR_MEMORY_ALLOCATION_ERROR
        && err.subcode == HEIF_SUBERROR_SECURITY_LIMIT_EXCEEDED
    {
        return BackendError::Fatal(too_large());
    }
    BackendError::Fatal(invalid(&error_message(err)))
}

fn resolve(lib: DynLib) -> Result<LibHeif, String> {
    // SAFETY: Every symbol signature below matches `libheif/heif.h` 1.x C ABI, and `lib` stays
    // alive inside the returned `LibHeif`.
    let (init, deinit, have_decoder, context_read_without_copy, context_read_copy) = unsafe {
        let init: Option<HeifInitFn> = lib.sym_opt(c"heif_init");
        let deinit: Option<HeifDeinitFn> = if init.is_some() {
            lib.sym_opt(c"heif_deinit")
        } else {
            None
        };
        let have_decoder: HaveDecoderFn = lib.sym_req(c"heif_have_decoder_for_format")?;
        let read_no_copy: Option<ContextReadFn> =
            lib.sym_opt(c"heif_context_read_from_memory_without_copy");
        let read_copy: Option<ContextReadFn> = lib.sym_opt(c"heif_context_read_from_memory");
        (init, deinit, have_decoder, read_no_copy, read_copy)
    };
    if context_read_without_copy.is_none() && context_read_copy.is_none() {
        return Err("missing symbol `heif_context_read_from_memory`".into());
    }

    // SAFETY: Every required and optional symbol matches `libheif/heif.h` 1.x C ABI.
    let mut table = unsafe {
        LibHeif {
            context_alloc: lib.sym_req(c"heif_context_alloc")?,
            context_free: lib.sym_req(c"heif_context_free")?,
            context_read_without_copy,
            context_read_copy,
            context_set_max_decoding_threads: lib.sym_opt(c"heif_context_set_max_decoding_threads"),
            context_set_max_image_size_limit: lib
                .sym_opt(c"heif_context_set_maximum_image_size_limit"),
            context_get_primary_image_handle: lib
                .sym_req(c"heif_context_get_primary_image_handle")?,
            image_handle_release: lib.sym_req(c"heif_image_handle_release")?,
            image_handle_get_width: lib.sym_req(c"heif_image_handle_get_width")?,
            image_handle_get_height: lib.sym_req(c"heif_image_handle_get_height")?,
            image_handle_get_ispe_width: lib.sym_opt(c"heif_image_handle_get_ispe_width"),
            image_handle_get_ispe_height: lib.sym_opt(c"heif_image_handle_get_ispe_height"),
            image_handle_has_alpha_channel: lib.sym_req(c"heif_image_handle_has_alpha_channel")?,
            image_handle_is_premultiplied_alpha: lib
                .sym_opt(c"heif_image_handle_is_premultiplied_alpha"),
            decoding_options_alloc: lib.sym_opt(c"heif_decoding_options_alloc"),
            decoding_options_free: lib.sym_opt(c"heif_decoding_options_free"),
            decode_image: lib.sym_req(c"heif_decode_image")?,
            image_release: lib.sym_req(c"heif_image_release")?,
            image_get_width: lib.sym_req(c"heif_image_get_width")?,
            image_get_height: lib.sym_req(c"heif_image_get_height")?,
            image_get_plane_readonly: lib.sym_req(c"heif_image_get_plane_readonly")?,
            lib: ManuallyDrop::new(lib),
            initialized: false,
            deinit,
        }
    };

    if let Some(heif_init) = init {
        // SAFETY: `heif_init(NULL)` initializes libheif's modular decoder plugins (refcounted).
        let err = unsafe { heif_init(ptr::null_mut()) };
        if err.code != HEIF_ERROR_OK {
            return Err(format!("heif_init failed: {}", error_message(err)));
        }
        table.initialized = true;
    }

    // SAFETY: `HEIF_COMPRESSION_AV1` (`4`) is a valid `heif_compression_format` enumerator.
    if unsafe { have_decoder(HEIF_COMPRESSION_AV1) } == 0 {
        return Err("libheif has no AV1 decoder plugin".into());
    }
    Ok(table)
}

fn checked_signed_dims(
    raw_w: c_int,
    raw_h: c_int,
    limits: ImageLimits,
) -> Result<(u32, u32, usize), BackendError> {
    if raw_w <= 0 || raw_h <= 0 {
        return Err(BackendError::Fatal(invalid(
            "image reported non-positive dimensions",
        )));
    }
    checked_rgba_bytes_with(raw_w as usize, raw_h as usize, limits).map_err(BackendError::Fatal)
}

/// Decodes an AVIF still to straight-alpha RGBA8 using runtime-loaded `libheif` 1.x.
pub(super) fn decode_avif(bytes: &[u8], limits: ImageLimits) -> Result<DecodedAvif, BackendError> {
    if bytes.is_empty() {
        return Err(BackendError::Fatal(invalid("empty AVIF input")));
    }
    let lib = load().map_err(BackendError::Unavailable)?;

    // SAFETY: `heif_context_alloc` returns a newly allocated context or NULL on OOM.
    let ctx_ptr = unsafe { (lib.context_alloc)() };
    if ctx_ptr.is_null() {
        return Err(BackendError::Fatal(too_large()));
    }
    let ctx = Scoped::new(ctx_ptr, |p| {
        // SAFETY: `p` was returned non-null by `heif_context_alloc` and is freed once here.
        unsafe { (lib.context_free)(p) };
    });

    if let Some(set_threads) = lib.context_set_max_decoding_threads {
        // SAFETY: `*ctx.get()` is live; `0` decodes on the caller's thread.
        unsafe { set_threads(*ctx.get(), 0) };
    }
    if let Some(set_max_size) = lib.context_set_max_image_size_limit {
        let max_side = limits.max_side().min(c_int::MAX as u32) as c_int;
        // SAFETY: `*ctx.get()` is live and `max_side >= 0`.
        unsafe { set_max_size(*ctx.get(), max_side) };
    }

    let read_err = if let Some(read_no_copy) = lib.context_read_without_copy {
        // SAFETY: `*ctx.get()` is live and `bytes` outlives `ctx` (dropped before return).
        unsafe {
            read_no_copy(
                *ctx.get(),
                bytes.as_ptr().cast::<c_void>(),
                bytes.len(),
                ptr::null(),
            )
        }
    } else if let Some(read_copy) = lib.context_read_copy {
        // SAFETY: `*ctx.get()` is live and `bytes` is valid for `bytes.len()` bytes.
        unsafe {
            read_copy(
                *ctx.get(),
                bytes.as_ptr().cast::<c_void>(),
                bytes.len(),
                ptr::null(),
            )
        }
    } else {
        return Err(BackendError::Unavailable(
            "libheif missing read symbol".into(),
        ));
    };
    if read_err.code != HEIF_ERROR_OK {
        return Err(map_error(read_err));
    }

    let mut handle_ptr: *mut HeifImageHandle = ptr::null_mut();
    // SAFETY: `*ctx.get()` is live and `handle_ptr` is valid writable storage.
    let handle_err =
        unsafe { (lib.context_get_primary_image_handle)(*ctx.get(), &raw mut handle_ptr) };
    if handle_err.code != HEIF_ERROR_OK {
        return Err(map_error(handle_err));
    }
    if handle_ptr.is_null() {
        return Err(BackendError::Fatal(invalid("missing primary image handle")));
    }
    let handle = Scoped::new(handle_ptr, |p| {
        // SAFETY: `p` was returned by `heif_context_get_primary_image_handle` and is released once.
        unsafe { (lib.image_handle_release)(p) };
    });

    if let (Some(get_iw), Some(get_ih)) = (
        lib.image_handle_get_ispe_width,
        lib.image_handle_get_ispe_height,
    ) {
        // SAFETY: `*handle.get()` is a live `heif_image_handle`.
        let (iw, ih) = unsafe { (get_iw(*handle.get()), get_ih(*handle.get())) };
        if iw > 0 && ih > 0 {
            checked_signed_dims(iw, ih, limits)?;
        }
    }

    // SAFETY: `*handle.get()` is a live `heif_image_handle`.
    let (raw_w, raw_h) = unsafe {
        (
            (lib.image_handle_get_width)(*handle.get()),
            (lib.image_handle_get_height)(*handle.get()),
        )
    };
    checked_signed_dims(raw_w, raw_h, limits)?;

    // SAFETY: `*handle.get()` is a live `heif_image_handle`.
    let has_alpha = unsafe { (lib.image_handle_has_alpha_channel)(*handle.get()) } != 0;
    let premultiplied = has_alpha
        && lib
            .image_handle_is_premultiplied_alpha
            .is_some_and(|is_premul| {
                // SAFETY: `*handle.get()` is a live `heif_image_handle`.
                unsafe { is_premul(*handle.get()) != 0 }
            });

    let opts = match (lib.decoding_options_alloc, lib.decoding_options_free) {
        (Some(alloc), Some(free)) => {
            // SAFETY: `heif_decoding_options_alloc` returns a newly allocated options struct or NULL.
            let raw = unsafe { alloc() };
            if raw.is_null() {
                None
            } else {
                // SAFETY: `raw` is a live `heif_decoding_options` (v1+); `ignore_transformations`
                // sits at offset 1 so `avif::rgba_with_limits` applies `irot`/`imir` in `ipma` order.
                unsafe { (&raw mut (*raw).ignore_transformations).write(1) };
                Some(Scoped::new(raw, move |p| {
                    // SAFETY: `p` was allocated by `heif_decoding_options_alloc` and is freed once.
                    unsafe { free(p) };
                }))
            }
        }
        _ => None,
    };
    let (opts_ptr, orientation_applied) = match &opts {
        Some(guard) => (guard.get().cast_const(), false),
        None => (ptr::null(), true),
    };

    let chroma = if has_alpha {
        HEIF_CHROMA_INTERLEAVED_RGBA
    } else {
        HEIF_CHROMA_INTERLEAVED_RGB
    };
    let mut img_ptr: *mut HeifImage = ptr::null_mut();
    // SAFETY: `*handle.get()` is live, `img_ptr` is valid writable storage, and `opts_ptr` is
    // either NULL or a live `heif_decoding_options` struct.
    let dec_err = unsafe {
        (lib.decode_image)(
            *handle.get(),
            &raw mut img_ptr,
            HEIF_COLORSPACE_RGB,
            chroma,
            opts_ptr,
        )
    };
    drop(opts);
    if dec_err.code != HEIF_ERROR_OK {
        return Err(map_error(dec_err));
    }
    if img_ptr.is_null() {
        return Err(BackendError::Fatal(invalid(
            "heif_decode_image returned null image",
        )));
    }
    let img = Scoped::new(img_ptr, |p| {
        // SAFETY: `p` was returned by `heif_decode_image` and is released once here.
        unsafe { (lib.image_release)(p) };
    });

    // SAFETY: `*img.get()` is a live `heif_image`.
    let (dec_w, dec_h) = unsafe {
        (
            (lib.image_get_width)(*img.get(), HEIF_CHANNEL_INTERLEAVED),
            (lib.image_get_height)(*img.get(), HEIF_CHANNEL_INTERLEAVED),
        )
    };
    let (width, height, total_bytes) = checked_signed_dims(dec_w, dec_h, limits)?;

    let mut raw_stride: c_int = 0;
    // SAFETY: `*img.get()` is live and `raw_stride` is valid writable storage.
    let plane_ptr = unsafe {
        (lib.image_get_plane_readonly)(*img.get(), HEIF_CHANNEL_INTERLEAVED, &raw mut raw_stride)
    };
    if plane_ptr.is_null() || raw_stride <= 0 {
        return Err(BackendError::Fatal(invalid(
            "missing interleaved RGB/RGBA plane",
        )));
    }
    let stride = raw_stride as usize;
    let bpp = if has_alpha { 4usize } else { 3usize };
    let row_bytes = (width as usize)
        .checked_mul(bpp)
        .ok_or_else(|| BackendError::Fatal(too_large()))?;
    if stride < row_bytes {
        return Err(BackendError::Fatal(invalid(
            "plane stride smaller than row width",
        )));
    }
    let plane_len = (height as usize - 1)
        .checked_mul(stride)
        .and_then(|n| n.checked_add(row_bytes))
        .ok_or_else(|| BackendError::Fatal(too_large()))?;

    // SAFETY: `plane_ptr` is non-null, belongs to `*img.get()` (alive until `img` drops), and
    // covers `(height - 1) * stride + row_bytes` readable bytes.
    let plane = unsafe { std::slice::from_raw_parts(plane_ptr, plane_len) };

    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(total_bytes)
        .map_err(|_| BackendError::Fatal(too_large()))?;
    if has_alpha {
        for row in 0..height as usize {
            let start = row * stride;
            let dst_start = pixels.len();
            pixels.extend_from_slice(&plane[start..start + row_bytes]);
            if premultiplied {
                unpremultiply_row(&mut pixels[dst_start..]);
            }
        }
    } else {
        for row in 0..height as usize {
            let start = row * stride;
            for rgb in plane[start..start + row_bytes].as_chunks::<3>().0 {
                pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
            }
        }
    }
    Ok(DecodedAvif {
        width,
        height,
        pixels,
        icc_applied: false,
        orientation_applied,
    })
}
