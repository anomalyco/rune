//! Android CPU rendering fallback presenting `CpuPainter` frames via `ANativeWindow`.
//!
//! `CpuPainter` rasterizes premultiplied sRGB `Bgra8` pixels (`[B, G, R, A]`), whereas Android's
//! `ANativeWindow` `WINDOW_FORMAT_RGBA_8888` expects premultiplied `[R, G, B, A]`. The pure layout
//! validator and row-stride-aware swizzle helper live outside `mod native` so they compile and run
//! in host unit tests on every target (with or without `cpu-boot`).

use std::ffi::c_void;
use std::fmt;
use std::mem::{MaybeUninit, offset_of, size_of};

/// Android NDK `WINDOW_FORMAT_RGBA_8888` / `AHARDWAREBUFFER_FORMAT_R8G8B8A8_UNORM`.
pub(crate) const WINDOW_FORMAT_RGBA_8888: i32 = 1;
/// Android NDK `WINDOW_FORMAT_RGBX_8888` / `AHARDWAREBUFFER_FORMAT_R8G8B8X8_UNORM`.
pub(crate) const WINDOW_FORMAT_RGBX_8888: i32 = 2;
/// Upper bound on CPU fallback backing dimensions (matches common Android texture limits).
pub(crate) const MAX_CPU_SURFACE_DIM: u32 = 8192;

/// Android NDK `ANativeWindow_Buffer` (`<android/native_window.h>`, API 9+).
#[repr(C)]
#[derive(Clone, Copy)]
#[cfg_attr(
    not(all(target_os = "android", feature = "cpu-boot")),
    allow(dead_code)
)]
pub(crate) struct ANativeWindowBuffer {
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) stride: i32,
    pub(crate) format: i32,
    pub(crate) bits: *mut c_void,
    pub(crate) reserved: [u32; 6],
}

#[cfg(all(target_os = "android", feature = "cpu-boot"))]
impl ANativeWindowBuffer {
    #[inline]
    fn zeroed() -> Self {
        Self {
            width: 0,
            height: 0,
            stride: 0,
            format: 0,
            bits: std::ptr::null_mut(),
            reserved: [0; 6],
        }
    }
}

/// Android NDK `ARect` (`<android/rect.h>`, API 9+).
#[repr(C)]
#[derive(Clone, Copy, Default)]
#[cfg(all(target_os = "android", feature = "cpu-boot"))]
#[allow(dead_code)]
struct ARect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

const _: () = assert!(offset_of!(ANativeWindowBuffer, width) == 0);
const _: () = assert!(offset_of!(ANativeWindowBuffer, height) == 4);
const _: () = assert!(offset_of!(ANativeWindowBuffer, stride) == 8);
const _: () = assert!(offset_of!(ANativeWindowBuffer, format) == 12);
const _: () = assert!(offset_of!(ANativeWindowBuffer, bits) == 16);
const _: () = assert!(offset_of!(ANativeWindowBuffer, reserved) == 16 + size_of::<*mut c_void>());
const _: () = assert!(size_of::<ANativeWindowBuffer>() == 16 + size_of::<*mut c_void>() + 24);

/// Validation failure when inspecting a locked `ANativeWindow_Buffer` or pixel slices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CopyPixelsError {
    NullBits,
    ZeroDimensions,
    StrideSmallerThanWidth,
    Overflow,
    UnsupportedFormat(i32),
    SourceTooSmall,
    #[cfg_attr(not(test), allow(dead_code))]
    DestinationTooSmall,
}

impl fmt::Display for CopyPixelsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NullBits => f.write_str("ANativeWindow_lock returned null bits pointer"),
            Self::ZeroDimensions => {
                f.write_str("ANativeWindow buffer has zero or negative dimensions")
            }
            Self::StrideSmallerThanWidth => {
                f.write_str("ANativeWindow buffer stride is smaller than width")
            }
            Self::Overflow => f.write_str("ANativeWindow buffer byte size overflowed"),
            Self::UnsupportedFormat(fmt_id) => {
                write!(
                    f,
                    "ANativeWindow buffer returned unsupported pixel format {fmt_id}"
                )
            }
            Self::SourceTooSmall => f.write_str("CPU pixel buffer is smaller than expected"),
            Self::DestinationTooSmall => f.write_str("destination buffer is smaller than expected"),
        }
    }
}

