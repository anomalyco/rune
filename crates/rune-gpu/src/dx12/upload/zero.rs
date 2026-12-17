//! Zero-initialization helpers for recycled DX12 placed `DEFAULT` buffers and non-RT/DS textures,
//! plus upload-backed full-subresource texture clears when no RTV/DSV descriptor exists.

#![allow(unsafe_code)]

use crate::dx12::command::{LazyInitShadow, RetainedResources};
use crate::dx12::{Dx12Error, borrow_interface_temporarily};
use crate::types;
use crate::win_com::DXGI_FORMAT;
use crate::win_com::d3d12::*;

use super::{
    Dx12Buffer, Dx12Texture, UploadRing, UploadSlice, is_full_subresource_slice,
    resolve_dx12_texture_copy, resolve_texture_copy_plane, subsampled_mip_extent,
};

/// Upper bound on a single zero-fill upload slice; larger ranges repeat copies from one slice.
const ZERO_BUFFER_CHUNK: u64 = 256 * 1024;

/// Prepared upload-backed zero copy for a single texture `(mip, layer, plane)` subresource.
pub(crate) struct PreparedZeroSubresource {
    pub(crate) subresource: u32,
    slice: UploadSlice,
    footprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
}

fn copy_zero_range(
    list: &ID3D12GraphicsCommandList,
    dst: &ID3D12Resource,
    mut dst_offset: u64,
    mut remaining: u64,
    zero: &UploadSlice,
) {
    let (src, src_offset, chunk) =
        (&zero.upload_ref.resource, zero.upload_ref.offset, zero.upload_ref.size);
    while remaining > 0 {
        let n = remaining.min(chunk);
        // SAFETY: `dst_offset..dst_offset + n` lies within `dst` (in `COPY_DEST`), and `zero`
        // points to a live, zero-filled `UPLOAD` slice retained until GPU fence completion.
        unsafe { list.CopyBufferRegion(dst, dst_offset, src, src_offset, n) };
        dst_offset += n;
        remaining -= n;
    }
}

/// Zero-fills the uncovered prefix `0..dst_offset` and suffix `(dst_offset + size)..aligned_size`
/// of a `COPY_DEST` buffer `dst`, allocating no upload slice when `dst_offset == 0 && size == dst.aligned_size`.
pub(crate) fn zero_buffer_uncovered(
    device: &ID3D12Device,
    ring: &UploadRing,
    list: &ID3D12GraphicsCommandList,
    dst: &Dx12Buffer,
    dst_offset: u64,
    size: u64,
    retained: &mut RetainedResources,
) -> Result<(), Dx12Error> {
    let prefix = dst_offset.min(dst.aligned_size);
    let covered_end = dst_offset.saturating_add(size).min(dst.aligned_size);
    let suffix = dst.aligned_size.saturating_sub(covered_end);
    let max_len = prefix.max(suffix);
    if max_len == 0 {
        return Ok(());
    }
    let mut zero = ring.alloc_upload_slice(device, max_len.min(ZERO_BUFFER_CHUNK), 4)?;
    zero.as_mut_slice().fill(0);
    copy_zero_range(list, &dst.resource, 0, prefix, &zero);
    copy_zero_range(list, &dst.resource, covered_end, suffix, &zero);
    retained.upload_slices.push(zero);
    Ok(())
}

/// Transitions and zero-fills the full `aligned_size` of each recycled buffer in `bufs` on `list`.
pub(crate) fn zero_buffers_direct(
    device: &ID3D12Device,
    ring: &UploadRing,
    list: &ID3D12GraphicsCommandList,
    bufs: &[&Dx12Buffer],
    shadow: &mut LazyInitShadow,
    retained: &mut RetainedResources,
) -> Result<(), Dx12Error> {
    for &buf in bufs {
        shadow.save_buf_state(buf);
        buf.transition_on(list, D3D12_RESOURCE_STATE_COPY_DEST);
        zero_buffer_uncovered(device, ring, list, buf, 0, 0, retained)?;
        retained.buffers.push(buf.clone());
    }
    Ok(())
}

