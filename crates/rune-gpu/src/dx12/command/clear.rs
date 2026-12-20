//! Explicit DX12 buffer/texture clear commands and exact-slice RTV/DSV descriptor builders.

#![allow(unsafe_code)]

use std::ops::Range;

use crate::dx12::upload::{
    Dx12Buffer, Dx12Texture, Dx12TextureView, acquire_zero_buffer, copy_prepared_zero_subresource,
    copy_zero_buffer_range, prepare_zero_texture_subresource, zero_texture_aspects,
};
use crate::dx12::{Dx12Error, map_texture_format, map_texture_format_srv};
use crate::types;
use crate::win_com::d3d12::*;

use super::{Dx12CommandEncoder, PendingBarrier};

/// Texture read-only states that D3D12 allows OR-combining on a single subresource.
pub(crate) const TEXTURE_COMBINABLE_READ_STATES: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATES(
    D3D12_RESOURCE_STATE_DEPTH_READ.0
        | D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0
        | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0
        | D3D12_RESOURCE_STATE_COPY_SOURCE.0,
);

/// Returns `true` when `state` is non-zero and consists solely of combinable texture read states.
#[inline]
pub(crate) const fn is_combinable_texture_read_state(state: D3D12_RESOURCE_STATES) -> bool {
    state.0 != 0 && (state.0 & !TEXTURE_COMBINABLE_READ_STATES.0) == 0
}

/// Bit-ORs `prev` and `target` when both are combinable texture read states; otherwise returns `target`.
#[inline]
pub(crate) const fn combine_texture_state(
    prev: D3D12_RESOURCE_STATES,
    target: D3D12_RESOURCE_STATES,
) -> D3D12_RESOURCE_STATES {
    if is_combinable_texture_read_state(prev) && is_combinable_texture_read_state(target) {
        D3D12_RESOURCE_STATES(prev.0 | target.0)
    } else {
        target
    }
}

/// Returns `(depth_included, stencil_included)` for a depth/stencil view with `view_format` and
/// `aspect`, excluding planes absent from `view_format` or excluded by `aspect`.
#[inline]
pub(super) fn dsv_included_planes(
    view_format: types::TextureFormat,
    aspect: types::TextureAspect,
) -> (bool, bool) {
    (
        view_format.has_depth_aspect() && aspect != types::TextureAspect::StencilOnly,
        view_format.has_stencil_aspect() && aspect != types::TextureAspect::DepthOnly,
    )
}

/// Plans `D3D12_DSV_FLAGS` and per-plane target states (`[plane 0, plane 1]`) for a render-pass
/// depth-stencil attachment.
///
/// Two-plane formats (`d3d12_plane_count == 2`) mark each plane without write operations (or
/// excluded by `aspect`) read-only with `DEPTH_READ`. Single-plane depth-only formats only ever
/// set `READ_ONLY_DEPTH` (never `READ_ONLY_STENCIL`) and leave plane `1` as `None`.
#[inline]
pub(crate) fn plan_dsv_attachment(
    view_format: types::TextureFormat,
    aspect: types::TextureAspect,
    has_depth_ops: bool,
    has_stencil_ops: bool,
) -> (D3D12_DSV_FLAGS, [Option<D3D12_RESOURCE_STATES>; 2]) {
    let (depth_included, stencil_included) = dsv_included_planes(view_format, aspect);
    if d3d12_plane_count(view_format) == 2 {
        let mut flags = D3D12_DSV_FLAG_NONE;
        let p0 = if depth_included && has_depth_ops {
            D3D12_RESOURCE_STATE_DEPTH_WRITE
        } else {
            flags |= D3D12_DSV_FLAG_READ_ONLY_DEPTH;
            D3D12_RESOURCE_STATE_DEPTH_READ
        };
        let p1 = if stencil_included && has_stencil_ops {
            D3D12_RESOURCE_STATE_DEPTH_WRITE
        } else {
            flags |= D3D12_DSV_FLAG_READ_ONLY_STENCIL;
            D3D12_RESOURCE_STATE_DEPTH_READ
        };
        (flags, [Some(p0), Some(p1)])
    } else if depth_included && has_depth_ops {
        (D3D12_DSV_FLAG_NONE, [Some(D3D12_RESOURCE_STATE_DEPTH_WRITE), None])
    } else {
        (D3D12_DSV_FLAG_READ_ONLY_DEPTH, [Some(D3D12_RESOURCE_STATE_DEPTH_READ), None])
    }
}