/// Verified, overflow-checked byte geometry for copying a tightly packed BGRA8 frame into a
/// locked `ANativeWindow_Buffer`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CheckedBufferLayout {
    pub(crate) copy_width: u32,
    pub(crate) copy_height: u32,
    pub(crate) src_stride_bytes: usize,
    pub(crate) dst_stride_bytes: usize,
    pub(crate) copy_row_bytes: usize,
    pub(crate) dst_width_bytes: usize,
    pub(crate) dst_height: u32,
    pub(crate) dst_total_bytes: usize,
    pub(crate) src_total_bytes: usize,
}

/// Validates locked `ANativeWindow_Buffer` dimensions, stride, format, nullability, and checked
/// byte lengths against `max_bytes`.
pub(crate) fn validate_buffer_layout_with_limit(
    src_w: u32,
    src_h: u32,
    dst_w: i32,
    dst_h: i32,
    dst_stride_px: i32,
    bits_is_null: bool,
    format: i32,
    max_bytes: usize,
) -> Result<CheckedBufferLayout, CopyPixelsError> {
    if bits_is_null {
        return Err(CopyPixelsError::NullBits);
    }
    if format != WINDOW_FORMAT_RGBA_8888 && format != WINDOW_FORMAT_RGBX_8888 {
        return Err(CopyPixelsError::UnsupportedFormat(format));
    }
    if src_w == 0 || src_h == 0 || dst_w <= 0 || dst_h <= 0 {
        return Err(CopyPixelsError::ZeroDimensions);
    }
    if dst_stride_px < dst_w {
        return Err(CopyPixelsError::StrideSmallerThanWidth);
    }
    let dst_w_u = dst_w as u32;
    let dst_h_u = dst_h as u32;
    let stride_u = dst_stride_px as u32;

    let checked_bytes = |pixels: u32| -> Result<usize, CopyPixelsError> {
        usize::try_from(pixels)
            .ok()
            .and_then(|n| n.checked_mul(4))
            .ok_or(CopyPixelsError::Overflow)
    };
    let checked_area = |rows: u32, row_bytes: usize| -> Result<usize, CopyPixelsError> {
        let total = usize::try_from(rows)
            .ok()
            .and_then(|r| r.checked_mul(row_bytes))
            .ok_or(CopyPixelsError::Overflow)?;
        if total > max_bytes {
            return Err(CopyPixelsError::Overflow);
        }
        Ok(total)
    };

    let src_stride_bytes = checked_bytes(src_w)?;
    let src_total_bytes = checked_area(src_h, src_stride_bytes)?;
    let dst_width_bytes = checked_bytes(dst_w_u)?;
    let dst_stride_bytes = checked_bytes(stride_u)?;
    let dst_total_bytes = checked_area(dst_h_u, dst_stride_bytes)?;

    let copy_width = src_w.min(dst_w_u);
    let copy_height = src_h.min(dst_h_u);
    let copy_row_bytes = checked_bytes(copy_width)?;

    Ok(CheckedBufferLayout {
        copy_width,
        copy_height,
        src_stride_bytes,
        dst_stride_bytes,
        copy_row_bytes,
        dst_width_bytes,
        dst_height: dst_h_u,
        dst_total_bytes,
        src_total_bytes,
    })
}

/// Validates locked `ANativeWindow_Buffer` layout against `isize::MAX` (required by
/// `std::slice::from_raw_parts_mut`).
#[inline]
pub(crate) fn validate_buffer_layout(
    src_w: u32,
    src_h: u32,
    dst_w: i32,
    dst_h: i32,
    dst_stride_px: i32,
    bits_is_null: bool,
    format: i32,
) -> Result<CheckedBufferLayout, CopyPixelsError> {
    validate_buffer_layout_with_limit(
        src_w,
        src_h,
        dst_w,
        dst_h,
        dst_stride_px,
        bits_is_null,
        format,
        isize::MAX as usize,
    )
}

#[inline]
fn fill_uncovered(slice: &mut [MaybeUninit<u8>], opaque: bool) {
    if opaque {
        for px in slice.chunks_exact_mut(4) {
            px[0].write(0);
            px[1].write(0);
            px[2].write(0);
            px[3].write(0xff);
        }
    } else {
        slice.fill(MaybeUninit::new(0));
    }
}

