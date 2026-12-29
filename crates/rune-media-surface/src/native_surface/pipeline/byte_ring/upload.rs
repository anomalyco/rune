//! Plane format mapping, 4:2:0 dirty-rectangle alignment, texture creation, and staged / direct
//! sub-rectangle uploads for [`super::ByteRingPool`].

#[cfg(test)]
use super::super::super::ByteFrame;
use super::super::super::{ByteFrameDelta, BytePlanesRef, Format};
use super::super::descriptor;
use super::FrameDelta;
use std::collections::VecDeque;

pub(super) enum UploadPlan<'a> {
    None,
    Full,
    SubRects {
        first: &'a [[u32; 4]],
        second: &'a [[u32; 4]],
        third: &'a [[u32; 4]],
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::native_surface::pipeline) struct BytePlaneLayout {
    pub(in crate::native_surface::pipeline) formats: [rune_gpu::TextureFormat; 2],
    pub(in crate::native_surface::pipeline) biplanar: bool,
    pub(in crate::native_surface::pipeline) transform: rune_staging::RowTransform,
}

#[inline]
pub(in crate::native_surface::pipeline) fn byte_plane_formats(format: Format) -> BytePlaneLayout {
    match format {
        Format::Bgra => {
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-surface"))]
            {
                BytePlaneLayout {
                    formats: [
                        rune_gpu::TextureFormat::Rgba8Unorm,
                        rune_gpu::TextureFormat::Rgba8Unorm,
                    ],
                    biplanar: false,
                    transform: rune_staging::RowTransform::SwapRb,
                }
            }
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-surface")))]
            {
                BytePlaneLayout {
                    formats: [
                        rune_gpu::TextureFormat::Bgra8Unorm,
                        rune_gpu::TextureFormat::Bgra8Unorm,
                    ],
                    biplanar: false,
                    transform: rune_staging::RowTransform::Copy,
                }
            }
        }
        Format::Rgbx => BytePlaneLayout {
            formats: [
                rune_gpu::TextureFormat::Rgba8Unorm,
                rune_gpu::TextureFormat::Rgba8Unorm,
            ],
            biplanar: false,
            transform: rune_staging::RowTransform::ForceOpaqueAlpha,
        },
        Format::Bgrx => {
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-surface"))]
            {
                BytePlaneLayout {
                    formats: [
                        rune_gpu::TextureFormat::Rgba8Unorm,
                        rune_gpu::TextureFormat::Rgba8Unorm,
                    ],
                    biplanar: false,
                    transform: rune_staging::RowTransform::SwapRbForceOpaqueAlpha,
                }
            }
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-surface")))]
            {
                BytePlaneLayout {
                    formats: [
                        rune_gpu::TextureFormat::Bgra8Unorm,
                        rune_gpu::TextureFormat::Bgra8Unorm,
                    ],
                    biplanar: false,
                    transform: rune_staging::RowTransform::ForceOpaqueAlpha,
                }
            }
        }
        Format::Rgba16Float => BytePlaneLayout {
            formats: [
                rune_gpu::TextureFormat::Rgba16Float,
                rune_gpu::TextureFormat::Rgba16Float,
            ],
            biplanar: false,
            transform: rune_staging::RowTransform::Copy,
        },
        Format::Nv12Video | Format::Nv12Full => BytePlaneLayout {
            formats: [rune_gpu::TextureFormat::R8Unorm, rune_gpu::TextureFormat::Rg8Unorm],
            biplanar: true,
            transform: rune_staging::RowTransform::Copy,
        },
        Format::P010Video | Format::P010Full => BytePlaneLayout {
            formats: [
                rune_gpu::TextureFormat::R16Unorm,
                rune_gpu::TextureFormat::Rg16Unorm,
            ],
            biplanar: true,
            transform: rune_staging::RowTransform::Copy,
        },
        Format::AyuvVideo | Format::AyuvFull => BytePlaneLayout {
            formats: [
                rune_gpu::TextureFormat::Rgba8Unorm,
                rune_gpu::TextureFormat::Rgba8Unorm,
            ],
            biplanar: false,
            transform: rune_staging::RowTransform::Copy,
        },
        Format::Y410Video | Format::Y410Full => BytePlaneLayout {
            formats: [
                rune_gpu::TextureFormat::Rgb10a2Unorm,
                rune_gpu::TextureFormat::Rgb10a2Unorm,
            ],
            biplanar: false,
            transform: rune_staging::RowTransform::Copy,
        },
    }
}

