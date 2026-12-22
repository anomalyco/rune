//! Pure-Rust CPU frame unpacking and conversion helpers for Windows Media Foundation camera
//! buffers (`NV12`, `YUY2`, `RGB32`, `ARGB32`), optionally backed by [`PlaneBufferPool`].

use super::MfPixelFormat;
use crate::frame::plane_pool::{FramePoolKey, PlaneBufferPool, PooledByteFrame};
use crate::native_surface::{ByteFrame, ColorInfo, Format, PlaneRecycler};
use std::sync::Arc;

/// Computes the byte offset of scanline 0 inside a 1D-locked `IMFMediaBuffer` of length `buf_len`.
///
/// Positive strides start at byte `0`; negative (bottom-up DIB) strides start at the last row
/// `(height - 1) * |pitch|`.
pub(in crate::camera) fn resolve_1d_scanline0_offset(
    buf_len: usize,
    pitch: i32,
    height: u32,
) -> Option<usize> {
    if height == 0 || pitch == 0 {
        return None;
    }
    if pitch > 0 {
        return (buf_len > 0).then_some(0);
    }
    let abs_pitch = pitch.unsigned_abs() as usize;
    let span = (height as usize - 1).checked_mul(abs_pitch)?;
    (span < buf_len).then_some(span)
}

fn validate_strided_span(
    buf_len: usize,
    scanline0_offset: usize,
    pitch: i32,
    row_bytes: usize,
    height: usize,
) -> Result<usize, String> {
    let abs_pitch = pitch.unsigned_abs() as usize;
    if height == 0 || row_bytes == 0 || abs_pitch < row_bytes {
        return Err("invalid camera frame stride".into());
    }
    let span = (height - 1)
        .checked_mul(abs_pitch)
        .ok_or_else(|| "camera frame stride overflow".to_owned())?;
    if pitch > 0 {
        let last_start = scanline0_offset
            .checked_add(span)
            .ok_or_else(|| "camera frame offset overflow".to_owned())?;
        if last_start
            .checked_add(row_bytes)
            .is_none_or(|end| end > buf_len)
        {
            return Err("camera frame buffer is smaller than expected".into());
        }
    } else {
        if scanline0_offset.checked_sub(span).is_none() {
            return Err("camera frame buffer underflow for negative stride".into());
        }
        if scanline0_offset
            .checked_add(row_bytes)
            .is_none_or(|end| end > buf_len)
        {
            return Err("camera frame buffer is smaller than expected".into());
        }
    }
    Ok(abs_pitch)
}

fn nv12_luma_rows(stride: usize, avail: usize, coded_h: usize, uv_rows: usize) -> Option<usize> {
    if stride == 0 {
        return None;
    }
    let inferred = (u128::from(avail as u64) * 2) / (3 * u128::from(stride as u64));
    let rows = usize::try_from(inferred).ok()?.max(coded_h);
    (rows.checked_add(uv_rows)?.checked_mul(stride)? <= avail).then_some(rows)
}

fn try_reserve_plane(size: usize) -> Result<Vec<u8>, String> {
    let mut buf = Vec::new();
    buf.try_reserve_exact(size)
        .map_err(|_| "camera frame allocation failed".to_owned())?;
    Ok(buf)
}

fn acquire_planes(
    width: u32,
    height: u32,
    format: Format,
    pool: Option<&PlaneBufferPool>,
    sizes: [usize; 2],
) -> Result<([Vec<u8>; 2], Option<Arc<dyn PlaneRecycler>>), String> {
    match pool {
        Some(pool) => {
            let key = FramePoolKey {
                width,
                height,
                format,
            };
            let (planes, recycler) = pool
                .try_acquire(key, sizes)
                .map_err(|_| "camera frame allocation failed".to_owned())?;
            Ok((planes, Some(recycler)))
        }
        None => Ok((
            [try_reserve_plane(sizes[0])?, try_reserve_plane(sizes[1])?],
            None,
        )),
    }
}

fn copy_strided_packed_rows(
    buf: &[u8],
    scanline0_offset: usize,
    pitch: i32,
    width: u32,
    height: u32,
    format: Format,
    pool: Option<&PlaneBufferPool>,
) -> Result<(ByteFrame, Option<Arc<dyn PlaneRecycler>>), String> {
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w
        .checked_mul(4)
        .ok_or_else(|| "camera frame width overflow".to_owned())?;
    let abs_pitch = validate_strided_span(buf.len(), scanline0_offset, pitch, row_bytes, h)?;
    let total = row_bytes
        .checked_mul(h)
        .ok_or_else(|| "camera frame size overflow".to_owned())?;
    let ([mut out, empty], recycler) = acquire_planes(width, height, format, pool, [total, 0])?;
    debug_assert!(out.capacity() >= total);
    out.clear();
    if pitch > 0 && abs_pitch == row_bytes {
        out.extend_from_slice(&buf[scanline0_offset..scanline0_offset + total]);
    } else {
        for row in 0..h {
            let start = if pitch > 0 {
                scanline0_offset + row * abs_pitch
            } else {
                scanline0_offset - row * abs_pitch
            };
            out.extend_from_slice(&buf[start..start + row_bytes]);
        }
    }
    debug_assert_eq!(out.len(), total);
    Ok((
        ByteFrame::new(width, height, format, ColorInfo::default(), [out, empty]),
        recycler,
    ))
}