/// Masks render-pass depth/stencil operations to planes that are writable under `dsv_flags` and
/// `view_format`, matching [`plan_dsv_attachment`] and `ClearDepthStencilView`.
///
/// Read-only or aspect-excluded planes map to `None` so lazy-init tracking neither treats a
/// suppressed `LoadOp::Clear` as initializing the plane nor honors a `StoreOp::Discard` on it.
#[inline]
pub(super) fn writable_dsv_ops(
    view_format: types::TextureFormat,
    dsv_flags: D3D12_DSV_FLAGS,
    depth_ops: Option<types::Operations<f32>>,
    stencil_ops: Option<types::Operations<u32>>,
) -> (Option<types::Operations<f32>>, Option<types::Operations<u32>>) {
    let depth_write =
        !dsv_flags.contains(D3D12_DSV_FLAG_READ_ONLY_DEPTH) && view_format.has_depth_aspect();
    let stencil_write =
        !dsv_flags.contains(D3D12_DSV_FLAG_READ_ONLY_STENCIL) && view_format.has_stencil_aspect();
    (if depth_write { depth_ops } else { None }, if stencil_write { stencil_ops } else { None })
}

/// Inserts or coalesces a non-UAV transition `(resource, subresource, before -> after)` across
/// the un-flushed `barriers` batch, returning `true` only when a new entry was pushed.
///
/// Scanning in reverse merges non-adjacent transitions for the same `(resource, subresource)` so
/// a single `ResourceBarrier` call never contains duplicate subresource transitions, and drops
/// entries whose combined `before == after` — except when `before == after == UNORDERED_ACCESS`,
/// which becomes a UAV barrier unless one is already pending for the same
/// `(resource, subresource)`. Existing `is_uav` entries stay untouched so a pending UAV barrier
/// followed by a cancelling `UAV -> SRV -> UAV` round-trip never loses UAV ordering.
pub(super) fn coalesce_transition_entry<R: PartialEq + Clone>(
    barriers: &mut Vec<PendingBarrier<R>>,
    resource: &R,
    subresource: u32,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) -> bool {
    if before == after {
        return false;
    }
    for idx in (0..barriers.len()).rev() {
        if barriers[idx].is_uav || barriers[idx].resource != *resource {
            continue;
        }
        if barriers[idx].subresource != subresource {
            if barriers[idx].subresource == D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES
                || subresource == D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES
            {
                break;
            }
            continue;
        }
        if barriers[idx].after == before {
            barriers[idx].after = after;
            if barriers[idx].before == after {
                if after == D3D12_RESOURCE_STATE_UNORDERED_ACCESS
                    && !barriers.iter().any(|b| {
                        b.is_uav && b.resource == *resource && b.subresource == subresource
                    })
                {
                    barriers[idx].is_uav = true;
                } else {
                    barriers.remove(idx);
                }
            }
            return false;
        }
        break;
    }
    barriers.push(PendingBarrier {
        resource: resource.clone(),
        subresource,
        before,
        after,
        is_uav: false,
    });
    true
}
/// Number of D3D12 subresource planes for `format` (`2` for `Stencil8`, combined
/// depth-stencil, `NV12`, and `P010`; `1` otherwise).
#[inline]
pub(crate) const fn d3d12_plane_count(format: types::TextureFormat) -> u32 {
    use types::TextureFormat as Tf;
    match format {
        Tf::Stencil8 | Tf::Depth24PlusStencil8 | Tf::Depth32FloatStencil8 | Tf::NV12 | Tf::P010 => 2,
        _ => 1,
    }
}