#[inline]
pub(super) fn byte_slot_residency(textures: &[rune_gpu::Texture; 2]) -> (u64, u32) {
    let tex_bytes = |t: &rune_gpu::Texture| {
        let bpp = u64::from(t.format().block_copy_size(None).unwrap_or(4));
        u64::from(t.width())
            .saturating_mul(u64::from(t.height()))
            .saturating_mul(bpp)
    };
    let b0 = tex_bytes(&textures[0]);
    if textures[0] == textures[1] {
        (b0, 1)
    } else {
        (b0.saturating_add(tex_bytes(&textures[1])), 2)
    }
}

#[inline]
pub(in crate::native_surface::pipeline) fn clamp_dirty_rect(
    rect: [u32; 4],
    width: u32,
    height: u32,
    biplanar: bool,
) -> Option<[u32; 4]> {
    let mut x0 = rect[0].min(width);
    let mut y0 = rect[1].min(height);
    let mut x1 = x0.saturating_add(rect[2]).min(width);
    let mut y1 = y0.saturating_add(rect[3]).min(height);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    if biplanar {
        // Align 4:2:0 sub-uploads and screen damage outward to 2x2 macro-pixel boundaries so luma
        // and shared chroma texels update coherently.
        x0 &= !1;
        y0 &= !1;
        x1 = (x1.saturating_add(1) & !1).min(width);
        y1 = (y1.saturating_add(1) & !1).min(height);
    }
    (x1 > x0 && y1 > y0).then_some([x0, y0, x1 - x0, y1 - y0])
}

/// Conservative row-pitch ceiling (in texels) for the unstaged `Queue::write_texture`
/// direct-pitch fast path.
///
/// Matches [`crate::frame::MAX_FRAME_DIMENSION`] (16,384 texels — `65_536` bytes for 4-byte
/// formats) and Metal's reported `max_texture_dimension_2d`, keeping `sourceBytesPerRow` bounded
/// on Metal's blit path and avoiding oversized padded upload allocations on Metal and Vulkan
/// (DX12 always repacks rows inside `Queue::write_texture`, and WebGPU accepts any `u32`
/// `bytes_per_row >= width * bpp`). Wider or unaligned strides pack tightly into `scratch`.
const MAX_DIRECT_PITCH_TEXELS: usize = crate::frame::MAX_FRAME_DIMENSION as usize;

/// Maximum tightly packed strip size (`256 KiB`) when `write_plane_rect` packs strided or
/// pixel-transformed rows through `ByteRingPool::scratch`. Matches `ByteRingPool::upload_frame`'s
/// `256 KiB` shrink ceiling so steady frames reuse `scratch` without shrinking every frame.
const DIRECT_STRIP_BYTES: usize = 256 * 1024;

/// Reserves exact capacity for the largest strip in an upload without triggering `Vec::reserve`'s
/// geometric doubling, which could push `scratch` past `DIRECT_STRIP_BYTES` (`256 KiB`) and trip
/// `ByteRingPool::upload_frame`'s shrink-to-`64 KiB` path on consecutive growing uploads.
#[inline]
fn reserve_strip_scratch(scratch: &mut Vec<u8>, max_strip_bytes: usize) {
    if scratch.capacity() < max_strip_bytes {
        scratch.clear();
        scratch.reserve_exact(max_strip_bytes);
    }
}

/// Returns `true` when an unstaged `Queue::write_texture` can read `src_stride` directly without
/// packing rows into `scratch`.
#[inline]
pub(in crate::native_surface::pipeline) fn can_use_direct_pitch(
    transform: rune_staging::RowTransform,
    height: usize,
    src_stride: usize,
    bpp: usize,
) -> bool {
    if transform != rune_staging::RowTransform::Copy || bpp == 0 {
        return false;
    }
    if height == 1 {
        return true;
    }
    let Some(max_pitch) = MAX_DIRECT_PITCH_TEXELS.checked_mul(bpp) else {
        return false;
    };
    height > 1
        && src_stride >= bpp
        && src_stride <= max_pitch
        && src_stride.is_multiple_of(bpp)
        && u32::try_from(src_stride).is_ok()
}

