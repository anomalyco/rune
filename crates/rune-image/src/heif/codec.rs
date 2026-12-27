//! Native HEIF/HEIC still decoding driven by runtime-loaded `libheif`.
//!
//! Enforces [`ImageLimits`] before pixel decoding:
//! 1. Rejects empty inputs, zero-pixel budgets, malformed containers, and oversized `ispe`
//!    headers in pure Rust before `dlopen`/`LoadLibraryW` loads `libheif`.
//! 2. Configures single-thread caller execution (`heif_context_set_max_decoding_threads(ctx, 0)`)
//!    and `libheif`'s maximum image size limit (`heif_context_set_maximum_image_size_limit`).
//! 3. Validates both coded `ispe` dimensions (when available) and transformed primary image
//!    dimensions (`heif_image_handle_get_width` / `height`) against `max_side`, `max_pixels`, and
//!    `max_alloc` BEFORE calling `heif_decode_image`.
//! 4. Re-validates decoded plane dimensions and stride before copying into a `try_reserve_exact`
//!    RGBA8 buffer, releasing `heif_image`, `heif_image_handle`, and `heif_context` via RAII
//!    [`ScopedHandle`] drop guards on every exit path.
#![allow(unsafe_code)]

use std::ffi::{c_int, c_void};
use std::ptr;

use super::abi::{
    self, HEIF_CHANNEL_INTERLEAVED, HEIF_CHROMA_INTERLEAVED_RGB, HEIF_CHROMA_INTERLEAVED_RGBA,
    HEIF_COLOR_PROFILE_TYPE_NCLX, HEIF_COLOR_PROFILE_TYPE_PROF, HEIF_COLOR_PROFILE_TYPE_RICC,
    HEIF_COLORSPACE_RGB, HEIF_ERROR_OK, HeifColorProfileNclx, HeifImage, HeifImageHandle, LibHeif,
};
use super::guard::ScopedHandle;
use super::{
    HeifError, checked_handle_dims, checked_plane_len, checked_rgba_bytes_with,
    copy_rgb_rows_to_rgba, copy_rgba_rows,
};
use crate::{ColorGamut, ImageLimits, icc};

#[cfg(test)]
#[path = "codec_tests.rs"]
mod tests;