/// Copies and swizzles a tightly packed premultiplied BGRA8 image into a validated strided RGBA8
/// destination buffer without reading from `dst` or touching row-stride padding beyond
/// `dst_width_bytes`.
pub(crate) fn copy_bgra_to_rgba_checked(
    src: &[u8],
    dst: &mut [MaybeUninit<u8>],
    layout: CheckedBufferLayout,
    opaque: bool,
) {
    let copy_h = layout.copy_height as usize;
    let dst_h = layout.dst_height as usize;
    for y in 0..copy_h {
        let src_start = y * layout.src_stride_bytes;
        let dst_start = y * layout.dst_stride_bytes;
        let src_row = &src[src_start..src_start + layout.copy_row_bytes];
        let dst_row = &mut dst[dst_start..dst_start + layout.copy_row_bytes];
        if opaque {
            for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                d[0].write(s[2]);
                d[1].write(s[1]);
                d[2].write(s[0]);
                d[3].write(0xff);
            }
        } else {
            for (s, d) in src_row.chunks_exact(4).zip(dst_row.chunks_exact_mut(4)) {
                d[0].write(s[2]);
                d[1].write(s[1]);
                d[2].write(s[0]);
                d[3].write(s[3]);
            }
        }
        if layout.copy_row_bytes < layout.dst_width_bytes {
            fill_uncovered(
                &mut dst[dst_start + layout.copy_row_bytes..dst_start + layout.dst_width_bytes],
                opaque,
            );
        }
    }
    for y in copy_h..dst_h {
        let dst_start = y * layout.dst_stride_bytes;
        fill_uncovered(
            &mut dst[dst_start..dst_start + layout.dst_width_bytes],
            opaque,
        );
    }
}

/// Safe host-testable wrapper validating `src` and `dst` lengths and copying tightly packed BGRA8
/// pixels into a possibly uninitialized strided RGBA8 buffer.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn copy_bgra_to_rgba_strided(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    dst: &mut [MaybeUninit<u8>],
    dst_w: i32,
    dst_h: i32,
    dst_stride_px: i32,
    opaque: bool,
) -> Result<(u32, u32), CopyPixelsError> {
    let layout = validate_buffer_layout(
        src_w,
        src_h,
        dst_w,
        dst_h,
        dst_stride_px,
        false,
        WINDOW_FORMAT_RGBA_8888,
    )?;
    if src.len() < layout.src_total_bytes {
        return Err(CopyPixelsError::SourceTooSmall);
    }
    if dst.len() < layout.dst_total_bytes {
        return Err(CopyPixelsError::DestinationTooSmall);
    }
    copy_bgra_to_rgba_checked(src, dst, layout, opaque);
    Ok((layout.copy_width, layout.copy_height))
}

/// Sanitizes an Android logical viewport and display scale into clamped CPU backing dimensions,
/// matching logical size, clamped scale, and `suspended` flag (when width or height is non-positive
/// or non-finite).
pub(crate) fn sanitize_cpu_surface_size(
    viewport: (f32, f32),
    scale: f32,
) -> ((u32, u32), (f32, f32), f32, bool) {
    let suspended = !viewport.0.is_finite()
        || !viewport.1.is_finite()
        || viewport.0 <= 0.0
        || viewport.1 <= 0.0;
    let scale = if scale.is_finite() && scale > 1.0 {
        scale
    } else {
        1.0
    };
    let safe_w = if viewport.0.is_finite() {
        viewport.0.max(1.0)
    } else {
        1.0
    };
    let safe_h = if viewport.1.is_finite() {
        viewport.1.max(1.0)
    } else {
        1.0
    };
    let px_w = ((safe_w * scale).round() as u32).clamp(1, MAX_CPU_SURFACE_DIM);
    let px_h = ((safe_h * scale).round() as u32).clamp(1, MAX_CPU_SURFACE_DIM);
    let logical = (px_w as f32 / scale, px_h as f32 / scale);
    ((px_w, px_h), logical, scale, suspended)
}

#[cfg(all(target_os = "android", feature = "cpu-boot"))]
mod native;

#[cfg(all(target_os = "android", feature = "cpu-boot"))]
pub(crate) use native::CpuSurface;

#[cfg(test)]
#[path = "cpu_tests.rs"]
mod tests;