fn queue_write_rect(
    queue: &rune_gpu::Queue,
    texture: &rune_gpu::Texture,
    [x, y, width, height]: [u32; 4],
    data: &[u8],
    offset: u64,
    bytes_per_row: u32,
) {
    queue.write_texture(
        rune_gpu::TexelCopyTextureInfo {
            texture,
            mip_level: 0,
            origin: rune_gpu::Origin3d { x, y, z: 0 },
            aspect: rune_gpu::TextureAspect::All,
        },
        data,
        rune_gpu::TexelCopyBufferLayout {
            offset,
            bytes_per_row: Some(bytes_per_row),
            rows_per_image: None,
        },
        rune_gpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn write_plane_rect(
    queue: &rune_gpu::Queue,
    staging: Option<&rune_staging::Staging>,
    scratch: &mut Vec<u8>,
    texture: &rune_gpu::Texture,
    plane: &[u8],
    src_stride: usize,
    bpp: usize,
    transform: rune_staging::RowTransform,
    rect: [u32; 4],
) {
    let [x0, y0, w, h] = rect;
    if w == 0 || h == 0 {
        return;
    }
    let sub_row = (w as usize) * bpp;
    if sub_row == 0 {
        return;
    }
    let h_usize = h as usize;
    let start = (y0 as usize) * src_stride + (x0 as usize) * bpp;
    let needed = (h_usize - 1) * src_stride + sub_row;
    let src_slice = &plane[start..start + needed];
    if let Some(s) = staging {
        if transform == rune_staging::RowTransform::Copy && src_stride == sub_row {
            s.write_texture_rect(texture, x0, y0, w, h, src_slice);
        } else if rune_gpu::direct::try_direct_texture_rect().is_some() {
            // Stream bounded strips through the caller's retained scratch buffer (<= 256 KiB) so
            // Apple Silicon shared textures stay on `replaceRegion` without a blit encoder or
            // full-frame scratch allocation.
            let strip_rows = (DIRECT_STRIP_BYTES / sub_row).max(1);
            reserve_strip_scratch(scratch, h_usize.min(strip_rows) * sub_row);
            let mut row_off = 0usize;
            while row_off < h_usize {
                let chunk_h = (h_usize - row_off).min(strip_rows);
                rune_staging::pack_rows_transformed(
                    scratch,
                    &src_slice[row_off * src_stride..],
                    src_stride,
                    sub_row,
                    chunk_h,
                    transform,
                );
                s.write_texture_rect(
                    texture,
                    x0,
                    y0 + row_off as u32,
                    w,
                    chunk_h as u32,
                    &scratch[..chunk_h * sub_row],
                );
                row_off += chunk_h;
            }
        } else {
            s.write_texture_rect_strided(
                texture, x0, y0, w, h, src_stride, src_slice, transform,
            );
        }
        return;
    }
    if can_use_direct_pitch(transform, h_usize, src_stride, bpp) {
        let bpr = if h_usize == 1 {
            sub_row as u32
        } else {
            src_stride as u32
        };
        queue_write_rect(queue, texture, rect, src_slice, 0, bpr);
        return;
    }
    let strip_rows = (DIRECT_STRIP_BYTES / sub_row).max(1);
    reserve_strip_scratch(scratch, h_usize.min(strip_rows) * sub_row);
    let mut row_off = 0usize;
    while row_off < h_usize {
        let chunk_h = (h_usize - row_off).min(strip_rows);
        rune_staging::pack_rows_transformed(
            scratch,
            &src_slice[row_off * src_stride..],
            src_stride,
            sub_row,
            chunk_h,
            transform,
        );
        queue_write_rect(
            queue,
            texture,
            [x0, y0 + row_off as u32, w, chunk_h as u32],
            &scratch[..chunk_h * sub_row],
            0,
            sub_row as u32,
        );
        row_off += chunk_h;
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(in crate::native_surface::pipeline) fn write_byte_frame_rect(
    queue: &rune_gpu::Queue,
    staging: Option<&rune_staging::Staging>,
    scratch: &mut Vec<u8>,
    textures: &[rune_gpu::Texture; 2],
    b: &ByteFrame,
    plane0_stride: Option<usize>,
    transform: rune_staging::RowTransform,
    rect: [u32; 4],
) -> u64 {
    write_byte_planes_rect(
        queue,
        staging,
        scratch,
        textures,
        BytePlanesRef::from_byte_frame(b, plane0_stride),
        transform,
        rect,
    )
}

#[allow(clippy::too_many_arguments)]
pub(in crate::native_surface::pipeline) fn write_byte_planes_rect(
    queue: &rune_gpu::Queue,
    staging: Option<&rune_staging::Staging>,
    scratch: &mut Vec<u8>,
    textures: &[rune_gpu::Texture; 2],
    b: BytePlanesRef<'_>,
    transform: rune_staging::RowTransform,
    rect: [u32; 4],
) -> u64 {
    let biplanar = b.format.biplanar_bpc().is_some();
    let Some([x0, y0, w, h]) = clamp_dirty_rect(rect, b.width, b.height, biplanar) else {
        return 0;
    };
    if let Some(bpp) = b.format.packed_bpp() {
        write_plane_rect(
            queue,
            staging,
            scratch,
            &textures[0],
            b.planes[0],
            b.strides[0],
            bpp,
            transform,
            [x0, y0, w, h],
        );
    } else if let Some(bpc) = b.format.biplanar_bpc() {
        write_plane_rect(
            queue,
            staging,
            scratch,
            &textures[0],
            b.planes[0],
            b.strides[0],
            bpc,
            rune_staging::RowTransform::Copy,
            [x0, y0, w, h],
        );
        let (cw, ch) = (b.width / 2, b.height / 2);
        let (cx0, cy0) = ((x0 / 2).min(cw), (y0 / 2).min(ch));
        let (cx1, cy1) = (
            x0.saturating_add(w).div_ceil(2).min(cw),
            y0.saturating_add(h).div_ceil(2).min(ch),
        );
        if cx1 > cx0 && cy1 > cy0 {
            write_plane_rect(
                queue,
                staging,
                scratch,
                &textures[1],
                b.planes[1],
                b.strides[1],
                bpc * 2,
                rune_staging::RowTransform::Copy,
                [cx0, cy0, cx1 - cx0, cy1 - cy0],
            );
        }
    }
    u64::from(w) * u64::from(h)
}

pub(in crate::native_surface::pipeline) fn create_byte_textures(
    device: &rune_gpu::Device,
    width: u32,
    height: u32,
    formats: [rune_gpu::TextureFormat; 2],
    biplanar: bool,
) -> ([rune_gpu::Texture; 2], usize) {
    let mut d0 = descriptor(width, height, formats[0]);
    d0.usage |= rune_gpu::TextureUsages::COPY_DST;
    let t0 = device.create_texture(&d0);
    if biplanar {
        let mut d1 = descriptor(width / 2, height / 2, formats[1]);
        d1.usage |= rune_gpu::TextureUsages::COPY_DST;
        ([t0, device.create_texture(&d1)], 2)
    } else {
        ([t0.clone(), t0], 1)
    }
}

pub(super) fn plan_subrect_upload<'a>(
    slot_frame_id: Option<u64>,
    transitions: &'a VecDeque<FrameDelta>,
    delta: Option<&'a ByteFrameDelta>,
    frame_id: u64,
    width: u32,
    height: u32,
    biplanar: bool,
) -> UploadPlan<'a> {
    let (Some(slot_id), Some(d)) = (slot_frame_id, delta) else {
        return UploadPlan::Full;
    };
    let (Some(pred), Some(curr_rects)) = (d.predecessor_frame_id, d.dirty_rects.as_deref()) else {
        return UploadPlan::Full;
    };
    if pred == frame_id {
        return UploadPlan::Full;
    }
    let (first, second, third): (&[[u32; 4]], &[[u32; 4]], &[[u32; 4]]) = if slot_id == pred {
        (curr_rects, &[], &[])
    } else if let Some(t1) = transitions
        .back()
        .filter(|t| t.from_id == slot_id && t.to_id == pred)
    {
        (t1.rects.as_ref(), curr_rects, &[])
    } else if transitions.len() >= 2
        && let (Some(t0), Some(t1)) = (transitions.front(), transitions.back())
        && t0.from_id == slot_id
        && t0.to_id == t1.from_id
        && t1.to_id == pred
    {
        (t0.rects.as_ref(), t1.rects.as_ref(), curr_rects)
    } else {
        return UploadPlan::Full;
    };
    if first
        .len()
        .saturating_add(second.len())
        .saturating_add(third.len())
        > 64
    {
        return UploadPlan::Full;
    }
    let mut clamped_texels = 0u64;
    for &r in first.iter().chain(second.iter()).chain(third.iter()) {
        if let Some([_, _, w, h]) = clamp_dirty_rect(r, width, height, biplanar) {
            clamped_texels = clamped_texels.saturating_add(u64::from(w) * u64::from(h));
        }
    }
    if clamped_texels == 0 {
        return UploadPlan::None;
    }
    let full_texels = u64::from(width) * u64::from(height);
    if clamped_texels.saturating_mul(4) >= full_texels.saturating_mul(3) {
        UploadPlan::Full
    } else {
        UploadPlan::SubRects {
            first,
            second,
            third,
        }
    }
}
