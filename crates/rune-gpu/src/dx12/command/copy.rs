//! Validated DX12 buffer/texture copy commands with block-alignment checks, 256-byte pitch &
//! 512-byte offset validation, planar depth/stencil and YUV footprint resolution, `NULL` `pSrcBox`
//! on full-subresource slices, non-zero `array_layer` support, and `set_next_copy_subrects`.

#![allow(unsafe_code)]

use std::ops::Range;
use std::ptr;

use crate::win_com::d3d12::*;
use crate::win_com::{DXGI_FORMAT, DxWrapper};

use super::{Dx12CommandEncoder, validate};
use crate::dx12::upload::{
    BufferTextureCopyPlan, Dx12Buffer, Dx12Texture, ResolvedTextureCopyPlane, VolumeCopyPlan,
    can_skip_non_rtds_init, is_full_subresource_slice, plan_buffer_texture_copy,
    resolve_dx12_texture_copy, subsampled_mip_extent,
};
use crate::dx12::{Dx12Error, borrow_interface_temporarily};
use crate::types;

#[inline]
fn subresource_copy_location(tex: &Dx12Texture, subresource: u32) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: caller retains `tex` in `self.retained.textures` through GPU completion.
        pResource: unsafe { borrow_interface_temporarily(&tex.resource) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: subresource },
    }
}

#[inline]
fn footprint_copy_location(
    buf: &Dx12Buffer,
    offset: u64,
    format: DXGI_FORMAT,
    width: u32,
    height: u32,
    depth: u32,
    row_pitch: u32,
) -> D3D12_TEXTURE_COPY_LOCATION {
    D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: caller retains `buf` in `self.retained.buffers` through GPU completion.
        pResource: unsafe { borrow_interface_temporarily(&buf.resource) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: buf.base_offset + offset,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: format,
                    Width: width,
                    Height: height,
                    Depth: depth,
                    RowPitch: row_pitch,
                },
            },
        },
    }
}

/// Returns `true` when two copies on the same underlying D3D12 resource touch at least one common
/// `(mip, layer, plane)` subresource.
#[inline]
fn subresource_sets_overlap(
    src_mip: u32,
    src_layers: &Range<u32>,
    src_planes: &[u32],
    dst_mip: u32,
    dst_layers: &Range<u32>,
    dst_planes: &[u32],
) -> bool {
    src_mip == dst_mip
        && src_layers.start < dst_layers.end
        && dst_layers.start < src_layers.end
        && src_planes.iter().any(|p| dst_planes.contains(p))
}

#[inline]
const fn is_block_aligned(x: u32, y: u32, block_dim: (u32, u32)) -> bool {
    x % block_dim.0 == 0 && y % block_dim.1 == 0
}

#[inline]
fn box_from_origin_size(origin: types::Origin3d, size: types::Extent3d) -> D3D12_BOX {
    D3D12_BOX {
        left: origin.x,
        top: origin.y,
        front: origin.z,
        right: origin.x + size.width,
        bottom: origin.y + size.height,
        back: origin.z + size.depth_or_array_layers,
    }
}

/// Returns `Ok(None)` when `(origin, size)` covers the full subresource slice (so `CopyTextureRegion`
/// receives `NULL` for `pSrcBox`), rejects partial depth-stencil copies, and otherwise builds the
/// exact source `D3D12_BOX`.
#[inline]
fn resolve_copy_src_box(
    dim: types::TextureDimension,
    mip_ext: types::Extent3d,
    origin: types::Origin3d,
    size: types::Extent3d,
    requires_full_subresource: bool,
    label: &str,
) -> Result<Option<D3D12_BOX>, Dx12Error> {
    if is_full_subresource_slice(dim, mip_ext, origin, size) {
        return Ok(None);
    }
    if requires_full_subresource {
        return Err(Dx12Error::InvalidArgument(format!(
            "{label} depth-stencil copy must cover the full subresource"
        )));
    }
    let (front, back) = if dim == types::TextureDimension::D3 {
        (origin.z, origin.z + size.depth_or_array_layers)
    } else {
        (0, 1)
    };
    Ok(Some(D3D12_BOX {
        left: origin.x,
        top: origin.y,
        front,
        right: origin.x + size.width,
        bottom: origin.y + size.height,
        back,
    }))
}