/// Decodes the primary still image of a HEIF/HEIC container into straight-alpha RGBA8 under `limits`.
pub(super) fn decode_heif(
    bytes: &[u8],
    limits: ImageLimits,
) -> Result<(u32, u32, Vec<u8>, ColorGamut), HeifError> {
    if bytes.is_empty() {
        return Err(HeifError::InvalidInput("empty HEIF input".into()));
    }
    if limits.effective_max_pixels() == 0 {
        return Err(HeifError::OverBudget { width: 0, height: 0 });
    }

    // Pure-Rust bounded header preflight BEFORE `dlopen`/`LoadLibraryW` so malformed containers
    // and over-budget `ispe` headers fail without loading `libheif`.
    crate::header::bmff::heif_parse_with_limits(bytes, limits)?;

    let lib = abi::load()?;

    // SAFETY: `heif_context_alloc` returns a newly allocated context or NULL on OOM.
    let ctx_ptr = unsafe { (lib.context_alloc)() };
    if ctx_ptr.is_null() {
        return Err(HeifError::DecodeFailed("heif_context_alloc returned null".into()));
    }
    let ctx = ScopedHandle::new(ctx_ptr, |ptr| {
        // SAFETY: `ptr` was returned non-null by `heif_context_alloc` and is freed once here.
        unsafe { (lib.context_free)(ptr) };
    });

    if let Some(set_threads) = lib.context_set_max_decoding_threads {
        // SAFETY: `*ctx.get()` is a live `heif_context`; `0` decodes on the caller's thread
        // without spawning a background thread pool.
        unsafe { set_threads(*ctx.get(), 0) };
    }
    if let Some(set_max_size) = lib.context_set_max_image_size_limit {
        let max_side = limits.max_side().min(c_int::MAX as u32) as c_int;
        // SAFETY: `*ctx.get()` is a live `heif_context` and `max_side >= 0`.
        unsafe { set_max_size(*ctx.get(), max_side) };
    }

    let read_err = if let Some(read_no_copy) = lib.context_read_without_copy {
        // SAFETY: `*ctx.get()` is live, `bytes` stays immutable and alive until after `ctx` drops
        // (because `ctx` is declared inside this function and drops before returning), and
        // `options` is NULL for defaults.
        unsafe { read_no_copy(*ctx.get(), bytes.as_ptr().cast::<c_void>(), bytes.len(), ptr::null()) }
    } else if let Some(read_copy) = lib.context_read_copy {
        // SAFETY: `*ctx.get()` is live and `bytes` is valid for `bytes.len()` bytes.
        unsafe { read_copy(*ctx.get(), bytes.as_ptr().cast::<c_void>(), bytes.len(), ptr::null()) }
    } else {
        return Err(HeifError::CodecUnavailable(
            "libheif missing context_read_from_memory symbol".into(),
        ));
    };
    if read_err.code != HEIF_ERROR_OK {
        return Err(abi::map_error(read_err));
    }

    let mut handle_ptr: *mut HeifImageHandle = ptr::null_mut();
    // SAFETY: `*ctx.get()` is live and `&mut handle_ptr` is valid writable storage.
    let handle_err = unsafe { (lib.context_get_primary_image_handle)(*ctx.get(), &mut handle_ptr) };
    if handle_err.code != HEIF_ERROR_OK {
        return Err(abi::map_error(handle_err));
    }
    if handle_ptr.is_null() {
        return Err(HeifError::InvalidInput("missing primary image handle".into()));
    }
    let handle = ScopedHandle::new(handle_ptr, |ptr| {
        // SAFETY: `ptr` was returned by `heif_context_get_primary_image_handle` and is released once.
        unsafe { (lib.image_handle_release)(ptr) };
    });

    // Enforce pre-decode caps on coded `ispe` dimensions first (if exported by libheif >= 1.7)
    // so a hostile `clap` crop cannot hide a huge coded plane behind small display dimensions.
    if let (Some(get_ispe_w), Some(get_ispe_h)) =
        (lib.image_handle_get_ispe_width, lib.image_handle_get_ispe_height)
    {
        // SAFETY: `*handle.get()` is a live `heif_image_handle`.
        let ispe_w = unsafe { get_ispe_w(*handle.get()) };
        // SAFETY: `*handle.get()` is a live `heif_image_handle`.
        let ispe_h = unsafe { get_ispe_h(*handle.get()) };
        if ispe_w > 0 && ispe_h > 0 {
            checked_handle_dims(ispe_w, ispe_h, limits)?;
        }
    }

    // Enforce pre-decode caps on primary transformed dimensions BEFORE calling `heif_decode_image`.
    // SAFETY: `*handle.get()` is a live `heif_image_handle`.
    let raw_w = unsafe { (lib.image_handle_get_width)(*handle.get()) };
    // SAFETY: `*handle.get()` is a live `heif_image_handle`.
    let raw_h = unsafe { (lib.image_handle_get_height)(*handle.get()) };
    checked_handle_dims(raw_w, raw_h, limits)?;

    // SAFETY: `*handle.get()` is a live `heif_image_handle`.
    let has_alpha = unsafe { (lib.image_handle_has_alpha_channel)(*handle.get()) } != 0;
    let premultiplied = has_alpha
        && lib.image_handle_is_premultiplied_alpha.is_some_and(|is_premul| {
            // SAFETY: `*handle.get()` is a live `heif_image_handle`.
            unsafe { is_premul(*handle.get()) != 0 }
        });
    let (icc_profile, cicp_gamut) = read_color_metadata(&lib, *handle.get());

    let chroma = if has_alpha {
        HEIF_CHROMA_INTERLEAVED_RGBA
    } else {
        HEIF_CHROMA_INTERLEAVED_RGB
    };
    let mut img_ptr: *mut HeifImage = ptr::null_mut();
    // SAFETY: `*handle.get()` is live, `&mut img_ptr` is valid writable storage, and NULL options
    // applies container `irot`/`imir` transforms by default.
    let decode_err = unsafe {
        (lib.decode_image)(
            *handle.get(),
            &mut img_ptr,
            HEIF_COLORSPACE_RGB,
            chroma,
            ptr::null(),
        )
    };
    if decode_err.code != HEIF_ERROR_OK {
        return Err(abi::map_error(decode_err));
    }
    if img_ptr.is_null() {
        return Err(HeifError::DecodeFailed("heif_decode_image returned null image".into()));
    }
    let img = ScopedHandle::new(img_ptr, |ptr| {
        // SAFETY: `ptr` was returned by `heif_decode_image` and is released once here.
        unsafe { (lib.image_release)(ptr) };
    });

    // Re-validate actual decoded dimensions before touching plane memory or allocating output.
    // SAFETY: `*img.get()` is a live `heif_image`.
    let dec_w = unsafe { (lib.image_get_width)(*img.get(), HEIF_CHANNEL_INTERLEAVED) };
    // SAFETY: `*img.get()` is a live `heif_image`.
    let dec_h = unsafe { (lib.image_get_height)(*img.get(), HEIF_CHANNEL_INTERLEAVED) };
    let (w, h, _total_bytes) = checked_handle_dims(dec_w, dec_h, limits)?;

    let mut raw_stride: c_int = 0;
    // SAFETY: `*img.get()` is live and `&raw mut raw_stride` is valid writable storage.
    let plane_ptr = unsafe {
        (lib.image_get_plane_readonly)(*img.get(), HEIF_CHANNEL_INTERLEAVED, &raw mut raw_stride)
    };
    if plane_ptr.is_null() || raw_stride <= 0 {
        return Err(HeifError::DecodeFailed("missing interleaved RGB/RGBA plane".into()));
    }
    let stride = raw_stride as usize;

    // SAFETY: `plane_ptr` is non-null, belongs to `*img.get()` (alive until `img` drops), and
    // `libheif` initializes the active `0..w * bpp` bytes of every row `0..h` at stride `stride`
    // (inter-row padding is never sliced).
    let mut rgba = unsafe {
        copy_strided_plane_ptr(plane_ptr, w, h, stride, has_alpha, premultiplied, limits)?
    };

    let gamut = icc::apply_rgba(icc_profile.as_deref(), cicp_gamut, &mut rgba);
    Ok((w, h, rgba, gamut))
}