#[allow(clippy::too_many_arguments)]
fn unpack_nv12(
    buf: &[u8],
    scanline0_offset: usize,
    pitch: i32,
    width: u32,
    height: u32,
    full_range: bool,
    color: ColorInfo,
    pool: Option<&PlaneBufferPool>,
) -> Result<(ByteFrame, Option<Arc<dyn PlaneRecycler>>), String> {
    let w = (width & !1) as usize;
    let h = (height & !1) as usize;
    if w < 2 || h < 2 {
        return Err("NV12 camera frame is smaller than 2x2".into());
    }
    let (coded_w, coded_h) = (width as usize, height as usize);
    let uv_w = coded_w
        .div_ceil(2)
        .checked_mul(2)
        .ok_or_else(|| "camera frame width overflow".to_owned())?;
    let stride = pitch.unsigned_abs() as usize;
    if stride < uv_w {
        return Err("invalid camera frame stride".into());
    }
    let min_uv = coded_h.div_ceil(2);
    let small = || "camera NV12 buffer is smaller than expected".to_owned();
    let (uv_base, uv_rows) = if pitch > 0 {
        let avail = buf
            .len()
            .checked_sub(scanline0_offset)
            .ok_or_else(|| "camera NV12 scanline offset out of range".to_owned())?;
        let rows = nv12_luma_rows(stride, avail, coded_h, min_uv).ok_or_else(small)?;
        let uv_off = rows.checked_mul(stride).ok_or_else(small)?;
        let uv_base = scanline0_offset.checked_add(uv_off).ok_or_else(small)?;
        (uv_base, min_uv)
    } else {
        // Bottom-up MF buffer: `scanline0_offset` is visual row 0 (highest-addressed Y row),
        // and the UV plane begins immediately above it at `scanline0_offset + stride`.
        validate_strided_span(buf.len(), scanline0_offset, pitch, uv_w, coded_h)?;
        let uv_base = scanline0_offset.checked_add(stride).ok_or_else(small)?;
        let uv_rows = nv12_luma_rows(stride, buf.len(), coded_h, min_uv)
            .filter(|&r| (r - 1).checked_mul(stride) == Some(scanline0_offset))
            .map_or(min_uv, |r| r.div_ceil(2));
        let uv_bytes = uv_rows.checked_mul(stride).ok_or_else(small)?;
        if uv_base
            .checked_add(uv_bytes)
            .is_none_or(|end| end > buf.len())
        {
            return Err(small());
        }
        (uv_base, uv_rows)
    };
    let luma_len = w
        .checked_mul(h)
        .ok_or_else(|| "camera frame size overflow".to_owned())?;
    let chroma_len = luma_len / 2;
    let fmt = if full_range {
        Format::Nv12Full
    } else {
        Format::Nv12Video
    };
    let ([mut luma, mut chroma], recycler) =
        acquire_planes(w as u32, h as u32, fmt, pool, [luma_len, chroma_len])?;
    debug_assert!(luma.capacity() >= luma_len);
    debug_assert!(chroma.capacity() >= chroma_len);
    luma.clear();
    chroma.clear();
    if pitch > 0 && stride == w {
        luma.extend_from_slice(&buf[scanline0_offset..scanline0_offset + luma_len]);
        chroma.extend_from_slice(&buf[uv_base..uv_base + chroma_len]);
    } else {
        for row in 0..h {
            let start = if pitch > 0 {
                scanline0_offset + row * stride
            } else {
                scanline0_offset - row * stride
            };
            luma.extend_from_slice(&buf[start..start + w]);
        }
        for row in 0..(h / 2) {
            let row_idx = if pitch > 0 { row } else { uv_rows - 1 - row };
            let start = uv_base + row_idx * stride;
            chroma.extend_from_slice(&buf[start..start + w]);
        }
    }
    debug_assert_eq!(luma.len(), luma_len);
    debug_assert_eq!(chroma.len(), chroma_len);
    Ok((
        ByteFrame::new(w as u32, h as u32, fmt, color, [luma, chroma]),
        recycler,
    ))
}