/// Expands `TextureAspect::All` into per-plane copy aspects for multi-planar and combined
/// depth-stencil formats; returns `[aspect]` for single-plane formats or explicit plane aspects.
pub(crate) fn zero_texture_aspects(
    format: types::TextureFormat,
    aspect: types::TextureAspect,
) -> ([types::TextureAspect; 2], usize) {
    use types::TextureAspect as Ta;
    if format.is_multi_planar_format() && aspect == Ta::All {
        ([Ta::Plane0, Ta::Plane1], 2)
    } else if format.has_depth_aspect() && format.has_stencil_aspect() && aspect == Ta::All {
        ([Ta::DepthOnly, Ta::StencilOnly], 2)
    } else {
        ([aspect, aspect], 1)
    }
}

/// Returns `true` when every tracked aspect and mip of a `NonRtDsTextures` descriptor resolves
/// through [`resolve_texture_copy_plane`] and can be zero-initialized via `CopyTextureRegion`
/// without an RTV/DSV descriptor (formats such as `Depth24Plus` and `Depth24PlusStencil8` fail
/// depth-plane buffer copies and fall back to OS-zeroed committed allocations instead).
pub(crate) fn can_zero_via_copy(
    format: types::TextureFormat,
    raw_res_format: DXGI_FORMAT,
    dimension: types::TextureDimension,
    size: types::Extent3d,
    mips: u32,
    sample_count: u32,
) -> bool {
    if sample_count != 1 {
        return false;
    }
    let (aspects, len) = zero_texture_aspects(format, types::TextureAspect::All);
    aspects[..len].iter().all(|&aspect| {
        resolve_texture_copy_plane(format, raw_res_format, 0, aspect).is_ok_and(|r| {
            !format.is_multi_planar_format()
                || (0..mips).all(|m| {
                    subsampled_mip_extent(format, size.mip_level_size(m, dimension), r.subsampling, "").is_ok()
                })
        })
    })
}

/// Allocates a 512-byte-aligned zero-filled upload slice and 256-byte-row-pitched footprint
/// covering `(mip, layer, aspect)` of `texture` (block-padding small BC mips to full blocks).
pub(crate) fn prepare_zero_texture_subresource(
    device: &ID3D12Device,
    ring: &UploadRing,
    texture: &Dx12Texture,
    mip: u32,
    layer: u32,
    aspect: types::TextureAspect,
) -> Result<PreparedZeroSubresource, Dx12Error> {
    if texture.sample_count != 1 {
        return Err(Dx12Error::InvalidArgument(
            "cannot zero-copy a multisampled texture subresource".into(),
        ));
    }
    let layer = if texture.dimension == types::TextureDimension::D3 { 0 } else { layer };
    let resolved = resolve_dx12_texture_copy(texture, aspect)?;
    let mip_ext = resolved.mip_extent(texture, mip)?;
    let (bw, bh) = resolved.block_dim;
    let width_blocks = mip_ext.width.div_ceil(bw);
    let height_blocks = mip_ext.height.div_ceil(bh);
    let fp_width = width_blocks
        .checked_mul(bw)
        .ok_or_else(|| Dx12Error::InvalidArgument("zero texture footprint width overflow".into()))?;
    let fp_height = height_blocks
        .checked_mul(bh)
        .ok_or_else(|| Dx12Error::InvalidArgument("zero texture footprint height overflow".into()))?;
    let fp_depth =
        if texture.dimension == types::TextureDimension::D3 { mip_ext.depth_or_array_layers } else { 1 };
    let dense_row = width_blocks
        .checked_mul(resolved.bytes_per_block)
        .ok_or_else(|| Dx12Error::InvalidArgument("zero texture row size overflow".into()))?;
    let pitch_mask = D3D12_TEXTURE_DATA_PITCH_ALIGNMENT - 1;
    let row_pitch = dense_row
        .checked_add(pitch_mask)
        .ok_or_else(|| Dx12Error::InvalidArgument("zero texture row pitch overflow".into()))?
        & !pitch_mask;
    let total_bytes = u64::from(row_pitch)
        .checked_mul(u64::from(height_blocks))
        .and_then(|v| v.checked_mul(u64::from(fp_depth)))
        .ok_or_else(|| Dx12Error::InvalidArgument("zero texture byte size overflow".into()))?;
    let mut slice = ring.alloc_upload_slice(
        device,
        total_bytes,
        u64::from(D3D12_TEXTURE_DATA_PLACEMENT_ALIGNMENT),
    )?;
    slice.as_mut_slice().fill(0);
    let footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
        Offset: slice.upload_ref.offset,
        Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
            Format: resolved.footprint_format,
            Width: fp_width,
            Height: fp_height,
            Depth: fp_depth,
            RowPitch: row_pitch,
        },
    };
    let subresource = texture.calc_subresource_plane(mip, layer, resolved.plane);
    Ok(PreparedZeroSubresource { subresource, slice, footprint })
}