/// Unpacks a strided interleaved RGB8 or RGBA8 plane from `plane_ptr` into tightly packed
/// straight-alpha RGBA8 under `limits`, slicing each row `0..h` individually so uninitialized
/// inter-row stride padding is never turned into a `&[u8]`.
///
/// # Safety
/// - `plane_ptr` must be valid for reads of `width * bpp` initialized bytes at
///   `plane_ptr.add(row * stride)` for every `row in 0..height`, where `bpp` is `4` when
///   `has_alpha` is `true` and `3` otherwise.
/// - The backing plane memory must not be mutated for the duration of this call.
pub(super) unsafe fn copy_strided_plane_ptr(
    plane_ptr: *const u8,
    width: u32,
    height: u32,
    stride: usize,
    has_alpha: bool,
    premultiplied: bool,
    limits: ImageLimits,
) -> Result<Vec<u8>, HeifError> {
    if plane_ptr.is_null() {
        return Err(HeifError::DecodeFailed("missing interleaved RGB/RGBA plane".into()));
    }
    let (w, h, _total_bytes) = checked_rgba_bytes_with(width, height, limits)?;
    let bpp = if has_alpha { 4usize } else { 3usize };
    let (row_bytes, plane_len) = checked_plane_len(w, h, stride, bpp)?;
    if plane_ptr.addr().checked_add(plane_len).is_none() {
        return Err(HeifError::InvalidInput("plane pointer address overflow".into()));
    }

    // SAFETY: Caller guarantees `plane_ptr` is non-null, immutable for this call, and has
    // `row_bytes` initialized bytes at `plane_ptr.add(row * stride)` for every `row in 0..h`.
    // `checked_plane_len` verified `row * stride + row_bytes <= plane_len <= isize::MAX`, and
    // `plane_ptr.addr().checked_add(plane_len)` verified no address wraparound; inter-row
    // stride padding is never sliced.
    let row_at =
        |row: usize| unsafe { std::slice::from_raw_parts(plane_ptr.add(row * stride), row_bytes) };

    if has_alpha {
        copy_rgba_rows(w, h, premultiplied, limits, row_at)
    } else {
        copy_rgb_rows_to_rgba(w, h, limits, row_at)
    }
}

