//! Pure-Rust eligibility and bounds validation for uploading read-mapped GStreamer system-memory
//! video buffers directly via [`crate::native_surface::MappedByteFrame`] without an intermediate
//! CPU copy on the `rune-gst-player` worker thread.

#![forbid(unsafe_code)]

use super::caps::{GstPixelFormat, MAX_VIDEO_DIM, NegotiatedCaps, PlaneLayout, check_plane_bounds};
use crate::native_surface::{Format, MappedPlane};

/// Returns `Ok(Some((format, planes)))` when a mapped system-memory GStreamer buffer can be
/// uploaded directly with its native plane offsets and row strides (no CPU copy or channel
/// swizzle), `Ok(None)` when the caller must fall back to `unpack_video_frame_pooled` (`RGBA`
/// channel swap or odd-dimension `NV12` conversion), and `Err` on invalid dimensions or bounds.
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub(super) fn mapped_frame_spec(
    caps: &NegotiatedCaps,
    buf_len: usize,
    planes: &[PlaneLayout],
) -> Result<Option<(Format, [MappedPlane; 2])>, String> {
    if caps.width == 0 || caps.height == 0 {
        return Err("decoded video frame has zero dimensions".into());
    }
    if caps.width > MAX_VIDEO_DIM || caps.height > MAX_VIDEO_DIM {
        return Err(format!("decoded video frame {}x{} exceeds limit", caps.width, caps.height));
    }
    let w = caps.width as usize;
    let h = caps.height as usize;
    let to_mapped = |p: &PlaneLayout| MappedPlane { offset: p.offset, stride: p.stride };

    match caps.format {
        GstPixelFormat::Bgra | GstPixelFormat::Bgrx | GstPixelFormat::Rgbx => {
            let p0 = planes.first().ok_or_else(|| "missing packed RGB plane layout".to_owned())?;
            let row_bytes = w.checked_mul(4).ok_or_else(|| "RGB row overflow".to_owned())?;
            check_plane_bounds(buf_len, p0, row_bytes, h)?;
            let format = match caps.format {
                GstPixelFormat::Bgra => Format::Bgra,
                GstPixelFormat::Bgrx => Format::Bgrx,
                _ => Format::Rgbx,
            };
            Ok(Some((format, [to_mapped(p0), MappedPlane::default()])))
        }
        GstPixelFormat::Rgba => Ok(None),
        GstPixelFormat::P010 => {
            let p0 = planes.first().ok_or_else(|| "missing P010 Y plane layout".to_owned())?;
            let p1 = planes.get(1).ok_or_else(|| "missing P010 UV plane layout".to_owned())?;
            if (caps.width & 1) != 0 || (caps.height & 1) != 0 {
                return Err("odd-dimension P010 video frame is not supported".into());
            }
            let row_bytes = w.checked_mul(2).ok_or_else(|| "P010 row overflow".to_owned())?;
            check_plane_bounds(buf_len, p0, row_bytes, h)?;
            check_plane_bounds(buf_len, p1, row_bytes, h / 2)?;
            let format = if caps.full_range { Format::P010Full } else { Format::P010Video };
            Ok(Some((format, [to_mapped(p0), to_mapped(p1)])))
        }
        GstPixelFormat::Nv12 => {
            if (caps.width & 1) != 0 || (caps.height & 1) != 0 {
                return Ok(None);
            }
            let p0 = planes.first().ok_or_else(|| "missing NV12 Y plane layout".to_owned())?;
            let p1 = planes.get(1).ok_or_else(|| "missing NV12 UV plane layout".to_owned())?;
            check_plane_bounds(buf_len, p0, w, h)?;
            check_plane_bounds(buf_len, p1, w, h / 2)?;
            let format = if caps.full_range { Format::Nv12Full } else { Format::Nv12Video };
            Ok(Some((format, [to_mapped(p0), to_mapped(p1)])))
        }
    }
}