/// Resolves active D3D12 plane indices `(planes, len, requires_full_subresource)` for a
/// texture-to-texture copy of `format` and `aspect`.
fn resolve_texture_copy_planes(
    format: types::TextureFormat,
    default_plane: u32,
    aspect: types::TextureAspect,
) -> Result<([u32; 2], usize, bool), Dx12Error> {
    use types::{TextureAspect as Ta, TextureFormat as Tf};
    match (format, aspect) {
        (Tf::Stencil8, Ta::All | Ta::StencilOnly)
        | (Tf::Depth24PlusStencil8 | Tf::Depth32FloatStencil8, Ta::StencilOnly) => {
            Ok(([1, 0], 1, true))
        }
        (Tf::Depth16Unorm | Tf::Depth24Plus | Tf::Depth32Float, Ta::All | Ta::DepthOnly)
        | (Tf::Depth24PlusStencil8 | Tf::Depth32FloatStencil8, Ta::DepthOnly) => {
            Ok(([0, 0], 1, true))
        }
        (Tf::Depth24PlusStencil8 | Tf::Depth32FloatStencil8, Ta::All) => Ok(([0, 1], 2, true)),
        (Tf::NV12 | Tf::P010, Ta::Plane0) => Ok(([0, 0], 1, false)),
        (Tf::NV12 | Tf::P010, Ta::Plane1) => Ok(([1, 0], 1, false)),
        (Tf::NV12 | Tf::P010, Ta::All) => Ok(([0, 1], 2, false)),
        (
            Tf::Stencil8
            | Tf::Depth16Unorm
            | Tf::Depth24Plus
            | Tf::Depth24PlusStencil8
            | Tf::Depth32Float
            | Tf::Depth32FloatStencil8
            | Tf::NV12
            | Tf::P010,
            _,
        ) => Err(Dx12Error::InvalidArgument(format!(
            "unsupported texture-to-texture copy format/aspect ({format:?}, {aspect:?})"
        ))),
        (_, Ta::All) => Ok(([default_plane, 0], 1, false)),
        _ => Err(Dx12Error::InvalidArgument(format!(
            "invalid aspect {aspect:?} for single-plane texture format {format:?}"
        ))),
    }
}

#[inline]
fn aspect_copy_format(
    format: types::TextureFormat,
    aspect: types::TextureAspect,
) -> Option<types::TextureFormat> {
    if aspect == types::TextureAspect::All && format.is_multi_planar_format() {
        Some(format)
    } else {
        format.aspect_specific_format(aspect).map(|f| f.remove_srgb_suffix())
    }
}

impl Dx12CommandEncoder {
    pub fn copy_buffer_to_buffer(
        &mut self,
        src: &Dx12Buffer,
        src_offset: u64,
        dst: &Dx12Buffer,
        dst_offset: u64,
        size: u64,
    ) -> Result<(), Dx12Error> {
        if src.identity() == dst.identity()
            || (dst.heap_type != D3D12_HEAP_TYPE_UPLOAD && ptr::eq(src.resource.as_raw(), dst.resource.as_raw()))
        {
            return Err(Dx12Error::InvalidArgument(
                "copy_buffer_to_buffer source and destination must be distinct buffers".into(),
            ));
        }
        if src.heap_type == D3D12_HEAP_TYPE_READBACK {
            return Err(Dx12Error::InvalidArgument(
                "copy_buffer_to_buffer source cannot reside on a READBACK heap".into(),
            ));
        }
        if dst.heap_type == D3D12_HEAP_TYPE_UPLOAD {
            return Err(Dx12Error::InvalidArgument(
                "copy_buffer_to_buffer destination cannot reside on an UPLOAD heap".into(),
            ));
        }
        if size == 0 {
            return Ok(());
        }
        let src_end = src_offset
            .checked_add(size)
            .ok_or_else(|| Dx12Error::InvalidArgument("copy src range overflow".into()))?;
        let dst_end = dst_offset
            .checked_add(size)
            .ok_or_else(|| Dx12Error::InvalidArgument("copy dst range overflow".into()))?;
        if src_end > src.size() || dst_end > dst.size() {
            return Err(Dx12Error::InvalidArgument("copy_buffer_to_buffer out of bounds".into()));
        }
        self.queue_buffer_transition(src, D3D12_RESOURCE_STATE_COPY_SOURCE);
        self.queue_buffer_overwrite_transition(dst);
        self.retained_mut().buffers.push(src.clone());
        self.retained_mut().buffers.push(dst.clone());
        let list = self.ensure_list()?;
        // SAFETY: validated buffer copy region on open command list.
        unsafe { list.CopyBufferRegion(&dst.resource, dst_offset, &src.resource, src.base_offset + src_offset, size) };
        self.record_buffer_overwrite(dst, dst_offset, size);
        self.stats.commands += 1;
        Ok(())
    }