/// D3D12 `PlaneSlice` for an SRV of `view_format` and `aspect` on a texture with `tex_format`,
/// `default_plane`, and `plane_count`, falling back to `default_plane` when out of range.
#[inline]
pub(crate) fn srv_plane_slice(
    tex_format: types::TextureFormat,
    view_format: types::TextureFormat,
    aspect: types::TextureAspect,
    default_plane: u32,
    plane_count: u32,
) -> u32 {
    let plane = match aspect {
        types::TextureAspect::StencilOnly if tex_format.has_stencil_aspect() => 1,
        types::TextureAspect::DepthOnly if tex_format.has_depth_aspect() => 0,
        _ if view_format == types::TextureFormat::Stencil8 && tex_format.has_stencil_aspect() => 1,
        _ => aspect.to_plane().unwrap_or(default_plane),
    };
    if plane < plane_count { plane } else { default_plane }
}

/// Distinct D3D12 plane indices targeted when transitioning a `Dx12TextureView` to `target`.
///
/// On multi-plane depth-stencil textures (`plane_count > 1`), pure shader-resource transitions
/// select the exact single plane matching the view's SRV (`srv_plane_slice`), `StencilOnly`
/// selects plane `1`, `DepthOnly` selects plane `0`, and `All` selects both planes `[0, 1]`.
/// Single-plane textures (`plane_count == 1`) stay on `default_plane`.
#[inline]
pub(super) fn view_transition_planes(
    tex_format: types::TextureFormat,
    view_format: types::TextureFormat,
    aspect: types::TextureAspect,
    default_plane: u32,
    plane_count: u32,
    target: D3D12_RESOURCE_STATES,
) -> ([u32; 2], usize) {
    let clamp = |a: types::TextureAspect| a.to_plane().filter(|&p| p < plane_count).unwrap_or(default_plane);
    if (tex_format.has_depth_aspect() || tex_format.has_stencil_aspect()) && plane_count > 1 {
        let srv_mask = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0
            | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0;
        if target.0 != 0 && (target.0 & !srv_mask) == 0 {
            return ([srv_plane_slice(tex_format, view_format, aspect, default_plane, plane_count), 0], 1);
        }
        return match aspect {
            types::TextureAspect::StencilOnly => ([1, 0], 1),
            types::TextureAspect::DepthOnly => ([0, 0], 1),
            types::TextureAspect::All => ([0, 1], 2),
            other => ([clamp(other), 0], 1),
        };
    }
    ([clamp(aspect), 0], 1)
}

/// Distinct D3D12 plane indices (`0` = depth, `1` = stencil on 2-plane formats) targeted by `flags`.
#[inline]
pub(super) const fn dsv_clear_planes(
    format: types::TextureFormat,
    flags: D3D12_CLEAR_FLAGS,
) -> ([u32; 2], usize) {
    let mut planes = [0u32; 2];
    let mut len = 0usize;
    if flags.contains(D3D12_CLEAR_FLAG_DEPTH) {
        planes[len] = 0;
        len += 1;
    }
    if flags.contains(D3D12_CLEAR_FLAG_STENCIL) {
        let p = if d3d12_plane_count(format) > 1 { 1 } else { 0 };
        if len == 0 || planes[0] != p {
            planes[len] = p;
            len += 1;
        }
    }
    (planes, len)
}

#[inline]
pub(super) fn dsv_clear_flags_for_aspect(
    format: types::TextureFormat,
    aspect: types::TextureAspect,
) -> D3D12_CLEAR_FLAGS {
    let mut flags = D3D12_CLEAR_FLAGS(0);
    let want_depth = matches!(aspect, types::TextureAspect::All | types::TextureAspect::DepthOnly);
    let want_stencil = matches!(aspect, types::TextureAspect::All | types::TextureAspect::StencilOnly);
    if want_depth && format.has_depth_aspect() {
        flags |= D3D12_CLEAR_FLAG_DEPTH;
    }
    if want_stencil && format.has_stencil_aspect() {
        flags |= D3D12_CLEAR_FLAG_STENCIL;
    }
    flags
}

