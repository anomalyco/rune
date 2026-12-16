//! Validated DX12 buffer/texture copy commands with block-alignment checks, 256-byte pitch &
//! 512-byte offset validation, non-zero `array_layer` support, and `set_next_copy_subrects`.

#![allow(unsafe_code)]

use crate::win_com::d3d12::*;

use super::Dx12CommandEncoder;
use crate::dx12::upload::{Dx12Buffer, Dx12Texture};
use crate::dx12::{Dx12Error, borrow_interface_temporarily, map_texture_format};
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
        buf: &Dx12Buffer,
        layout: types::TexelCopyBufferLayout,
        size: types::Extent3d,
    ) -> Result<(u32, u32, u64), Dx12Error> {
        if mip_level >= tex.mip_level_count {
            return Err(Dx12Error::InvalidArgument("texture copy mip_level out of range".into()));
        }
        let (bw, bh) = tex.format.block_dimensions();
        let bpb = tex
            .format
            .block_copy_size(None)
            .ok_or_else(|| Dx12Error::InvalidArgument("unsupported texture copy format".into()))?;
        let mip_ext = tex.size.mip_level_size(mip_level, tex.dimension);
        let end_x = origin.x.checked_add(size.width)
            .ok_or_else(|| Dx12Error::InvalidArgument("texture copy x + width overflow".into()))?;
        let end_y = origin.y.checked_add(size.height)
            .ok_or_else(|| Dx12Error::InvalidArgument("texture copy y + height overflow".into()))?;
        let end_z = origin.z.checked_add(size.depth_or_array_layers)
            .ok_or_else(|| Dx12Error::InvalidArgument("texture copy z + depth overflow".into()))?;
        if end_x > mip_ext.width || end_y > mip_ext.height || end_z > mip_ext.depth_or_array_layers {
            return Err(Dx12Error::InvalidArgument("texture copy exceeds mip extent".into()));
        }
        if origin.x % bw != 0 || origin.y % bh != 0 || size.width % bw != 0 || size.height % bh != 0
        {
            return Err(Dx12Error::InvalidArgument(
                "texture copy origin/size must align to format block dimensions".into(),
            ));
        }
        let width_blocks = size.width / bw;
        let height_blocks = size.height / bh;
        let dense_row = width_blocks
            .checked_mul(bpb)
            .ok_or_else(|| Dx12Error::InvalidArgument("texture copy row size overflow".into()))?;
        let row_pitch = layout.bytes_per_row.unwrap_or(dense_row);
        if row_pitch < dense_row {
            return Err(Dx12Error::InvalidArgument("bytes_per_row smaller than dense row".into()));
        }
        if row_pitch % D3D12_TEXTURE_DATA_PITCH_ALIGNMENT != 0 {
            return Err(Dx12Error::InvalidArgument(
                "D3D12 texture copy bytes_per_row must be a multiple of 256".into(),
            ));
        }
        if layout.offset % u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT) != 0 {
            return Err(Dx12Error::InvalidArgument(
                "D3D12 texture copy buffer offset must be a multiple of 512".into(),
            ));
        }
        let rows_per_image = layout.rows_per_image.unwrap_or(height_blocks);
        if rows_per_image < height_blocks {
            return Err(Dx12Error::InvalidArgument("rows_per_image smaller than height blocks".into()));
        }
        let slice_bytes = u64::from(row_pitch)
            .checked_mul(u64::from(rows_per_image))
            .ok_or_else(|| Dx12Error::InvalidArgument("texture copy slice stride overflow".into()))?;
        let last_slice_bytes = if height_blocks == 0 {
            0
        } else {
            u64::from(row_pitch)
                .checked_mul(u64::from(height_blocks - 1))
                .and_then(|v| v.checked_add(u64::from(dense_row)))
                .ok_or_else(|| Dx12Error::InvalidArgument("texture copy tail bytes overflow".into()))?
        };
        let total = if size.depth_or_array_layers == 0 {
            0
        } else {
            slice_bytes
                .checked_mul(u64::from(size.depth_or_array_layers - 1))
                .and_then(|v| v.checked_add(last_slice_bytes))
                .ok_or_else(|| Dx12Error::InvalidArgument("texture copy total bytes overflow".into()))?
        };
        let buf_end = layout
            .offset
            .checked_add(total)
            .ok_or_else(|| Dx12Error::InvalidArgument("texture copy buffer end overflow".into()))?;
        if buf_end > buf.size() {
            return Err(Dx12Error::InvalidArgument("texture copy exceeds buffer size".into()));
        }
        Ok((row_pitch, rows_per_image, slice_bytes))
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
        let (row_pitch, _rows_per_img, slice_bytes) =
            Self::validate_texture_buffer_copy(src, mip_level, origin, dst, layout, size)?;
        self.queue_buffer_transition(dst, D3D12_RESOURCE_STATE_COPY_DEST);
        self.retained.textures.push(src.clone());
        self.retained.buffers.push(dst.clone());

        if src.dimension == types::TextureDimension::D3 {
            if size.depth_or_array_layers > 0 {
                self.record_subresource_use(src, mip_level, 0)?;
            }
            let sub = src.calc_subresource(mip_level, 0);
            self.queue_texture_subresource(src, sub, D3D12_RESOURCE_STATE_COPY_SOURCE);
            let list = self.ensure_list()?;
            let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: `src` is kept in `self.retained.textures`.
                pResource: unsafe { borrow_interface_temporarily(&src.resource) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
            };
            let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: `dst` is kept in `self.retained.buffers`.
                pResource: unsafe { borrow_interface_temporarily(&dst.resource) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: layout.offset,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: map_texture_format(src.format),
                            Width: size.width,
                            Height: size.height,
                            Depth: size.depth_or_array_layers,
                            RowPitch: row_pitch,
                        },
                    },
                },
            };
            let src_box = D3D12_BOX {
                left: origin.x,
                top: origin.y,
                front: origin.z,
                right: origin.x + size.width,
                bottom: origin.y + size.height,
                back: origin.z + size.depth_or_array_layers,
            };
            // SAFETY: validated 3D texture-to-buffer copy on open command list.
            unsafe { list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, Some(&src_box)) };
            self.stats.commands += 1;
        } else {
            let end_layer = (origin.z + size.depth_or_array_layers).min(src.array_layer_count);
            for layer in origin.z..end_layer {
                self.record_subresource_use(src, mip_level, layer)?;
            }
            for layer_idx in 0..size.depth_or_array_layers {
                let sub = src.calc_subresource(mip_level, origin.z + layer_idx);
                self.queue_texture_subresource(src, sub, D3D12_RESOURCE_STATE_COPY_SOURCE);
            }
            let list = self.ensure_list()?;
            let src_box = D3D12_BOX {
                left: origin.x,
                top: origin.y,
                front: 0,
                right: origin.x + size.width,
                bottom: origin.y + size.height,
                back: 1,
            };
            for layer_idx in 0..size.depth_or_array_layers {
                let sub = src.calc_subresource(mip_level, origin.z + layer_idx);
                let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                    // SAFETY: `src` is kept in `self.retained.textures`.
                    pResource: unsafe { borrow_interface_temporarily(&src.resource) },
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
                };
                let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                    // SAFETY: `dst` is kept in `self.retained.buffers`.
                    pResource: unsafe { borrow_interface_temporarily(&dst.resource) },
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: layout.offset + u64::from(layer_idx) * slice_bytes,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: map_texture_format(src.format),
                                Width: size.width,
                                Height: size.height,
                                Depth: 1,
                                RowPitch: row_pitch,
                            },
                        },
                    },
                };
                // SAFETY: validated per-layer texture-to-buffer copy on open command list.
                unsafe { list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, Some(&src_box)) };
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
        let (row_pitch, _rows_per_img, slice_bytes) =
            Self::validate_texture_buffer_copy(dst, mip_level, origin, src, layout, size)?;
        self.queue_buffer_transition(src, D3D12_RESOURCE_STATE_COPY_SOURCE);
        self.retained.buffers.push(src.clone());
        self.retained.textures.push(dst.clone());

        if dst.dimension == types::TextureDimension::D3 {
            if size.depth_or_array_layers > 0 {
                self.record_subresource_use(dst, mip_level, 0)?;
            }
            let sub = dst.calc_subresource(mip_level, 0);
            self.queue_texture_subresource(dst, sub, D3D12_RESOURCE_STATE_COPY_DEST);
            let list = self.ensure_list()?;
            let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: `src` is kept in `self.retained.buffers`.
                pResource: unsafe { borrow_interface_temporarily(&src.resource) },
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: layout.offset,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                            Format: map_texture_format(dst.format),
                            Width: size.width,
                            Height: size.height,
                            Depth: size.depth_or_array_layers,
                            RowPitch: row_pitch,
                        },
                    },
                },
            };
            let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                // SAFETY: `dst` is kept in `self.retained.textures`.
                pResource: unsafe { borrow_interface_temporarily(&dst.resource) },
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
            };
            // SAFETY: validated 3D buffer-to-texture copy on open command list.
            unsafe { list.CopyTextureRegion(&dst_loc, origin.x, origin.y, origin.z, &src_loc, None) };
            self.stats.commands += 1;
        } else {
            let end_layer = (origin.z + size.depth_or_array_layers).min(dst.array_layer_count);
            for layer in origin.z..end_layer {
                self.record_subresource_use(dst, mip_level, layer)?;
            }
            for layer_idx in 0..size.depth_or_array_layers {
                let sub = dst.calc_subresource(mip_level, origin.z + layer_idx);
                self.queue_texture_subresource(dst, sub, D3D12_RESOURCE_STATE_COPY_DEST);
            }
            let list = self.ensure_list()?;
            for layer_idx in 0..size.depth_or_array_layers {
                let sub = dst.calc_subresource(mip_level, origin.z + layer_idx);
                let src_loc = D3D12_TEXTURE_COPY_LOCATION {
                    // SAFETY: `src` is kept in `self.retained.buffers`.
                    pResource: unsafe { borrow_interface_temporarily(&src.resource) },
                    Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                        PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                            Offset: layout.offset + u64::from(layer_idx) * slice_bytes,
                            Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                                Format: map_texture_format(dst.format),
                                Width: size.width,
                                Height: size.height,
                                Depth: 1,
                                RowPitch: row_pitch,
                            },
                        },
                    },
                };
                let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
                    // SAFETY: `dst` is kept in `self.retained.textures`.
                    pResource: unsafe { borrow_interface_temporarily(&dst.resource) },
                    Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                    Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: sub },
                };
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
        label: &str,
    ) -> Result<(), Dx12Error> {
        if mip >= tex.mip_level_count {
            return Err(Dx12Error::InvalidArgument(format!("{label} mip_level out of range")));
        }
        let ext = tex.size.mip_level_size(mip, tex.dimension);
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
        Ok(())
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
        let subrects = dst.take_copy_subrects();
        Self::validate_copy_extent(src, src_mip, src_origin, size, "copy_texture_to_texture src")?;
        Self::validate_copy_extent(dst, dst_mip, dst_origin, size, "copy_texture_to_texture dst")?;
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
        for layer in src_layers.clone() {
            self.record_subresource_use(src, src_mip, layer)?;
        }
        for layer in dst_layers.clone() {
            self.record_subresource_use(dst, dst_mip, layer)?;
        }
        for layer in src_layers {
            let sub = src.calc_subresource(src_mip, layer);
            self.queue_texture_subresource(src, sub, D3D12_RESOURCE_STATE_COPY_SOURCE);
        }
        for layer in dst_layers {
            let sub = dst.calc_subresource(dst_mip, layer);
            self.queue_texture_subresource(dst, sub, D3D12_RESOURCE_STATE_COPY_DEST);
        }
        self.retained.textures.push(src.clone());
        self.retained.textures.push(dst.clone());
        let list = self.ensure_list()?;
        let use_subrects = !subrects.is_empty()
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
            let src_loc = subresource_copy_location(src, src.calc_subresource(0, 0));
            let dst_loc = subresource_copy_location(dst, dst.calc_subresource(0, 0));
            let count = subrects.len() as u32;
            for [x, y, w, h] in subrects {
                let b = D3D12_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 };
                // SAFETY: validated subrect inside `src` and `dst`.
                unsafe { list.CopyTextureRegion(&dst_loc, x, y, 0, &src_loc, Some(&b)) };
            }
            self.stats.commands += count;
        } else if src_is_3d && dst_is_3d {
            let src_loc = subresource_copy_location(src, src.calc_subresource(src_mip, 0));
            let dst_loc = subresource_copy_location(dst, dst.calc_subresource(dst_mip, 0));
            let b = D3D12_BOX {
                left: src_origin.x,
                top: src_origin.y,
                front: src_origin.z,
                right: src_origin.x + size.width,
                bottom: src_origin.y + size.height,
                back: src_origin.z + size.depth_or_array_layers,
            };
            // SAFETY: validated 3D texture-to-texture region copy on open command list.
            unsafe {
                list.CopyTextureRegion(&dst_loc, dst_origin.x, dst_origin.y, dst_origin.z, &src_loc, Some(&b));
            }
            self.stats.commands += 1;
        } else {
            for slice in 0..size.depth_or_array_layers {
                let (src_layer, src_z) = if src_is_3d { (0, src_origin.z + slice) } else { (src_origin.z + slice, 0) };
                let (dst_layer, dst_z) = if dst_is_3d { (0, dst_origin.z + slice) } else { (dst_origin.z + slice, 0) };
                let src_loc = subresource_copy_location(src, src.calc_subresource(src_mip, src_layer));
                let dst_loc = subresource_copy_location(dst, dst.calc_subresource(dst_mip, dst_layer));
                let b = D3D12_BOX {
                    left: src_origin.x,
                    top: src_origin.y,
                    front: src_z,
                    right: src_origin.x + size.width,
                    bottom: src_origin.y + size.height,
                    back: src_z + 1,
                };
                // SAFETY: validated per-slice texture-to-texture region copy on open command list.
                unsafe {
                    list.CopyTextureRegion(&dst_loc, dst_origin.x, dst_origin.y, dst_z, &src_loc, Some(&b));
                }
            }
            self.stats.commands += size.depth_or_array_layers;
        }
        Ok(())
    }

}
