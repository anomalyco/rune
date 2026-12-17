//! Validated DX12 buffer/texture copy commands with block-alignment checks, 256-byte pitch &
//! 512-byte offset validation, planar depth/stencil and YUV footprint resolution, `NULL` `pSrcBox`
//! on full-subresource slices, non-zero `array_layer` support, and `set_next_copy_subrects`.

#![allow(unsafe_code)]

use std::ops::Range;
use std::ptr;

use crate::win_com::d3d12::*;
use crate::win_com::{DXGI_FORMAT, DxWrapper};

use super::Dx12CommandEncoder;
use crate::dx12::upload::{
    BufferTextureCopyPlan, Dx12Buffer, Dx12Texture, ResolvedTextureCopyPlane, VolumeCopyPlan,
    is_full_subresource_slice, plan_buffer_texture_copy, resolve_dx12_texture_copy,
    subsampled_mip_extent,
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
                Offset: offset,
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
        self.queue_buffer_transition(dst, D3D12_RESOURCE_STATE_COPY_DEST);
        self.retained.buffers.push(src.clone());
        self.retained.buffers.push(dst.clone());
        let list = self.ensure_list()?;
        // SAFETY: validated buffer copy region on open command list.
        unsafe { list.CopyBufferRegion(&dst.resource, dst_offset, &src.resource, src_offset, size) };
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
        self.retained.textures.push(src.clone());
        self.retained.buffers.push(dst.clone());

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
        let (plane, _mip_ext, plan) = Self::validate_texture_buffer_copy(
            dst, mip_level, origin, aspect, src, layout, size, "copy_buffer_to_texture",
        )?;
        if size.width == 0 || size.height == 0 || size.depth_or_array_layers == 0 {
            return Ok(());
        }
        self.queue_buffer_transition(src, D3D12_RESOURCE_STATE_COPY_SOURCE);
        self.retained.buffers.push(src.clone());
        self.retained.textures.push(dst.clone());

        if dst.dimension == types::TextureDimension::D3 {
            self.record_subresource_use(dst, mip_level, 0)?;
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
                self.record_subresource_use(dst, mip_level, layer)?;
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
        let full_multi_planar =
            src.format.is_multi_planar_format() && src_aspect == types::TextureAspect::All;
        if full_multi_planar
            && ((src_origin.x | src_origin.y | dst_origin.x | dst_origin.y | size.width | size.height) & 1) != 0
        {
            return Err(Dx12Error::InvalidArgument(
                "copy_texture_to_texture multi-planar origin and size must align to 2x2".into(),
            ));
        }
        let requires_full = src_full || dst_full;
        if requires_full
            && (!is_full_subresource_slice(src.dimension, src_ext, src_origin, size)
                || !is_full_subresource_slice(dst.dimension, dst_ext, dst_origin, size))
        {
            return Err(Dx12Error::InvalidArgument(
                "copy_texture_to_texture depth-stencil copy must cover the full subresource".into(),
            ));
        }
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
        for layer in src_layers.clone() {
            self.record_subresource_use(src, src_mip, layer)?;
        }
        for layer in dst_layers.clone() {
            self.record_subresource_use(dst, dst_mip, layer)?;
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
        self.retained.textures.push(src.clone());
        self.retained.textures.push(dst.clone());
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
mod tests {
    use super::*;
    use crate::dx12::upload::{
        is_typeless_dxgi_format, resolve_texture_copy_plane, staged_texture_upload_layout,
    };
    use crate::types::{
        Extent3d, Origin3d, TexelCopyBufferLayout, TextureAspect as Ta, TextureDimension as Td,
        TextureFormat as Tf,
    };
    use crate::win_com::dxgi::*;

    #[test]
    fn planar_depth_stencil_and_nv12_resolve_exact_d3d12_plane_and_footprint_format() {
        let cases = [
            (Tf::Stencil8, DXGI_FORMAT_D24_UNORM_S8_UINT, Ta::All, 1, DXGI_FORMAT_R8_UINT, 1, (1, 1), true),
            (Tf::Stencil8, DXGI_FORMAT_R24G8_TYPELESS, Ta::StencilOnly, 1, DXGI_FORMAT_R8_UINT, 1, (1, 1), true),
            (Tf::Depth24PlusStencil8, DXGI_FORMAT_R24G8_TYPELESS, Ta::StencilOnly, 1, DXGI_FORMAT_R8_UINT, 1, (1, 1), true),
            (Tf::Depth32FloatStencil8, DXGI_FORMAT_R32G8X24_TYPELESS, Ta::StencilOnly, 1, DXGI_FORMAT_R8_UINT, 1, (1, 1), true),
            (Tf::Depth16Unorm, DXGI_FORMAT_R16_TYPELESS, Ta::All, 0, DXGI_FORMAT_R16_UNORM, 2, (1, 1), true),
            (Tf::Depth16Unorm, DXGI_FORMAT_D16_UNORM, Ta::DepthOnly, 0, DXGI_FORMAT_R16_UNORM, 2, (1, 1), true),
            (Tf::Depth32Float, DXGI_FORMAT_R32_TYPELESS, Ta::All, 0, DXGI_FORMAT_R32_FLOAT, 4, (1, 1), true),
            (Tf::Depth32Float, DXGI_FORMAT_D32_FLOAT, Ta::DepthOnly, 0, DXGI_FORMAT_R32_FLOAT, 4, (1, 1), true),
            (Tf::Depth32FloatStencil8, DXGI_FORMAT_R32G8X24_TYPELESS, Ta::DepthOnly, 0, DXGI_FORMAT_R32_FLOAT, 4, (1, 1), true),
            (Tf::NV12, DXGI_FORMAT_NV12, Ta::Plane0, 0, DXGI_FORMAT_R8_UNORM, 1, (1, 1), false),
            (Tf::NV12, DXGI_FORMAT_NV12, Ta::Plane1, 1, DXGI_FORMAT_R8G8_UNORM, 2, (2, 2), false),
            (Tf::P010, DXGI_FORMAT_P010, Ta::Plane0, 0, DXGI_FORMAT_R16_UNORM, 2, (1, 1), false),
            (Tf::P010, DXGI_FORMAT_P010, Ta::Plane1, 1, DXGI_FORMAT_R16G16_UNORM, 4, (2, 2), false),
        ];
        for (fmt, raw, aspect, plane, fp, bpb, sub, full) in cases {
            let got = resolve_texture_copy_plane(fmt, raw, 0, aspect).expect("valid planar copy");
            assert_eq!(
                got,
                ResolvedTextureCopyPlane {
                    plane,
                    footprint_format: fp,
                    bytes_per_block: bpb,
                    block_dim: (1, 1),
                    subsampling: sub,
                    requires_full_subresource: full,
                },
                "mismatch for ({fmt:?}, {aspect:?})",
            );
        }

        let invalid = [
            (Tf::Depth24Plus, Ta::All),
            (Tf::Depth24Plus, Ta::DepthOnly),
            (Tf::Depth24PlusStencil8, Ta::All),
            (Tf::Depth24PlusStencil8, Ta::DepthOnly),
            (Tf::Depth32FloatStencil8, Ta::All),
            (Tf::Stencil8, Ta::DepthOnly),
            (Tf::Depth16Unorm, Ta::StencilOnly),
            (Tf::Depth32Float, Ta::StencilOnly),
            (Tf::NV12, Ta::All),
            (Tf::NV12, Ta::Plane2),
            (Tf::P010, Ta::All),
            (Tf::P010, Ta::DepthOnly),
            (Tf::Rgba8Unorm, Ta::DepthOnly),
            (Tf::Rgba8Unorm, Ta::StencilOnly),
            (Tf::Rgba8Unorm, Ta::Plane0),
        ];
        for (fmt, aspect) in invalid {
            let res = resolve_texture_copy_plane(fmt, DXGI_FORMAT_UNKNOWN, 0, aspect);
            assert!(
                matches!(res, Err(Dx12Error::InvalidArgument(_))),
                "expected InvalidArgument for ({fmt:?}, {aspect:?}), got {res:?}",
            );
        }

        assert_eq!(resolve_texture_copy_planes(Tf::Stencil8, 0, Ta::All).unwrap(), ([1, 0], 1, true));
        assert_eq!(resolve_texture_copy_planes(Tf::Stencil8, 0, Ta::StencilOnly).unwrap(), ([1, 0], 1, true));
        assert_eq!(resolve_texture_copy_planes(Tf::Depth24PlusStencil8, 0, Ta::All).unwrap(), ([0, 1], 2, true));
        assert_eq!(resolve_texture_copy_planes(Tf::Depth24PlusStencil8, 0, Ta::DepthOnly).unwrap(), ([0, 0], 1, true));
        assert_eq!(resolve_texture_copy_planes(Tf::Depth24PlusStencil8, 0, Ta::StencilOnly).unwrap(), ([1, 0], 1, true));
        assert_eq!(resolve_texture_copy_planes(Tf::NV12, 0, Ta::All).unwrap(), ([0, 1], 2, false));
        assert_eq!(resolve_texture_copy_planes(Tf::P010, 0, Ta::Plane1).unwrap(), ([1, 0], 1, false));
        assert_eq!(resolve_texture_copy_planes(Tf::Rg8Unorm, 1, Ta::All).unwrap(), ([1, 0], 1, false));
        assert!(matches!(
            resolve_texture_copy_planes(Tf::Stencil8, 0, Ta::DepthOnly),
            Err(Dx12Error::InvalidArgument(_))
        ));
    }

    #[test]
    fn non_srgb_swapchain_resource_preserves_unorm_footprint_while_typeless_uses_view_format() {
        let swap = resolve_texture_copy_plane(
            Tf::Bgra8UnormSrgb, DXGI_FORMAT_B8G8R8A8_UNORM, 0, Ta::All,
        ).unwrap();
        assert_eq!(swap.footprint_format, DXGI_FORMAT_B8G8R8A8_UNORM);
        assert_eq!((swap.plane, swap.bytes_per_block, swap.block_dim, swap.requires_full_subresource), (0, 4, (1, 1), false));

        let typeless_bgra = resolve_texture_copy_plane(
            Tf::Bgra8UnormSrgb, DXGI_FORMAT_B8G8R8A8_TYPELESS, 0, Ta::All,
        ).unwrap();
        assert_eq!(typeless_bgra.footprint_format, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB);

        let typeless_bc1 = resolve_texture_copy_plane(
            Tf::Bc1RgbaUnormSrgb, DXGI_FORMAT_BC1_TYPELESS, 0, Ta::All,
        ).unwrap();
        assert_eq!(typeless_bc1.footprint_format, DXGI_FORMAT_BC1_UNORM_SRGB);
        assert_eq!((typeless_bc1.bytes_per_block, typeless_bc1.block_dim), (8, (4, 4)));

        let unknown = resolve_texture_copy_plane(
            Tf::Rgba8Unorm, DXGI_FORMAT_UNKNOWN, 0, Ta::All,
        ).unwrap();
        assert_eq!(unknown.footprint_format, DXGI_FORMAT_R8G8B8A8_UNORM);

        let wrapped_chroma = resolve_texture_copy_plane(
            Tf::Rg8Unorm, DXGI_FORMAT_NV12, 1, Ta::All,
        ).unwrap();
        assert_eq!((wrapped_chroma.plane, wrapped_chroma.footprint_format), (1, DXGI_FORMAT_R8G8_UNORM));

        assert!(is_typeless_dxgi_format(DXGI_FORMAT_R8G8B8A8_TYPELESS));
        assert!(is_typeless_dxgi_format(DXGI_FORMAT_B8G8R8A8_TYPELESS));
        assert!(is_typeless_dxgi_format(DXGI_FORMAT_R24G8_TYPELESS));
        assert!(is_typeless_dxgi_format(DXGI_FORMAT_R32G8X24_TYPELESS));
        assert!(is_typeless_dxgi_format(DXGI_FORMAT_BC7_TYPELESS));
        assert!(!is_typeless_dxgi_format(DXGI_FORMAT_B8G8R8A8_UNORM));
        assert!(!is_typeless_dxgi_format(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB));
        assert!(!is_typeless_dxgi_format(DXGI_FORMAT_UNKNOWN));
    }

    #[test]
    fn full_subresource_detection_omits_src_box_and_rejects_partial_depth_stencil_boxes() {
        let ext2d = Extent3d { width: 16, height: 12, depth_or_array_layers: 1 };
        assert!(resolve_copy_src_box(Td::D2, ext2d, Origin3d::ZERO, ext2d, false, "t").unwrap().is_none());
        assert!(resolve_copy_src_box(Td::D2, ext2d, Origin3d::ZERO, ext2d, true, "t").unwrap().is_none());

        let arr = Extent3d { width: 16, height: 12, depth_or_array_layers: 4 };
        let layer_origin = Origin3d { x: 0, y: 0, z: 2 };
        let one_layer = Extent3d { width: 16, height: 12, depth_or_array_layers: 1 };
        assert!(resolve_copy_src_box(Td::D2, arr, layer_origin, one_layer, true, "t").unwrap().is_none());

        let partial = Extent3d { width: 8, height: 6, depth_or_array_layers: 1 };
        let offset = Origin3d { x: 4, y: 2, z: 0 };
        let b = resolve_copy_src_box(Td::D2, ext2d, offset, partial, false, "t").unwrap().expect("color box");
        assert_eq!((b.left, b.top, b.front, b.right, b.bottom, b.back), (4, 2, 0, 12, 8, 1));

        assert!(matches!(
            resolve_copy_src_box(Td::D2, ext2d, Origin3d::ZERO, partial, true, "t"),
            Err(Dx12Error::InvalidArgument(_))
        ));
        assert!(matches!(
            resolve_copy_src_box(Td::D2, ext2d, offset, partial, true, "t"),
            Err(Dx12Error::InvalidArgument(_))
        ));

        let ext3d = Extent3d { width: 8, height: 8, depth_or_array_layers: 4 };
        assert!(resolve_copy_src_box(Td::D3, ext3d, Origin3d::ZERO, ext3d, false, "t").unwrap().is_none());
        let sub3d = Origin3d { x: 0, y: 0, z: 1 };
        let slice3d = Extent3d { width: 8, height: 8, depth_or_array_layers: 2 };
        let b3 = resolve_copy_src_box(Td::D3, ext3d, sub3d, slice3d, false, "t").unwrap().expect("3d box");
        assert_eq!((b3.left, b3.top, b3.front, b3.right, b3.bottom, b3.back), (0, 0, 1, 8, 8, 3));
    }

    #[test]
    fn self_copy_overlap_rejects_shared_subresources_and_allows_disjoint() {
        assert!(subresource_sets_overlap(0, &(0..2), &[0], 0, &(1..3), &[0]));
        assert!(subresource_sets_overlap(0, &(0..1), &[0, 1], 0, &(0..1), &[1]));
        assert!(subresource_sets_overlap(1, &(0..1), &[0], 1, &(0..1), &[0]));

        assert!(!subresource_sets_overlap(0, &(0..2), &[0], 1, &(0..2), &[0]));
        assert!(!subresource_sets_overlap(0, &(0..2), &[0], 0, &(2..4), &[0]));
        assert!(!subresource_sets_overlap(0, &(0..1), &[0], 0, &(0..1), &[1]));
        assert!(!subresource_sets_overlap(0, &(0..0), &[0], 0, &(0..0), &[0]));
    }

    #[test]
    fn placement_alignment_validates_multi_layer_stride_and_pads_staged_uploads() {
        let one_row_2d = Extent3d { width: 4, height: 1, depth_or_array_layers: 2 };
        let layout = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(1) };
        assert!(matches!(
            plan_buffer_texture_copy(Td::D2, one_row_2d, (1, 1), 4, false, 4096, layout),
            Err(Dx12Error::InvalidArgument(_))
        ));

        let single_layer = Extent3d { depth_or_array_layers: 1, ..one_row_2d };
        assert!(plan_buffer_texture_copy(Td::D2, single_layer, (1, 1), 4, false, 256, layout).is_ok());

        let bad_off = TexelCopyBufferLayout { offset: 256, ..layout };
        assert!(matches!(
            plan_buffer_texture_copy(Td::D2, single_layer, (1, 1), 4, false, 4096, bad_off),
            Err(Dx12Error::InvalidArgument(_))
        ));

        let aligned_layout = TexelCopyBufferLayout { offset: 512, bytes_per_row: Some(256), rows_per_image: Some(2) };
        let ok = plan_buffer_texture_copy(Td::D2, one_row_2d, (1, 1), 4, false, 2048, aligned_layout).unwrap();
        assert_eq!((ok.row_pitch, ok.slice_bytes), (256, 512));

        assert_eq!(staged_texture_upload_layout(Td::D2, 256, 1, 2).unwrap(), (512, 768));
        assert_eq!(staged_texture_upload_layout(Td::D2, 256, 1, 1).unwrap(), (256, 256));
        assert_eq!(staged_texture_upload_layout(Td::D2, 256, 3, 2).unwrap(), (1024, 1792));
        assert_eq!(staged_texture_upload_layout(Td::D3, 256, 1, 3).unwrap(), (256, 768));
    }

    #[test]
    fn volume_copy_plan_handles_padded_rows_per_image() {
        let vol = Extent3d { width: 4, height: 2, depth_or_array_layers: 2 };
        let tight = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(2) };
        assert_eq!(
            plan_buffer_texture_copy(Td::D3, vol, (1, 1), 4, false, 2048, tight).unwrap().volume,
            VolumeCopyPlan::Single { footprint_height: 2, padded: false }
        );

        let one_z = Extent3d { depth_or_array_layers: 1, ..vol };
        let padded_one = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(4) };
        assert_eq!(
            plan_buffer_texture_copy(Td::D3, one_z, (1, 1), 4, false, 272, padded_one).unwrap().volume,
            VolumeCopyPlan::Single { footprint_height: 2, padded: false }
        );

        let odd_stride = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(3) };
        assert_eq!(
            plan_buffer_texture_copy(Td::D3, vol, (1, 1), 4, false, 1536, odd_stride).unwrap().volume,
            VolumeCopyPlan::Single { footprint_height: 3, padded: true }
        );
        assert!(matches!(
            plan_buffer_texture_copy(Td::D3, vol, (1, 1), 4, false, 1040, odd_stride),
            Err(Dx12Error::InvalidArgument(_))
        ));

        let bc_vol = Extent3d { width: 8, height: 4, depth_or_array_layers: 2 };
        assert_eq!(
            plan_buffer_texture_copy(Td::D3, bc_vol, (4, 4), 8, false, 2048, odd_stride).unwrap().volume,
            VolumeCopyPlan::Single { footprint_height: 12, padded: true }
        );

        assert_eq!(
            plan_buffer_texture_copy(Td::D3, vol, (1, 1), 4, false, 1296, padded_one).unwrap().volume,
            VolumeCopyPlan::PerSlice
        );

        let tall = TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(2050) };
        assert_eq!(
            plan_buffer_texture_copy(Td::D3, vol, (1, 1), 4, false, 2_000_000, tall).unwrap().volume,
            VolumeCopyPlan::PerSlice
        );

        let b = box_from_origin_size(Origin3d::ZERO, vol);
        assert_eq!((b.left, b.top, b.front, b.right, b.bottom, b.back), (0, 0, 0, 4, 2, 2));
    }

    #[test]
    fn typeless_dxgi_format_covers_all_standard_typeless_formats() {
        let typeless = [
            DXGI_FORMAT_R32G32B32A32_TYPELESS,
            DXGI_FORMAT_R32G32B32_TYPELESS,
            DXGI_FORMAT_R16G16B16A16_TYPELESS,
            DXGI_FORMAT_R32G32_TYPELESS,
            DXGI_FORMAT_R32G8X24_TYPELESS,
            DXGI_FORMAT_R10G10B10A2_TYPELESS,
            DXGI_FORMAT_R8G8B8A8_TYPELESS,
            DXGI_FORMAT_R16G16_TYPELESS,
            DXGI_FORMAT_R32_TYPELESS,
            DXGI_FORMAT_R24G8_TYPELESS,
            DXGI_FORMAT_R8G8_TYPELESS,
            DXGI_FORMAT_R16_TYPELESS,
            DXGI_FORMAT_R8_TYPELESS,
            DXGI_FORMAT_BC1_TYPELESS,
            DXGI_FORMAT_BC2_TYPELESS,
            DXGI_FORMAT_BC3_TYPELESS,
            DXGI_FORMAT_BC4_TYPELESS,
            DXGI_FORMAT_BC5_TYPELESS,
            DXGI_FORMAT_B8G8R8A8_TYPELESS,
            DXGI_FORMAT_B8G8R8X8_TYPELESS,
            DXGI_FORMAT_BC6H_TYPELESS,
            DXGI_FORMAT_BC7_TYPELESS,
        ];
        for fmt in typeless {
            assert!(is_typeless_dxgi_format(fmt), "expected typeless for {fmt:?}");
        }
        for fmt in [
            DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
            DXGI_FORMAT_X32_TYPELESS_G8X24_UINT,
            DXGI_FORMAT_R24_UNORM_X8_TYPELESS,
            DXGI_FORMAT_X24_TYPELESS_G8_UINT,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            DXGI_FORMAT_R16G16_UNORM,
            DXGI_FORMAT_R8G8_UNORM,
            DXGI_FORMAT_BC4_UNORM,
            DXGI_FORMAT_BC5_UNORM,
            DXGI_FORMAT_BC6H_UF16,
            DXGI_FORMAT_NV12,
            DXGI_FORMAT_P010,
            DXGI_FORMAT_UNKNOWN,
        ] {
            assert!(!is_typeless_dxgi_format(fmt), "expected non-typeless-resource for {fmt:?}");
        }
    }

    #[test]
    fn subsampled_mip_extent_rejects_odd_nv12_p010_dimensions() {
        for fmt in [Tf::NV12, Tf::P010] {
            for sub in [(1, 1), (2, 2)] {
                for (w, h) in [(5, 4), (4, 5), (3, 4), (1, 1), (5, 7)] {
                    let ext = Extent3d { width: w, height: h, depth_or_array_layers: 1 };
                    assert!(
                        matches!(subsampled_mip_extent(fmt, ext, sub, "t"), Err(Dx12Error::InvalidArgument(_))),
                        "expected odd rejection for ({fmt:?}, {w}x{h}, sub={sub:?})"
                    );
                }
            }
            let even = Extent3d { width: 6, height: 4, depth_or_array_layers: 2 };
            assert_eq!(subsampled_mip_extent(fmt, even, (1, 1), "t").unwrap(), even);
            assert_eq!(
                subsampled_mip_extent(fmt, even, (2, 2), "t").unwrap(),
                Extent3d { width: 3, height: 2, depth_or_array_layers: 2 }
            );
        }
        assert_eq!(
            subsampled_mip_extent(Tf::NV12, Extent3d { width: 2, height: 2, depth_or_array_layers: 1 }, (2, 2), "t").unwrap(),
            Extent3d { width: 1, height: 1, depth_or_array_layers: 1 }
        );
        assert_eq!(
            subsampled_mip_extent(Tf::Rgba8Unorm, Extent3d { width: 3, height: 5, depth_or_array_layers: 1 }, (1, 1), "t").unwrap(),
            Extent3d { width: 3, height: 5, depth_or_array_layers: 1 }
        );
    }
}