#[inline]
pub(super) fn view_mip_range(view: &Dx12TextureView) -> Range<u32> {
    let end = view.base_mip.saturating_add(view.mip_count).min(view.texture.mip_level_count);
    view.base_mip.min(end)..end
}

#[inline]
pub(super) fn view_layer_range(view: &Dx12TextureView) -> Range<u32> {
    if view.texture.dimension == types::TextureDimension::D3 {
        0..1
    } else {
        let end = view
            .base_layer
            .saturating_add(view.layer_count)
            .min(view.texture.array_layer_count);
        view.base_layer.min(end)..end
    }
}

#[inline]
fn is_array_view(texture: &Dx12Texture, view_dim: types::TextureViewDimension, base_layer: u32) -> bool {
    texture.array_layer_count > 1
        || base_layer > 0
        || matches!(
            view_dim,
            types::TextureViewDimension::D2Array
                | types::TextureViewDimension::Cube
                | types::TextureViewDimension::CubeArray
        )
}

pub(super) const D3D12_RTV_DIMENSION_TEXTURE1D: D3D12_RTV_DIMENSION = D3D12_RTV_DIMENSION(2i32);
pub(super) const D3D12_UAV_DIMENSION_TEXTURE1D: D3D12_UAV_DIMENSION = D3D12_UAV_DIMENSION(2i32);
pub(super) const D3D12_UAV_DIMENSION_TEXTURE3D: D3D12_UAV_DIMENSION = D3D12_UAV_DIMENSION(8i32);

/// Builds a `D3D12_RENDER_TARGET_VIEW_DESC` targeting the exact mip and array/depth slice.
pub(crate) fn build_rtv_desc(
    texture: &Dx12Texture,
    format: types::TextureFormat,
    view_dim: types::TextureViewDimension,
    base_mip: u32,
    base_layer: u32,
    layer_count: u32,
) -> D3D12_RENDER_TARGET_VIEW_DESC {
    let mut desc = D3D12_RENDER_TARGET_VIEW_DESC {
        Format: map_texture_format(format),
        ..Default::default()
    };
    let is_array = is_array_view(texture, view_dim, base_layer);
    if texture.dimension == types::TextureDimension::D1 {
        desc.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE1D;
        desc.Anonymous.Texture1D = D3D12_TEX1D_RTV { MipSlice: base_mip };
    } else if texture.dimension == types::TextureDimension::D3 {
        desc.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE3D;
        desc.Anonymous.Texture3D = D3D12_TEX3D_RTV {
            MipSlice: base_mip,
            FirstWSlice: 0,
            WSize: (texture.size.depth_or_array_layers >> base_mip).max(1),
        };
    } else if texture.sample_count > 1 {
        if is_array {
            desc.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2DMSARRAY;
            desc.Anonymous.Texture2DMSArray = D3D12_TEX2DMS_ARRAY_RTV {
                FirstArraySlice: base_layer,
                ArraySize: layer_count,
            };
        } else {
            desc.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2DMS;
        }
    } else if is_array {
        desc.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2DARRAY;
        desc.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_RTV {
            MipSlice: base_mip,
            FirstArraySlice: base_layer,
            ArraySize: layer_count,
            PlaneSlice: 0,
        };
    } else {
        desc.ViewDimension = D3D12_RTV_DIMENSION_TEXTURE2D;
        desc.Anonymous.Texture2D = D3D12_TEX2D_RTV { MipSlice: base_mip, PlaneSlice: 0 };
    }
    desc
}