/// Reads optional embedded ICC (`rICC`/`prof`) or `nclx` colour metadata from `handle`.
///
/// Missing, unsupported, oversized (> `MAX_PROFILE_BYTES`), or unreadable profiles degrade safely
/// to `(None, None)`, matching `rune-image`'s ICC contract.
fn read_color_metadata(
    lib: &LibHeif,
    handle: *const HeifImageHandle,
) -> (Option<Vec<u8>>, Option<ColorGamut>) {
    let Some(get_type) = lib.image_handle_get_color_profile_type else {
        return (None, None);
    };
    // SAFETY: `handle` is a live `heif_image_handle`.
    let kind = unsafe { get_type(handle) };
    match kind {
        HEIF_COLOR_PROFILE_TYPE_RICC | HEIF_COLOR_PROFILE_TYPE_PROF => {
            let (Some(get_size), Some(get_raw)) = (
                lib.image_handle_get_raw_color_profile_size,
                lib.image_handle_get_raw_color_profile,
            ) else {
                return (None, None);
            };
            // SAFETY: `handle` is a live `heif_image_handle`.
            let size = unsafe { get_size(handle) };
            if size == 0 || size > icc::MAX_PROFILE_BYTES {
                return (None, None);
            }
            let mut buf = Vec::new();
            if buf.try_reserve_exact(size).is_err() {
                return (None, None);
            }
            buf.resize(size, 0);
            // SAFETY: `handle` is live and `buf` has `size` writable bytes matching `get_size`.
            let err = unsafe { get_raw(handle, buf.as_mut_ptr().cast::<c_void>()) };
            if err.code == HEIF_ERROR_OK {
                (Some(buf), None)
            } else {
                (None, None)
            }
        }
        HEIF_COLOR_PROFILE_TYPE_NCLX => {
            let (Some(get_nclx), Some(free_nclx)) = (
                lib.image_handle_get_nclx_color_profile,
                lib.nclx_color_profile_free,
            ) else {
                return (None, None);
            };
            let mut nclx_ptr: *mut HeifColorProfileNclx = ptr::null_mut();
            // SAFETY: `handle` is live and `&mut nclx_ptr` is valid writable storage.
            let err = unsafe { get_nclx(handle, &mut nclx_ptr) };
            if err.code != HEIF_ERROR_OK || nclx_ptr.is_null() {
                return (None, None);
            }
            let nclx = ScopedHandle::new(nclx_ptr, |ptr| {
                // SAFETY: `ptr` was allocated by `heif_image_handle_get_nclx_color_profile`.
                unsafe { free_nclx(ptr) };
            });
            let nclx_raw: *const HeifColorProfileNclx = *nclx.get();
            // SAFETY: `nclx_raw` points to a valid `heif_color_profile_nclx` prefix (present in v0/v1).
            let primaries = unsafe { ptr::addr_of!((*nclx_raw).color_primaries).read() };
            // SAFETY: Same live `heif_color_profile_nclx` prefix.
            let transfer =
                unsafe { ptr::addr_of!((*nclx_raw).transfer_characteristics).read() };
            let gamut = match (u8::try_from(primaries), u8::try_from(transfer)) {
                // `libheif` already converts YCbCr -> full-range RGB during `heif_decode_image`.
                (Ok(p), Ok(t)) => icc::cicp_gamut(p, t, 0, true),
                _ => None,
            };
            (None, gamut)
        }
        _ => (None, None),
    }
}