    fn validate_texture_buffer_copy(
        tex: &Dx12Texture,
        mip_level: u32,
        origin: types::Origin3d,
        aspect: types::TextureAspect,
        buf: &Dx12Buffer,
        layout: types::TexelCopyBufferLayout,
        size: types::Extent3d,
        label: &str,
    ) -> Result<(ResolvedTextureCopyPlane, types::Extent3d, BufferTextureCopyPlan), Dx12Error> {
        if tex.sample_count != 1 {
            return Err(Dx12Error::InvalidArgument(format!(
                "{label} requires a single-sampled texture"
            )));
        }
        if mip_level >= tex.mip_level_count {
            return Err(Dx12Error::InvalidArgument("texture copy mip_level out of range".into()));
        }
        let plane = resolve_dx12_texture_copy(tex, aspect)?;
        let (bw, bh) = plane.block_dim;
        let mip_ext = plane.mip_extent(tex, mip_level)?;
        let end_x = origin.x.checked_add(size.width)
            .ok_or_else(|| Dx12Error::InvalidArgument("texture copy x + width overflow".into()))?;
        let end_y = origin.y.checked_add(size.height)
            .ok_or_else(|| Dx12Error::InvalidArgument("texture copy y + height overflow".into()))?;
        let end_z = origin.z.checked_add(size.depth_or_array_layers)
            .ok_or_else(|| Dx12Error::InvalidArgument("texture copy z + depth overflow".into()))?;
        if end_x > mip_ext.width || end_y > mip_ext.height || end_z > mip_ext.depth_or_array_layers {
            return Err(Dx12Error::InvalidArgument("texture copy exceeds mip extent".into()));
        }
        if plane.requires_full_subresource
            && !is_full_subresource_slice(tex.dimension, mip_ext, origin, size)
        {
            return Err(Dx12Error::InvalidArgument(format!(
                "{label} depth-stencil copy must cover the full subresource"
            )));
        }
        if origin.x % bw != 0 || origin.y % bh != 0 || size.width % bw != 0 || size.height % bh != 0
        {
            return Err(Dx12Error::InvalidArgument(
                "texture copy origin/size must align to format block dimensions".into(),
            ));
        }
        let plan = plan_buffer_texture_copy(
            tex.dimension,
            size,
            plane.block_dim,
            plane.bytes_per_block,
            plane.requires_full_subresource,
            buf.size(),
            layout,
        )?;
        Ok((plane, mip_ext, plan))
    }

    pub fn copy_texture_to_buffer(
        &mut self,
        src: &Dx12Texture,
        mip_level: u32,
        origin: types::Origin3d,
        dst: &Dx12Buffer,
        layout: types::TexelCopyBufferLayout,
        size: types::Extent3d,
    ) -> Result<(), Dx12Error> {
        self.copy_texture_to_buffer_aspect(
            src,
            mip_level,
            origin,
            types::TextureAspect::All,
            dst,
            layout,
            size,
        )
    }