/// Infers the default `TextureViewDimension` when `desc.dimension` is `None`.
///
/// Matches WebGPU / Metal / Vulkan / Noop for 2D textures: any multi-layer texture or slice
/// with `base_layer > 0` or `layer_count > 1` infers `D2Array` so D3D12 views preserve
/// `FirstArraySlice` and `ArraySize` instead of silently collapsing to layer 0.
#[inline]
pub(crate) fn infer_view_dimension(
    tex_dim: types::TextureDimension,
    tex_layers: u32,
    base_layer: u32,
    layer_count: u32,
) -> types::TextureViewDimension {
    match tex_dim {
        types::TextureDimension::D1 => types::TextureViewDimension::D1,
        types::TextureDimension::D2 if tex_layers > 1 || base_layer > 0 || layer_count > 1 => {
            types::TextureViewDimension::D2Array
        }
        types::TextureDimension::D2 => types::TextureViewDimension::D2,
        types::TextureDimension::D3 => types::TextureViewDimension::D3,
    }
}

/// Builds the `D3D12_TEXCUBE_ARRAY_SRV` payload for `Cube` (`base_layer > 0`) and `CubeArray` SRVs.
#[inline]
pub(crate) const fn build_cube_array_srv(
    view_dim: types::TextureViewDimension,
    base_mip: u32,
    mip_count: u32,
    base_layer: u32,
    layer_count: u32,
) -> D3D12_TEXCUBE_ARRAY_SRV {
    D3D12_TEXCUBE_ARRAY_SRV {
        MostDetailedMip: base_mip,
        MipLevels: mip_count,
        First2DArrayFace: base_layer,
        NumCubes: if matches!(view_dim, types::TextureViewDimension::Cube) { 1 } else { layer_count / 6 },
        ResourceMinLODClamp: 0.0,
    }
}

/// Builds a `D3D12_SHADER_RESOURCE_VIEW_DESC` targeting the exact mip, array slice, and plane.
///
/// D3D12's non-array `Texture2D` / `Texture2DMS` SRVs have no `FirstArraySlice` and `TextureCube`
/// has no `First2DArrayFace`, so `D2` views with `base_layer > 0` or `layer_count > 1` use
/// `Texture2DArray` / `Texture2DMSArray` (matching `build_rtv_desc` and `build_dsv_desc`) and
/// `Cube` views with `base_layer > 0` use `TextureCubeArray` (`NumCubes = 1`) instead of silently
/// aliasing slice or face 0.
pub(crate) fn build_srv_desc(
    sample_count: u32,
    format: types::TextureFormat,
    aspect: types::TextureAspect,
    view_dim: types::TextureViewDimension,
    base_mip: u32,
    mip_count: u32,
    base_layer: u32,
    layer_count: u32,
    plane_slice: u32,
) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    let mut srv_desc = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: map_texture_format_srv(format, aspect),
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        ..Default::default()
    };
    let use_2d_array =
        base_layer > 0 || layer_count > 1 || view_dim == types::TextureViewDimension::D2Array;
    match view_dim {
        types::TextureViewDimension::D1 => {
            srv_desc.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE1D;
            srv_desc.Anonymous.Texture1D = D3D12_TEX1D_SRV {
                MostDetailedMip: base_mip,
                MipLevels: mip_count,
                ResourceMinLODClamp: 0.0,
            };
        }
        types::TextureViewDimension::D2 | types::TextureViewDimension::D2Array
            if sample_count > 1 && use_2d_array =>
        {
            srv_desc.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2DMSARRAY;
            srv_desc.Anonymous.Texture2DMSArray = D3D12_TEX2DMS_ARRAY_SRV {
                FirstArraySlice: base_layer,
                ArraySize: layer_count,
            };
        }
        types::TextureViewDimension::D2 | types::TextureViewDimension::D2Array
            if sample_count > 1 =>
        {
            srv_desc.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2DMS;
        }
        types::TextureViewDimension::D2 | types::TextureViewDimension::D2Array
            if !use_2d_array =>
        {
            srv_desc.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2D;
            srv_desc.Anonymous.Texture2D = D3D12_TEX2D_SRV {
                MostDetailedMip: base_mip,
                MipLevels: mip_count,
                PlaneSlice: plane_slice,
                ResourceMinLODClamp: 0.0,
            };
        }
        types::TextureViewDimension::D2 | types::TextureViewDimension::D2Array => {
            srv_desc.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE2DARRAY;
            srv_desc.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_SRV {
                MostDetailedMip: base_mip,
                MipLevels: mip_count,
                FirstArraySlice: base_layer,
                ArraySize: layer_count,
                PlaneSlice: plane_slice,
                ResourceMinLODClamp: 0.0,
            };
        }
        types::TextureViewDimension::Cube if base_layer == 0 => {
            srv_desc.ViewDimension = D3D12_SRV_DIMENSION_TEXTURECUBE;
            srv_desc.Anonymous.TextureCube = D3D12_TEXCUBE_SRV {
                MostDetailedMip: base_mip,
                MipLevels: mip_count,
                ResourceMinLODClamp: 0.0,
            };
        }
        types::TextureViewDimension::Cube | types::TextureViewDimension::CubeArray => {
            srv_desc.ViewDimension = D3D12_SRV_DIMENSION_TEXTURECUBEARRAY;
            srv_desc.Anonymous.TextureCubeArray =
                build_cube_array_srv(view_dim, base_mip, mip_count, base_layer, layer_count);
        }
        types::TextureViewDimension::D3 => {
            srv_desc.ViewDimension = D3D12_SRV_DIMENSION_TEXTURE3D;
            srv_desc.Anonymous.Texture3D = D3D12_TEX3D_SRV {
                MostDetailedMip: base_mip,
                MipLevels: mip_count,
                ResourceMinLODClamp: 0.0,
            };
        }
    }
    srv_desc
}