/// Emits a full-subresource `CopyTextureRegion` from `prepared` into `texture` (already in
/// `COPY_DEST`) and retains both the upload slice and `texture` until GPU completion.
pub(crate) fn copy_prepared_zero_subresource(
    list: &ID3D12GraphicsCommandList,
    texture: &Dx12Texture,
    prepared: PreparedZeroSubresource,
    retained: &mut RetainedResources,
) {
    let src_loc = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: `prepared.slice` outlives this call and is retained until GPU fence completion.
        pResource: unsafe { borrow_interface_temporarily(&prepared.slice.upload_ref.resource) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: prepared.footprint },
    };
    let dst_loc = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: `texture` outlives this call and is retained until GPU fence completion.
        pResource: unsafe { borrow_interface_temporarily(&texture.resource) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: prepared.subresource },
    };
    // SAFETY: validated full-subresource copy from a 512-byte-aligned zeroed slice into `COPY_DEST`.
    unsafe { list.CopyTextureRegion(&dst_loc, 0, 0, 0, &src_loc, None) };
    retained.upload_slices.push(prepared.slice);
    retained.textures.push(texture.clone());
}

/// Transitions and zero-fills the uninitialized plane(s) of `(mip, layer)` on a texture without
/// an RTV/DSV clear view using upload-ring `CopyTextureRegion` copies.
pub(crate) fn emit_non_rtds_zero_subresource(
    device: &ID3D12Device,
    ring: &UploadRing,
    list: &ID3D12GraphicsCommandList,
    texture: &Dx12Texture,
    mip: u32,
    layer: u32,
    dsv_flags: D3D12_CLEAR_FLAGS,
    shadow: &mut LazyInitShadow,
    retained: &mut RetainedResources,
) -> Result<(), Dx12Error> {
    use types::TextureAspect as Ta;
    let (aspects, len) = if texture.format.is_multi_planar_format() {
        ([Ta::Plane0, Ta::Plane1], 2)
    } else if texture.format.has_depth_aspect() && texture.format.has_stencil_aspect() {
        let mut out = [Ta::All; 2];
        let mut n = 0;
        if (dsv_flags.0 & D3D12_CLEAR_FLAG_DEPTH.0) != 0 {
            out[n] = Ta::DepthOnly;
            n += 1;
        }
        if (dsv_flags.0 & D3D12_CLEAR_FLAG_STENCIL.0) != 0 {
            out[n] = Ta::StencilOnly;
            n += 1;
        }
        (out, n)
    } else {
        ([Ta::All, Ta::All], 1)
    };
    if len == 0 {
        return Ok(());
    }
    let mut prepared: [Option<PreparedZeroSubresource>; 2] = [None, None];
    for (slot, &aspect) in prepared.iter_mut().zip(&aspects[..len]) {
        *slot = Some(prepare_zero_texture_subresource(device, ring, texture, mip, layer, aspect)?);
    }
    shadow.save_tex_state(texture);
    for item in prepared.into_iter().flatten() {
        texture.transition_subresource_on(list, item.subresource, D3D12_RESOURCE_STATE_COPY_DEST);
        copy_prepared_zero_subresource(list, texture, item, retained);
    }
    Ok(())
}

/// Returns `true` when overwriting `(origin, size)` of `mip_ext` on a non-RT/DS color texture
/// completely replaces every tracked plane of the subresource, so lazy zero-init can be skipped.
#[inline]
pub(crate) fn can_skip_non_rtds_init(
    dst: &Dx12Texture,
    all_planes: bool,
    mip_ext: types::Extent3d,
    origin: types::Origin3d,
    size: types::Extent3d,
) -> bool {
    !dst.usage.contains(types::TextureUsages::RENDER_ATTACHMENT)
        && !dst.format.has_depth_aspect()
        && !dst.format.has_stencil_aspect()
        && (!dst.format.is_multi_planar_format() || all_planes)
        && is_full_subresource_slice(dst.dimension, mip_ext, origin, size)
}