#[allow(clippy::too_many_arguments)]
fn convert_yuy2_to_nv12(
    buf: &[u8],
    scanline0_offset: usize,
    pitch: i32,
    width: u32,
    height: u32,
    full_range: bool,
    color: ColorInfo,
    pool: Option<&PlaneBufferPool>,
) -> Result<(ByteFrame, Option<Arc<dyn PlaneRecycler>>), String> {
    let w = (width & !1) as usize;
    let h = (height & !1) as usize;
    if w < 2 || h < 2 {
        return Err("YUY2 camera frame is smaller than 2x2".into());
    }
    let row_bytes = w
        .checked_mul(2)
        .ok_or_else(|| "camera frame width overflow".to_owned())?;
    let abs_pitch = validate_strided_span(buf.len(), scanline0_offset, pitch, row_bytes, h)?;
    let luma_len = w
        .checked_mul(h)
        .ok_or_else(|| "camera frame size overflow".to_owned())?;
    let chroma_len = luma_len / 2;
    let fmt = if full_range {
        Format::Nv12Full
    } else {
        Format::Nv12Video
    };
    let ([mut luma, mut chroma], recycler) =
        acquire_planes(w as u32, h as u32, fmt, pool, [luma_len, chroma_len])?;
    debug_assert!(luma.capacity() >= luma_len);
    debug_assert!(chroma.capacity() >= chroma_len);
    luma.clear();
    chroma.clear();
    let row_start = |row: usize| -> usize {
        if pitch > 0 {
            scanline0_offset + row * abs_pitch
        } else {
            scanline0_offset - row * abs_pitch
        }
    };
    for pair in 0..(h / 2) {
        let r0_off = row_start(pair * 2);
        let r1_off = row_start(pair * 2 + 1);
        let r0 = &buf[r0_off..r0_off + row_bytes];
        let r1 = &buf[r1_off..r1_off + row_bytes];
        for px in r0.chunks_exact(4) {
            luma.push(px[0]);
            luma.push(px[2]);
        }
        for px in r1.chunks_exact(4) {
            luma.push(px[0]);
            luma.push(px[2]);
        }
        for (p0, p1) in r0.chunks_exact(4).zip(r1.chunks_exact(4)) {
            chroma.push(((u16::from(p0[1]) + u16::from(p1[1]) + 1) >> 1) as u8);
            chroma.push(((u16::from(p0[3]) + u16::from(p1[3]) + 1) >> 1) as u8);
        }
    }
    debug_assert_eq!(luma.len(), luma_len);
    debug_assert_eq!(chroma.len(), chroma_len);
    Ok((
        ByteFrame::new(w as u32, h as u32, fmt, color, [luma, chroma]),
        recycler,
    ))
}

#[allow(clippy::too_many_arguments)]
fn unpack_cpu_frame_inner(
    pixel: MfPixelFormat,
    buf: &[u8],
    scanline0_offset: usize,
    pitch: i32,
    width: u32,
    height: u32,
    full_range: bool,
    color: ColorInfo,
    pool: Option<&PlaneBufferPool>,
) -> Result<(ByteFrame, Option<Arc<dyn PlaneRecycler>>), String> {
    match pixel {
        MfPixelFormat::Nv12 => unpack_nv12(
            buf,
            scanline0_offset,
            pitch,
            width,
            height,
            full_range,
            color,
            pool,
        ),
        MfPixelFormat::Yuy2 => convert_yuy2_to_nv12(
            buf,
            scanline0_offset,
            pitch,
            width,
            height,
            full_range,
            color,
            pool,
        ),
        MfPixelFormat::Rgb32 => copy_strided_packed_rows(
            buf,
            scanline0_offset,
            pitch,
            width,
            height,
            Format::Bgrx,
            pool,
        ),
        MfPixelFormat::Argb32 => copy_strided_packed_rows(
            buf,
            scanline0_offset,
            pitch,
            width,
            height,
            Format::Bgra,
            pool,
        ),
    }
}

/// Unpacks or converts a locked CPU Media Foundation video frame into a tightly packed
/// [`ByteFrame`].
#[allow(clippy::too_many_arguments)]
pub(in crate::camera) fn unpack_cpu_frame(
    pixel: MfPixelFormat,
    buf: &[u8],
    scanline0_offset: usize,
    pitch: i32,
    width: u32,
    height: u32,
    full_range: bool,
    color: ColorInfo,
) -> Result<ByteFrame, String> {
    let (frame, _recycler) = unpack_cpu_frame_inner(
        pixel,
        buf,
        scanline0_offset,
        pitch,
        width,
        height,
        full_range,
        color,
        None,
    )?;
    Ok(frame)
}

/// Unpacks or converts a locked CPU Media Foundation video frame into a tightly packed
/// [`PooledByteFrame`] backed by `pool` so its plane allocations return to `pool` once the last
/// consumer drops.
///
/// Validates all dimensions, strides, and plane bounds before acquiring or clearing any pooled
/// buffers, so malformed frames never perturb the pool.
#[allow(clippy::too_many_arguments)]
pub(in crate::camera) fn unpack_cpu_frame_pooled(
    pixel: MfPixelFormat,
    buf: &[u8],
    scanline0_offset: usize,
    pitch: i32,
    width: u32,
    height: u32,
    full_range: bool,
    color: ColorInfo,
    pool: &PlaneBufferPool,
) -> Result<PooledByteFrame, String> {
    let (frame, recycler) = unpack_cpu_frame_inner(
        pixel,
        buf,
        scanline0_offset,
        pitch,
        width,
        height,
        full_range,
        color,
        Some(pool),
    )?;
    Ok(PooledByteFrame::new(
        frame,
        recycler.expect("pool always supplies a recycler"),
    ))
}