/// Builds the `D3D12_TEX3D_UAV` payload for `base_mip` on a 3D texture with `depth` slices.
#[inline]
pub(super) const fn build_tex3d_uav(base_mip: u32, depth: u32) -> D3D12_TEX3D_UAV {
    D3D12_TEX3D_UAV {
        MipSlice: base_mip,
        FirstWSlice: 0,
        WSize: match depth.checked_shr(base_mip) {
            Some(w) if w > 0 => w,
            _ => 1,
        },
    }
}

/// Builds a `D3D12_UNORDERED_ACCESS_VIEW_DESC` for 1D, 2D / 2D-array, and 3D storage texture views.
///
/// Returns `None` for multisampled, sRGB, depth/stencil, compressed, or multi-planar views so
/// callers skip allocating an invalid D3D12 UAV descriptor.
pub(crate) fn build_uav_desc(
    sample_count: u32,
    format: types::TextureFormat,
    view_dim: types::TextureViewDimension,
    base_mip: u32,
    base_layer: u32,
    layer_count: u32,
    depth: u32,
) -> Option<D3D12_UNORDERED_ACCESS_VIEW_DESC> {
    use types::TextureViewDimension as Tvd;
    if sample_count != 1
        || format.is_srgb()
        || format.has_depth_aspect()
        || format.has_stencil_aspect()
        || format.is_compressed()
        || format.is_multi_planar_format()
    {
        return None;
    }
    let mut uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: map_texture_format(format),
        ..Default::default()
    };
    if view_dim == Tvd::D1 {
        uav_desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE1D;
        uav_desc.Anonymous.Texture1D = D3D12_TEX1D_UAV { MipSlice: base_mip };
    } else if view_dim == Tvd::D3 {
        uav_desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE3D;
        uav_desc.Anonymous.Texture3D = build_tex3d_uav(base_mip, depth);
    } else if view_dim == Tvd::D2Array || base_layer > 0 || layer_count > 1 {
        uav_desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2DARRAY;
        uav_desc.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_UAV {
            MipSlice: base_mip,
            FirstArraySlice: base_layer,
            ArraySize: layer_count,
            PlaneSlice: 0,
        };
    } else {
        uav_desc.ViewDimension = D3D12_UAV_DIMENSION_TEXTURE2D;
        uav_desc.Anonymous.Texture2D = D3D12_TEX2D_UAV { MipSlice: base_mip, PlaneSlice: 0 };
    }
    Some(uav_desc)
}

