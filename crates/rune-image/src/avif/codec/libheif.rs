//! Fallback AVIF still decoder using `rune-image`'s shared runtime-loaded `libheif` 1.x ABI
//! (`crate::heif::abi`).
//!
//! Used on non-Apple Unix and Windows when `libdav1d` API 7.x is absent (for example distros still
//! shipping `libdav1d.so.6`). Sharing `crate::heif::abi` keeps library loading and `heif_release()`
//! unloading unified under the same read-locked `LibGuard` without enabling HEVC/HEIF reporting
//! when the `heif` Cargo feature is off.
#![allow(unsafe_code)]

use std::ffi::{c_int, c_void};
use std::ptr;

use super::super::limits::too_large;
use super::super::{checked_rgba_bytes_with, unpremultiply_row};
use super::{BackendError, DecodedAvif, invalid};
use crate::ImageLimits;
use crate::heif::HeifError;
use crate::heif::abi::{
    self, HEIF_CHANNEL_INTERLEAVED, HEIF_CHROMA_INTERLEAVED_RGB, HEIF_CHROMA_INTERLEAVED_RGBA,
    HEIF_COLORSPACE_RGB, HEIF_COMPRESSION_AV1, HEIF_ERROR_OK, HeifImage, HeifImageHandle,
};
use crate::heif::guard::ScopedHandle;

fn map_heif_err(err: HeifError) -> BackendError {
    match err {
        HeifError::OverBudget { .. } => BackendError::Fatal(too_large()),
        HeifError::CodecUnavailable(msg) => BackendError::Unavailable(msg),
        other => BackendError::Fatal(other.into()),
    }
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

/// Decodes an AVIF still to straight-alpha RGBA8 using shared runtime-loaded `libheif` 1.x.
pub(super) fn decode_avif(bytes: &[u8], limits: ImageLimits) -> Result<DecodedAvif, BackendError> {
    if bytes.is_empty() {
        return Err(BackendError::Fatal(invalid("empty AVIF input")));
    }
    let lib = abi::load().map_err(map_heif_err)?;
    // SAFETY: `lib` holds a read lock pinning the loaded `libheif` handle, and
    // `HEIF_COMPRESSION_AV1` (`4`) is a valid `heif_compression_format` enumerator.
    if unsafe { (lib.have_decoder_for_format)(HEIF_COMPRESSION_AV1) } == 0 {
        return Err(BackendError::Unavailable(
            "libheif has no AV1 decoder plugin".into(),
        ));
    }

    // SAFETY: `heif_context_alloc` returns a newly allocated context or NULL on OOM.
    let ctx_ptr = unsafe { (lib.context_alloc)() };
    if ctx_ptr.is_null() {
        return Err(BackendError::Fatal(too_large()));
    }
    let ctx = ScopedHandle::new(ctx_ptr, |p| {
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
        return Err(map_heif_err(abi::map_error(read_err)));
    }

    let mut handle_ptr: *mut HeifImageHandle = ptr::null_mut();
    // SAFETY: `*ctx.get()` is live and `handle_ptr` is valid writable storage.
    let handle_err =
        unsafe { (lib.context_get_primary_image_handle)(*ctx.get(), &raw mut handle_ptr) };
    if handle_err.code != HEIF_ERROR_OK {
        return Err(map_heif_err(abi::map_error(handle_err)));
    }
    if handle_ptr.is_null() {
        return Err(BackendError::Fatal(invalid("missing primary image handle")));
    }
    let handle = ScopedHandle::new(handle_ptr, |p| {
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
        && lib.image_handle_is_premultiplied_alpha.is_some_and(|f| {
            // SAFETY: `*handle.get()` is a live `heif_image_handle`.
            unsafe { f(*handle.get()) != 0 }
        });

    let opts = match (lib.decoding_options_alloc, lib.decoding_options_free) {
        (Some(alloc), Some(free)) => {
            // SAFETY: `heif_decoding_options_alloc` returns a newly allocated struct or NULL.
            let raw = unsafe { alloc() };
            if raw.is_null() {
                None
            } else {
                // SAFETY: `raw` is a live `heif_decoding_options` (v1+); `ignore_transformations`
                // sits at offset 1 so `avif::rgba_with_limits` applies `irot`/`imir` in `ipma` order.
                unsafe { (&raw mut (*raw).ignore_transformations).write(1) };
                Some(ScopedHandle::new(raw, move |p| {
                    // SAFETY: `p` was allocated by `heif_decoding_options_alloc` and is freed once.
                    unsafe { free(p) };
                }))
            }
        }
        _ => None,
    };
    let (opts_ptr, orientation_applied) = match &opts {
        Some(guard) => ((*guard.get()).cast_const().cast::<c_void>(), false),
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
        return Err(map_heif_err(abi::map_error(dec_err)));
    }
    if img_ptr.is_null() {
        return Err(BackendError::Fatal(invalid(
            "heif_decode_image returned null image",
        )));
    }
    let img = ScopedHandle::new(img_ptr, |p| {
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
    let height_usize = height as usize;
    let total_span = height_usize
        .checked_mul(stride)
        .filter(|&n| n <= isize::MAX as usize)
        .ok_or_else(|| BackendError::Fatal(too_large()))?;
    let active_span = (height_usize - 1) * stride + row_bytes;
    if active_span > total_span || plane_ptr.addr().checked_add(active_span).is_none() {
        return Err(BackendError::Fatal(too_large()));
    }

    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(total_bytes)
        .map_err(|_| BackendError::Fatal(too_large()))?;
    for row in 0..height_usize {
        // SAFETY: `plane_ptr` is non-null, belongs to `*img.get()` (alive until `img` drops),
        // `row * stride + row_bytes <= active_span <= isize::MAX`, and `libheif` initializes the
        // active `0..row_bytes` bytes of every row `0..height` (row padding is never sliced).
        let src_row = unsafe { std::slice::from_raw_parts(plane_ptr.add(row * stride), row_bytes) };
        if has_alpha {
            let dst_start = pixels.len();
            pixels.extend_from_slice(src_row);
            if premultiplied {
                unpremultiply_row(&mut pixels[dst_start..]);
            }
        } else {
            for rgb in src_row.as_chunks::<3>().0 {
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