    pub fn copy_texture_to_buffer_aspect(
        &mut self,
        src: &Dx12Texture,
        mip_level: u32,
        origin: types::Origin3d,
        aspect: types::TextureAspect,
        dst: &Dx12Buffer,
        layout: types::TexelCopyBufferLayout,
        size: types::Extent3d,
    ) -> Result<(), Dx12Error> {
        if dst.heap_type == D3D12_HEAP_TYPE_UPLOAD {
            return Err(Dx12Error::InvalidArgument(
                "copy_texture_to_buffer destination cannot reside on an UPLOAD heap".into(),
            ));
        }
        let (plane, mip_ext, plan) = Self::validate_texture_buffer_copy(
            src, mip_level, origin, aspect, dst, layout, size, "copy_texture_to_buffer",
        )?;
        let src_box = resolve_copy_src_box(
            src.dimension, mip_ext, origin, size, plane.requires_full_subresource, "copy_texture_to_buffer",
        )?;
        if size.width == 0 || size.height == 0 || size.depth_or_array_layers == 0 {
            return Ok(());
        }
        self.queue_buffer_transition(dst, D3D12_RESOURCE_STATE_COPY_DEST);
        self.retained_mut().textures.push(src.clone());
        self.retained_mut().buffers.push(dst.clone());

        if src.dimension == types::TextureDimension::D3 {
            self.record_subresource_use(src, mip_level, 0)?;
            let sub = src.calc_subresource_plane(mip_level, 0, plane.plane);
            self.queue_texture_subresource(src, sub, D3D12_RESOURCE_STATE_COPY_SOURCE);
            let list = self.ensure_list()?;
            let src_loc = subresource_copy_location(src, sub);
            match plan.volume {
                VolumeCopyPlan::Single { footprint_height, padded } => {
                    let padded_box = padded.then(|| box_from_origin_size(origin, size));
                    let active_box = padded_box.as_ref().or(src_box.as_ref()).map(ptr::from_ref);
                    let dst_loc = footprint_copy_location(
                        dst, layout.offset, plane.footprint_format,
                        size.width, footprint_height, size.depth_or_array_layers, plan.row_pitch,
                    );
                    // SAFETY: validated 3D texture-to-buffer copy on open command list; `padded_box`/`src_box` outlive call.
                    unsafe { list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, active_box) };
                    self.stats.commands += 1;
                }
                VolumeCopyPlan::PerSlice => {
                    let slice_size = types::Extent3d { depth_or_array_layers: 1, ..size };
                    for z in 0..size.depth_or_array_layers {
                        let slice_box = box_from_origin_size(
                            types::Origin3d { z: origin.z + z, ..origin },
                            slice_size,
                        );
                        let dst_loc = footprint_copy_location(
                            dst, layout.offset + u64::from(z) * plan.slice_bytes, plane.footprint_format,
                            size.width, size.height, 1, plan.row_pitch,
                        );
                        // SAFETY: validated per-slice 3D texture-to-buffer copy on open command list; `slice_box` outlives call.
                        unsafe {
                            list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, Some(ptr::from_ref(&slice_box)));
                        }
                    }
                    self.stats.commands += size.depth_or_array_layers;
                }
            }
        } else {
            let src_box_ptr = src_box.as_ref().map(ptr::from_ref);
            let end_layer = (origin.z + size.depth_or_array_layers).min(src.array_layer_count);
            for layer in origin.z..end_layer {
                self.record_subresource_use(src, mip_level, layer)?;
            }
            for layer_idx in 0..size.depth_or_array_layers {
                let sub = src.calc_subresource_plane(mip_level, origin.z + layer_idx, plane.plane);
                self.queue_texture_subresource(src, sub, D3D12_RESOURCE_STATE_COPY_SOURCE);
            }
            let list = self.ensure_list()?;
            for layer_idx in 0..size.depth_or_array_layers {
                let sub = src.calc_subresource_plane(mip_level, origin.z + layer_idx, plane.plane);
                let src_loc = subresource_copy_location(src, sub);
                let dst_loc = footprint_copy_location(
                    dst, layout.offset + u64::from(layer_idx) * plan.slice_bytes, plane.footprint_format,
                    size.width, size.height, 1, plan.row_pitch,
                );
                // SAFETY: validated per-layer texture-to-buffer copy on open command list; `src_box` outlives call.
                unsafe { list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, src_box_ptr) };
            }
            self.stats.commands += size.depth_or_array_layers;
        }
        Ok(())
    }

    pub fn copy_buffer_to_texture(
        &mut self,
        src: &Dx12Buffer,
        layout: types::TexelCopyBufferLayout,
        dst: &Dx12Texture,
        mip_level: u32,
        origin: types::Origin3d,
        size: types::Extent3d,
    ) -> Result<(), Dx12Error> {
        self.copy_buffer_to_texture_aspect(
            src,
            layout,
            dst,
            mip_level,
            origin,
            types::TextureAspect::All,
            size,
        )
    }

    pub fn copy_buffer_to_texture_aspect(
        &mut self,
        src: &Dx12Buffer,
        layout: types::TexelCopyBufferLayout,
        dst: &Dx12Texture,
        mip_level: u32,
        origin: types::Origin3d,
        aspect: types::TextureAspect,
        size: types::Extent3d,
    ) -> Result<(), Dx12Error> {
        if src.heap_type == D3D12_HEAP_TYPE_READBACK {
            return Err(Dx12Error::InvalidArgument(
                "copy_buffer_to_texture source cannot reside on a READBACK heap".into(),
            ));
        }
        let (plane, mip_ext, plan) = Self::validate_texture_buffer_copy(
            dst, mip_level, origin, aspect, src, layout, size, "copy_buffer_to_texture",
        )?;
        if size.width == 0 || size.height == 0 || size.depth_or_array_layers == 0 {
            return Ok(());
        }
        self.queue_buffer_transition(src, D3D12_RESOURCE_STATE_COPY_SOURCE);
        self.retained_mut().buffers.push(src.clone());
        self.retained_mut().textures.push(dst.clone());
        let skip_init = can_skip_non_rtds_init(dst, false, mip_ext, origin, size);

        if dst.dimension == types::TextureDimension::D3 {
            if skip_init { self.record_full_color_clear(dst, mip_level, 0)?; } else { self.record_subresource_use(dst, mip_level, 0)?; }
            let sub = dst.calc_subresource_plane(mip_level, 0, plane.plane);
            self.queue_texture_subresource(dst, sub, D3D12_RESOURCE_STATE_COPY_DEST);
            let list = self.ensure_list()?;
            let dst_loc = subresource_copy_location(dst, sub);
            match plan.volume {
                VolumeCopyPlan::Single { footprint_height, padded } => {
                    let src_box = padded.then(|| box_from_origin_size(types::Origin3d::ZERO, size));
                    let src_loc = footprint_copy_location(
                        src, layout.offset, plane.footprint_format,
                        size.width, footprint_height, size.depth_or_array_layers, plan.row_pitch,
                    );
                    // SAFETY: validated 3D buffer-to-texture copy on open command list; `src_box` outlives call.
                    unsafe {
                        list.CopyTextureRegion(
                            &dst_loc, origin.x, origin.y, origin.z, &src_loc, src_box.as_ref().map(ptr::from_ref),
                        );
                    }
                    self.stats.commands += 1;
                }
                VolumeCopyPlan::PerSlice => {
                    for z in 0..size.depth_or_array_layers {
                        let src_loc = footprint_copy_location(
                            src, layout.offset + u64::from(z) * plan.slice_bytes, plane.footprint_format,
                            size.width, size.height, 1, plan.row_pitch,
                        );
                        // SAFETY: validated per-slice 3D buffer-to-texture copy on open command list.
                        unsafe {
                            list.CopyTextureRegion(&dst_loc, origin.x, origin.y, origin.z + z, &src_loc, None);
                        }
                    }
                    self.stats.commands += size.depth_or_array_layers;
                }
            }
        } else {
            let end_layer = (origin.z + size.depth_or_array_layers).min(dst.array_layer_count);
            for layer in origin.z..end_layer {
                if skip_init { self.record_full_color_clear(dst, mip_level, layer)?; } else { self.record_subresource_use(dst, mip_level, layer)?; }
            }
            for layer_idx in 0..size.depth_or_array_layers {
                let sub = dst.calc_subresource_plane(mip_level, origin.z + layer_idx, plane.plane);
                self.queue_texture_subresource(dst, sub, D3D12_RESOURCE_STATE_COPY_DEST);
            }
            let list = self.ensure_list()?;
            for layer_idx in 0..size.depth_or_array_layers {
                let sub = dst.calc_subresource_plane(mip_level, origin.z + layer_idx, plane.plane);
                let src_loc = footprint_copy_location(
                    src, layout.offset + u64::from(layer_idx) * plan.slice_bytes, plane.footprint_format,
                    size.width, size.height, 1, plan.row_pitch,
                );
                let dst_loc = subresource_copy_location(dst, sub);
                // SAFETY: validated per-layer buffer-to-texture copy on open command list.
                unsafe { list.CopyTextureRegion(&dst_loc, origin.x, origin.y, 0, &src_loc, None) };
            }
            self.stats.commands += size.depth_or_array_layers;
        }
        Ok(())
    }

    fn validate_copy_extent(
        tex: &Dx12Texture,
        mip: u32,
        origin: types::Origin3d,
        size: types::Extent3d,
        subsampling: (u32, u32),
        label: &str,
    ) -> Result<types::Extent3d, Dx12Error> {
        if mip >= tex.mip_level_count {
            return Err(Dx12Error::InvalidArgument(format!("{label} mip_level out of range")));
        }
        let ext = subsampled_mip_extent(
            tex.format,
            tex.size.mip_level_size(mip, tex.dimension),
            subsampling,
            label,
        )?;
        let end_x = origin
            .x
            .checked_add(size.width)
            .ok_or_else(|| Dx12Error::InvalidArgument(format!("{label} x + width overflow")))?;
        let end_y = origin
            .y
            .checked_add(size.height)
            .ok_or_else(|| Dx12Error::InvalidArgument(format!("{label} y + height overflow")))?;
        let end_z = origin
            .z
            .checked_add(size.depth_or_array_layers)
            .ok_or_else(|| Dx12Error::InvalidArgument(format!("{label} z + depth overflow")))?;
        if end_x > ext.width || end_y > ext.height || end_z > ext.depth_or_array_layers {
            return Err(Dx12Error::InvalidArgument(format!("{label} region exceeds mip extent")));
        }
        Ok(ext)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn copy_texture_to_texture(
        &mut self,
        src: &Dx12Texture,
        src_mip: u32,
        src_origin: types::Origin3d,
        dst: &Dx12Texture,
        dst_mip: u32,
        dst_origin: types::Origin3d,
        size: types::Extent3d,
    ) -> Result<(), Dx12Error> {
        self.copy_texture_to_texture_aspect(
            src,
            src_mip,
            src_origin,
            types::TextureAspect::All,
            dst,
            dst_mip,
            dst_origin,
            types::TextureAspect::All,
            size,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn copy_texture_to_texture_aspect(
        &mut self,
        src: &Dx12Texture,
        src_mip: u32,
        src_origin: types::Origin3d,
        src_aspect: types::TextureAspect,
        dst: &Dx12Texture,
        dst_mip: u32,
        dst_origin: types::Origin3d,
        dst_aspect: types::TextureAspect,
        size: types::Extent3d,
    ) -> Result<(), Dx12Error> {
        if src.sample_count != dst.sample_count {
            return Err(Dx12Error::InvalidArgument(
                "copy_texture_to_texture source and destination sample counts must match".into(),
            ));
        }
        let (src_planes, plane_len, src_full) =
            resolve_texture_copy_planes(src.format, src.plane_slice, src_aspect)?;
        let (dst_planes, dst_len, dst_full) =
            resolve_texture_copy_planes(dst.format, dst.plane_slice, dst_aspect)?;
        if plane_len != dst_len {
            return Err(Dx12Error::InvalidArgument(
                "copy_texture_to_texture source and destination plane counts must match".into(),
            ));
        }
        if src.format.remove_srgb_suffix() != dst.format.remove_srgb_suffix()
            || aspect_copy_format(src.format, src_aspect) != aspect_copy_format(dst.format, dst_aspect)
        {
            return Err(Dx12Error::InvalidArgument(
                "copy_texture_to_texture source and destination formats must match".into(),
            ));
        }
        let aspect_sub = |fmt: types::TextureFormat, aspect: types::TextureAspect| {
            if fmt.is_multi_planar_format() && aspect == types::TextureAspect::Plane1 {
                (2u32, 2u32)
            } else {
                (1u32, 1u32)
            }
        };
        let src_ext = Self::validate_copy_extent(
            src, src_mip, src_origin, size, aspect_sub(src.format, src_aspect), "copy_texture_to_texture src",
        )?;
        let dst_ext = Self::validate_copy_extent(
            dst, dst_mip, dst_origin, size, aspect_sub(dst.format, dst_aspect), "copy_texture_to_texture dst",
        )?;
        let block_dim = src.format.block_dimensions();
        if !is_block_aligned(src_origin.x, src_origin.y, block_dim)
            || !is_block_aligned(dst_origin.x, dst_origin.y, block_dim)
            || !is_block_aligned(size.width, size.height, block_dim)
        {
            return Err(Dx12Error::InvalidArgument(
                "copy_texture_to_texture origin and size must align to format block dimensions".into(),
            ));
        }
        let full_multi_planar =
            src.format.is_multi_planar_format() && src_aspect == types::TextureAspect::All;
        if full_multi_planar
            && ((src_origin.x | src_origin.y | dst_origin.x | dst_origin.y | size.width | size.height) & 1) != 0
        {
            return Err(Dx12Error::InvalidArgument(
                "copy_texture_to_texture multi-planar origin and size must align to 2x2".into(),
            ));
        }
        let ds_full = src_full || dst_full;
        let requires_full = ds_full || src.sample_count > 1;
        validate::validate_msaa_and_full_copy(
            src.sample_count, ds_full,
            src.dimension, src_ext, src_origin,
            dst.dimension, dst_ext, dst_origin, size,
        )?;
        if size.width == 0 || size.height == 0 || size.depth_or_array_layers == 0 {
            return Ok(());
        }
        let src_is_3d = src.dimension == types::TextureDimension::D3;
        let dst_is_3d = dst.dimension == types::TextureDimension::D3;
        let src_layers = if src_is_3d {
            0..1
        } else {
            src_origin.z..(src_origin.z + size.depth_or_array_layers).min(src.array_layer_count)
        };
        let dst_layers = if dst_is_3d {
            0..1
        } else {
            dst_origin.z..(dst_origin.z + size.depth_or_array_layers).min(dst.array_layer_count)
        };
        let same_resource =
            src.identity() == dst.identity() || ptr::eq(src.resource.as_raw(), dst.resource.as_raw());
        if same_resource
            && subresource_sets_overlap(
                src_mip,
                &src_layers,
                &src_planes[..plane_len],
                dst_mip,
                &dst_layers,
                &dst_planes[..plane_len],
            )
        {
            return Err(Dx12Error::InvalidArgument(
                "copy_texture_to_texture cannot copy between overlapping subresources of the same resource".into(),
            ));
        }
        let subrects = dst.take_copy_subrects();
        validate::validate_copy_subrects(src.sample_count, &subrects)?;
        for layer in src_layers.clone() {
            self.record_subresource_use(src, src_mip, layer)?;
        }
        let skip_init = subrects.is_empty()
            && can_skip_non_rtds_init(dst, dst_aspect == types::TextureAspect::All, dst_ext, dst_origin, size);
        for layer in dst_layers.clone() {
            if skip_init { self.record_full_color_clear(dst, dst_mip, layer)?; } else { self.record_subresource_use(dst, dst_mip, layer)?; }
        }
        for layer in src_layers {
            for &plane in &src_planes[..plane_len] {
                let sub = src.calc_subresource_plane(src_mip, layer, plane);
                self.queue_texture_subresource(src, sub, D3D12_RESOURCE_STATE_COPY_SOURCE);
            }
        }
        for layer in dst_layers {
            for &plane in &dst_planes[..plane_len] {
                let sub = dst.calc_subresource_plane(dst_mip, layer, plane);
                self.queue_texture_subresource(dst, sub, D3D12_RESOURCE_STATE_COPY_DEST);
            }
        }
        self.retained_mut().textures.push(src.clone());
        self.retained_mut().textures.push(dst.clone());
        let list = self.ensure_list()?;
        let use_subrects = !requires_full
            && plane_len == 1
            && !src.format.is_multi_planar_format()
            && !subrects.is_empty()
            && !src_is_3d
            && !dst_is_3d
            && src_mip == 0
            && dst_mip == 0
            && src_origin == types::Origin3d::ZERO
            && dst_origin == types::Origin3d::ZERO
            && size.depth_or_array_layers == 1
            && size.width == dst.size.width
            && size.height == dst.size.height
            && subrects.iter().all(|&[x, y, w, h]| {
                w > 0
                    && h > 0
                    && is_block_aligned(x, y, block_dim)
                    && is_block_aligned(w, h, block_dim)
                    && x.checked_add(w).is_some_and(|e| e <= size.width)
                    && y.checked_add(h).is_some_and(|e| e <= size.height)
            });
        if use_subrects {
            let src_loc = subresource_copy_location(src, src.calc_subresource_plane(0, 0, src_planes[0]));
            let dst_loc = subresource_copy_location(dst, dst.calc_subresource_plane(0, 0, dst_planes[0]));
            let count = subrects.len() as u32;
            for [x, y, w, h] in subrects {
                let full = x == 0 && y == 0 && w == src_ext.width && h == src_ext.height;
                let b = (!full).then_some(D3D12_BOX {
                    left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1,
                });
                // SAFETY: validated subrect inside `src` and `dst`; `b` outlives call.
                unsafe { list.CopyTextureRegion(&dst_loc, x, y, 0, &src_loc, b.as_ref().map(ptr::from_ref)) };
            }
            self.stats.commands += count;
        } else if src_is_3d && dst_is_3d {
            let src_box = (!is_full_subresource_slice(src.dimension, src_ext, src_origin, size)).then_some(
                D3D12_BOX {
                    left: src_origin.x,
                    top: src_origin.y,
                    front: src_origin.z,
                    right: src_origin.x + size.width,
                    bottom: src_origin.y + size.height,
                    back: src_origin.z + size.depth_or_array_layers,
                },
            );
            let src_box_ptr = src_box.as_ref().map(ptr::from_ref);
            for i in 0..plane_len {
                let src_loc = subresource_copy_location(src, src.calc_subresource_plane(src_mip, 0, src_planes[i]));
                let dst_loc = subresource_copy_location(dst, dst.calc_subresource_plane(dst_mip, 0, dst_planes[i]));
                // SAFETY: validated 3D texture-to-texture region copy on open command list; `src_box` outlives call.
                unsafe {
                    list.CopyTextureRegion(&dst_loc, dst_origin.x, dst_origin.y, dst_origin.z, &src_loc, src_box_ptr);
                }
            }
            self.stats.commands += plane_len as u32;
        } else {
            for i in 0..plane_len {
                let (sp, dp) = (src_planes[i], dst_planes[i]);
                let scale = if full_multi_planar && sp == 1 { 2u32 } else { 1u32 };
                let (sx, sy) = (src_origin.x / scale, src_origin.y / scale);
                let (dx, dy) = (dst_origin.x / scale, dst_origin.y / scale);
                let (sw, sh) = (size.width / scale, size.height / scale);
                let (ew, eh) = ((src_ext.width / scale).max(1), (src_ext.height / scale).max(1));
                for slice in 0..size.depth_or_array_layers {
                    let (src_layer, src_z) = if src_is_3d { (0, src_origin.z + slice) } else { (src_origin.z + slice, 0) };
                    let (dst_layer, dst_z) = if dst_is_3d { (0, dst_origin.z + slice) } else { (dst_origin.z + slice, 0) };
                    let full_slice = sx == 0
                        && sy == 0
                        && sw == ew
                        && sh == eh
                        && (!src_is_3d || (src_z == 0 && src_ext.depth_or_array_layers == 1));
                    let b = (!full_slice).then_some(D3D12_BOX {
                        left: sx, top: sy, front: src_z, right: sx + sw, bottom: sy + sh, back: src_z + 1,
                    });
                    let src_loc = subresource_copy_location(src, src.calc_subresource_plane(src_mip, src_layer, sp));
                    let dst_loc = subresource_copy_location(dst, dst.calc_subresource_plane(dst_mip, dst_layer, dp));
                    // SAFETY: validated per-slice texture-to-texture region copy on open command list; `b` outlives call.
                    unsafe {
                        list.CopyTextureRegion(&dst_loc, dx, dy, dst_z, &src_loc, b.as_ref().map(ptr::from_ref));
                    }
                }
            }
            self.stats.commands += size.depth_or_array_layers * (plane_len as u32);
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "copy_tests.rs"]
mod tests;