/// Builds a `D3D12_DEPTH_STENCIL_VIEW_DESC` targeting the exact mip and array slice with `flags`.
pub(crate) fn build_dsv_desc(
    texture: &Dx12Texture,
    format: types::TextureFormat,
    view_dim: types::TextureViewDimension,
    base_mip: u32,
    base_layer: u32,
    layer_count: u32,
    flags: D3D12_DSV_FLAGS,
) -> D3D12_DEPTH_STENCIL_VIEW_DESC {
    let mut desc = D3D12_DEPTH_STENCIL_VIEW_DESC {
        Format: map_texture_format(format),
        Flags: flags,
        ..Default::default()
    };
    let is_array = is_array_view(texture, view_dim, base_layer);
    if texture.sample_count > 1 {
        if is_array {
            desc.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2DMSARRAY;
            desc.Anonymous.Texture2DMSArray = D3D12_TEX2DMS_ARRAY_DSV {
                FirstArraySlice: base_layer,
                ArraySize: layer_count,
            };
        } else {
            desc.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2DMS;
        }
    } else if is_array {
        desc.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2DARRAY;
        desc.Anonymous.Texture2DArray = D3D12_TEX2D_ARRAY_DSV {
            MipSlice: base_mip,
            FirstArraySlice: base_layer,
            ArraySize: layer_count,
        };
    } else {
        desc.ViewDimension = D3D12_DSV_DIMENSION_TEXTURE2D;
        desc.Anonymous.Texture2D = D3D12_TEX2D_DSV { MipSlice: base_mip };
    }
    desc
}

impl Dx12CommandEncoder {
    /// Queues per-plane transitions planned by [`plan_dsv_attachment`] across `view`'s mip/layer range.
    pub(super) fn queue_dsv_attachment_planes(
        &mut self,
        view: &Dx12TextureView,
        planes: [Option<D3D12_RESOURCE_STATES>; 2],
    ) {
        let tex = &view.texture;
        let mips = view_mip_range(view);
        for layer in view_layer_range(view) {
            for mip in mips.clone() {
                for (plane, target) in planes.into_iter().enumerate() {
                    if let Some(state) = target {
                        self.queue_texture_subresource(
                            tex,
                            tex.calc_subresource_plane(mip, layer, plane as u32),
                            state,
                        );
                    }
                }
            }
        }
    }

    /// Zero-fills a subrange of `buffer` via chunked copies from the shared `256 KiB` `DEFAULT`
    /// zero buffer.
    pub fn clear_buffer(
        &mut self,
        buffer: &Dx12Buffer,
        offset: u64,
        size: Option<u64>,
    ) -> Result<(), Dx12Error> {
        if buffer.heap_type == D3D12_HEAP_TYPE_UPLOAD {
            return Err(Dx12Error::InvalidArgument(
                "clear_buffer destination cannot reside on an UPLOAD heap".into(),
            ));
        }
        let len = size.unwrap_or_else(|| buffer.size().saturating_sub(offset));
        if len == 0 {
            return Ok(());
        }
        let end = offset
            .checked_add(len)
            .ok_or_else(|| Dx12Error::InvalidArgument("clear_buffer range overflow".into()))?;
        if end > buffer.size() {
            return Err(Dx12Error::InvalidArgument("clear_buffer range out of bounds".into()));
        }
        let zero = acquire_zero_buffer(&self.device.raw, &self.device.sync.upload_ring)?;
        self.queue_buffer_overwrite_transition(buffer);
        let _ = self.ensure_list()?;
        let list = self.list.as_deref().expect("list opened before buffer zero");
        let retained = &mut self.scratch.as_deref_mut().expect("scratch live before finish").retained;
        let count = copy_zero_buffer_range(list, buffer, offset, len, zero, retained);
        self.record_buffer_overwrite(buffer, offset, len);
        self.stats.commands = self.stats.commands.saturating_add(count);
        Ok(())
    }

    /// Zero-clears subresources of `texture` (RTV/DSV clear when supported), targeting each
    /// exact `(mip, layer)` slice and propagating descriptor-allocation failures.
    pub fn clear_texture(
        &mut self,
        texture: &Dx12Texture,
        range: &types::ImageSubresourceRange,
    ) -> Result<(), Dx12Error> {
        let raw_mips = range.mip_range(texture.mip_level_count);
        let raw_layers = range.layer_range(texture.array_layer_count);
        let max_mips = texture.mip_level_count;
        let max_layers = texture.array_layer_count;
        let mips = raw_mips.start.min(max_mips)..raw_mips.end.min(max_mips);
        let layers = raw_layers.start.min(max_layers)..raw_layers.end.min(max_layers);
        for layer in layers {
            for mip in mips.clone() {
                let Some(view) = texture.create_clear_view(mip, layer)? else {
                    let (aspects, len) = zero_texture_aspects(texture.format, range.aspect);
                    let mut prepared = Vec::with_capacity(len);
                    for &aspect in &aspects[..len] {
                        prepared.push(prepare_zero_texture_subresource(
                            &self.device.raw, &self.device.sync.upload_ring, texture, mip, layer, aspect,
                        )?);
                    }
                    for item in &prepared {
                        self.queue_texture_subresource(texture, item.subresource, D3D12_RESOURCE_STATE_COPY_DEST);
                    }
                    if !prepared.is_empty() {
                        let _ = self.ensure_list()?;
                        let list = self.list.as_deref().expect("list opened before texture zero");
                        let retained = &mut self.scratch.as_deref_mut().expect("scratch live before finish").retained;
                        let mut count = 0u32;
                        for item in prepared {
                            count = count.saturating_add(copy_prepared_zero_subresource(
                                list, texture, item, retained,
                            ));
                        }
                        self.stats.commands = self.stats.commands.saturating_add(count);
                        if texture.format.has_depth_aspect() || texture.format.has_stencil_aspect() {
                            let flags = dsv_clear_flags_for_aspect(texture.format, range.aspect);
                            self.record_dsv_clear_planes(texture, mip, layer, flags)?;
                        } else if texture.format.is_multi_planar_format()
                            && range.aspect != types::TextureAspect::All
                        {
                            self.record_subresource_use(texture, mip, layer)?;
                        } else {
                            self.record_full_color_clear(texture, mip, layer)?;
                        }
                    }
                    continue;
                };
                if let Some(rtv) = view.rtv() {
                    self.queue_texture_view(&view, D3D12_RESOURCE_STATE_RENDER_TARGET);
                    self.retained_mut().views.push(view);
                    self.retained_mut().textures.push(texture.clone());
                    let list = self.ensure_list()?;
                    // SAFETY: valid RTV handle in `RENDER_TARGET` state.
                    unsafe { list.ClearRenderTargetView(rtv, &[0.0; 4], None) };
                    self.stats.commands += 1;
                    self.record_full_color_clear(texture, mip, layer)?;
                } else if let Some(dsv) = view.dsv() {
                    let flags = dsv_clear_flags_for_aspect(texture.format, range.aspect);
                    if flags.0 != 0 {
                        let (planes, len) = dsv_clear_planes(texture.format, flags);
                        for &plane in &planes[..len] {
                            let sub = texture.calc_subresource_plane(mip, layer, plane);
                            self.queue_texture_subresource(texture, sub, D3D12_RESOURCE_STATE_DEPTH_WRITE);
                        }
                        self.retained_mut().views.push(view);
                        self.retained_mut().textures.push(texture.clone());
                        let list = self.ensure_list()?;
                        // SAFETY: valid DSV handle with cleared plane(s) in `DEPTH_WRITE` state.
                        unsafe { list.ClearDepthStencilView(dsv, flags, 0.0, 0, None) };
                        self.stats.commands += 1;
                        self.record_dsv_clear_planes(texture, mip, layer, flags)?;
                    }
                }
            }
        }
        Ok(())
    }
}
