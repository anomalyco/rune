//! Pure unit tests for DX12 buffer read-state combination (#7762) and placed `DEFAULT` heap
//! alignment gating (#7761).

use crate::win_com::d3d12::*;

use super::{combine_buffer_state, is_pure_generic_read_state};
use crate::dx12::upload::{
    DEFAULT_HEAP_BLOCK_SIZE, PLACED_MAX_RESOURCE_SIZE, can_place_in_default_block,
};

#[test]
fn pure_generic_read_state_classification() {
    assert!(!is_pure_generic_read_state(D3D12_RESOURCE_STATE_COMMON));

    for read_state in [
        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
        D3D12_RESOURCE_STATE_INDEX_BUFFER,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT,
        D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_GENERIC_READ,
        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER | D3D12_RESOURCE_STATE_INDEX_BUFFER,
        D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
    ] {
        assert!(
            is_pure_generic_read_state(read_state),
            "expected {read_state:?} to be a pure GENERIC_READ subset"
        );
    }

    for non_read_state in [
        D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
        D3D12_RESOURCE_STATE_RENDER_TARGET,
        D3D12_RESOURCE_STATE_DEPTH_WRITE,
        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER | D3D12_RESOURCE_STATE_COPY_DEST,
        D3D12_RESOURCE_STATE_GENERIC_READ | D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    ] {
        assert!(
            !is_pure_generic_read_state(non_read_state),
            "expected {non_read_state:?} NOT to be a pure GENERIC_READ subset"
        );
    }
}

#[test]
fn combine_buffer_state_or_combines_pure_read_states_and_keeps_subsets_noop() {
    let vb = D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER;
    let ib = D3D12_RESOURCE_STATE_INDEX_BUFFER;
    let srv = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE
        | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    let indirect = D3D12_RESOURCE_STATE_INDIRECT_ARGUMENT;
    let copy_src = D3D12_RESOURCE_STATE_COPY_SOURCE;

    let vb_ib = combine_buffer_state(vb, ib);
    assert_eq!(vb_ib, vb | ib);

    // Subsets of the active read mask must be a no-op (`prev == next`).
    assert_eq!(combine_buffer_state(vb_ib, vb), vb_ib);
    assert_eq!(combine_buffer_state(vb_ib, ib), vb_ib);

    // Additional disjoint read roles accumulate via bit-OR.
    let with_srv = combine_buffer_state(vb_ib, srv);
    assert_eq!(with_srv, vb | ib | srv);
    let with_indirect = combine_buffer_state(with_srv, indirect);
    assert_eq!(with_indirect, vb | ib | srv | indirect);
    let all_reads = combine_buffer_state(with_indirect, copy_src);
    assert_eq!(all_reads, D3D12_RESOURCE_STATE_GENERIC_READ);
    assert_eq!(combine_buffer_state(all_reads, copy_src), all_reads);
}

#[test]
fn combine_buffer_state_handles_common_write_replacement_and_uav() {
    let common = D3D12_RESOURCE_STATE_COMMON;
    let vb_ib =
        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER | D3D12_RESOURCE_STATE_INDEX_BUFFER;
    let copy_dst = D3D12_RESOURCE_STATE_COPY_DEST;
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;

    // COMMON (0) is never OR-combined; transitioning to/from COMMON replaces state cleanly.
    assert_eq!(
        combine_buffer_state(common, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER),
        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
    );
    assert_eq!(combine_buffer_state(vb_ib, common), common);
    assert_eq!(combine_buffer_state(common, copy_dst), copy_dst);

    // Write targets always replace accumulated read states; read targets replace write states.
    assert_eq!(combine_buffer_state(vb_ib, copy_dst), copy_dst);
    assert_eq!(combine_buffer_state(vb_ib, uav), uav);
    assert_eq!(
        combine_buffer_state(copy_dst, D3D12_RESOURCE_STATE_COPY_SOURCE),
        D3D12_RESOURCE_STATE_COPY_SOURCE
    );
    assert_eq!(
        combine_buffer_state(uav, D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER),
        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER
    );

    // UAV -> UAV stays equal (`prev == next`) so `queue_buffer_transition` emits a UAV barrier.
    assert_eq!(combine_buffer_state(uav, uav), uav);
}

#[test]
fn can_place_in_default_block_rejects_oversized_zero_and_4mib_msaa_alignment() {
    let default_align = D3D12_DEFAULT_RESOURCE_PLACEMENT_ALIGNMENT as u64;
    let msaa_align = 4 * 1024 * 1024u64;

    assert_eq!(PLACED_MAX_RESOURCE_SIZE, DEFAULT_HEAP_BLOCK_SIZE / 2);

    // Zero-size and oversized resources must fall back to committed allocation.
    assert!(!can_place_in_default_block(0, default_align));
    assert!(!can_place_in_default_block(PLACED_MAX_RESOURCE_SIZE + 1, default_align));
    assert!(!can_place_in_default_block(u64::MAX, u64::MAX));

    // Resources within size and <= 64 KiB alignment fit inside a 4 MiB placed block.
    assert!(can_place_in_default_block(64 * 1024, 0));
    assert!(can_place_in_default_block(64 * 1024, 4096));
    assert!(can_place_in_default_block(64 * 1024, default_align));
    assert!(can_place_in_default_block(PLACED_MAX_RESOURCE_SIZE, default_align));

    // Small MSAA RT/DS textures requiring 4 MiB alignment must NOT enter a 64 KiB-aligned heap!
    assert!(!can_place_in_default_block(64 * 1024, default_align + 1));
    assert!(!can_place_in_default_block(256 * 1024, msaa_align));
    assert!(!can_place_in_default_block(PLACED_MAX_RESOURCE_SIZE, msaa_align));
}

#[test]
fn view_transition_and_srv_planes_respect_aspect_and_bounds() {
    use super::clear::{srv_plane_slice, view_transition_planes};
    use crate::types::{TextureAspect as Ta, TextureFormat as Tf};

    let common = D3D12_RESOURCE_STATE_COMMON;
    let ps = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    let cs = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let srv = cs | ps;
    let copy_src = D3D12_RESOURCE_STATE_COPY_SOURCE;
    let copy_dst = D3D12_RESOURCE_STATE_COPY_DEST;
    let dw = D3D12_RESOURCE_STATE_DEPTH_WRITE;
    let dr = D3D12_RESOURCE_STATE_DEPTH_READ;
    let check = |tf, vf, aspect, def, cnt, st, expected: &[u32]| {
        let (planes, len) = view_transition_planes(tf, vf, aspect, def, cnt, st);
        assert_eq!(&planes[..len], expected, "tf={tf:?} vf={vf:?} aspect={aspect:?} st={st:?}");
    };

    for fmt in [Tf::Depth24PlusStencil8, Tf::Depth32FloatStencil8] {
        assert_eq!(srv_plane_slice(fmt, fmt, Ta::StencilOnly, 0, 2), 1);
        assert_eq!(srv_plane_slice(fmt, Tf::Stencil8, Ta::All, 0, 2), 1);
        assert_eq!(srv_plane_slice(fmt, fmt, Ta::DepthOnly, 0, 2), 0);
        assert_eq!(srv_plane_slice(fmt, fmt, Ta::All, 0, 2), 0);

        for st in [srv, ps, cs, copy_src, copy_dst, dw, dr, dr | ps] {
            check(fmt, fmt, Ta::StencilOnly, 0, 2, st, &[1]);
            check(fmt, fmt, Ta::DepthOnly, 0, 2, st, &[0]);
        }
        for st in [srv, ps, cs] {
            check(fmt, fmt, Ta::All, 0, 2, st, &[0]);
            check(fmt, Tf::Stencil8, Ta::All, 0, 2, st, &[1]);
        }
        for st in [dw, dr, dr | ps, copy_src, copy_dst, common] {
            check(fmt, fmt, Ta::All, 0, 2, st, &[0, 1]);
        }
    }

    assert_eq!(srv_plane_slice(Tf::Stencil8, Tf::Stencil8, Ta::All, 0, 2), 1);
    check(Tf::Stencil8, Tf::Stencil8, Ta::All, 0, 2, srv, &[1]);
    check(Tf::Stencil8, Tf::Stencil8, Ta::StencilOnly, 0, 2, srv, &[1]);
    check(Tf::Stencil8, Tf::Stencil8, Ta::All, 0, 2, dw, &[0, 1]);

    // Single-plane textures must never index plane 1 even for StencilOnly/Plane1 aspects.
    for fmt in [Tf::Depth16Unorm, Tf::Depth24Plus, Tf::Depth32Float, Tf::Rgba8Unorm] {
        for aspect in [Ta::All, Ta::DepthOnly, Ta::StencilOnly, Ta::Plane0, Ta::Plane1] {
            assert_eq!(srv_plane_slice(fmt, fmt, aspect, 0, 1), 0);
            check(fmt, fmt, aspect, 0, 1, srv, &[0]);
            check(fmt, fmt, aspect, 0, 1, dw, &[0]);
        }
    }

    // Multi-plane color textures preserve default_plane and in-bounds plane aspects.
    for fmt in [Tf::NV12, Tf::P010] {
        check(fmt, fmt, Ta::All, 0, 2, srv, &[0]);
        check(fmt, fmt, Ta::All, 1, 2, srv, &[1]);
        check(fmt, fmt, Ta::Plane0, 1, 2, srv, &[0]);
        check(fmt, fmt, Ta::Plane1, 0, 2, srv, &[1]);
        check(fmt, fmt, Ta::Plane2, 0, 2, srv, &[0]);
    }
}

#[test]
fn inferred_view_dimension_and_srv_uav_array_slice_descriptors() {
    use super::clear::{build_srv_desc, build_uav_desc, infer_view_dimension};
    use crate::types::{
        TextureAspect as Ta, TextureDimension as Td, TextureFormat as Tf, TextureViewDimension as Tvd,
    };
    use crate::win_com::DXGI_FORMAT_X24_TYPELESS_G8_UINT;

    assert_eq!(infer_view_dimension(Td::D2, 2, 1, 1), Tvd::D2Array);
    assert_eq!(infer_view_dimension(Td::D2, 2, 0, 1), Tvd::D2Array);
    assert_eq!(infer_view_dimension(Td::D2, 2, 0, 2), Tvd::D2Array);
    assert_eq!(infer_view_dimension(Td::D2, 1, 1, 1), Tvd::D2Array);
    assert_eq!(infer_view_dimension(Td::D2, 1, 0, 1), Tvd::D2);
    assert_eq!(infer_view_dimension(Td::D1, 1, 0, 1), Tvd::D1);
    assert_eq!(infer_view_dimension(Td::D3, 4, 0, 1), Tvd::D3);

    // Single-slice stencil SRV at layer 1 (both inferred D2Array and explicit D2) targets slice 1.
    for dim in [Tvd::D2Array, Tvd::D2] {
        let srv = build_srv_desc(1, Tf::Depth24PlusStencil8, Ta::StencilOnly, dim, 1, 1, 1, 1, 1);
        assert_eq!(srv.Format, DXGI_FORMAT_X24_TYPELESS_G8_UINT);
        assert_eq!(srv.ViewDimension, D3D12_SRV_DIMENSION_TEXTURE2DARRAY);
        // SAFETY: `ViewDimension == D3D12_SRV_DIMENSION_TEXTURE2DARRAY` verified above.
        let arr = unsafe { srv.Anonymous.Texture2DArray };
        assert_eq!(
            (arr.MostDetailedMip, arr.MipLevels, arr.FirstArraySlice, arr.ArraySize, arr.PlaneSlice),
            (1, 1, 1, 1, 1)
        );
    }

    // Explicit D2 at layer 0, count 1 remains non-array Texture2D.
    let srv_d2 = build_srv_desc(1, Tf::Rgba8Unorm, Ta::All, Tvd::D2, 0, 1, 0, 1, 0);
    assert_eq!(srv_d2.ViewDimension, D3D12_SRV_DIMENSION_TEXTURE2D);
    // SAFETY: `ViewDimension == D3D12_SRV_DIMENSION_TEXTURE2D` verified above.
    let t2d = unsafe { srv_d2.Anonymous.Texture2D };
    assert_eq!((t2d.MostDetailedMip, t2d.MipLevels, t2d.PlaneSlice), (0, 1, 0));

    // MSAA views upgrade to Texture2DMSArray when targeting a non-zero layer or D2Array.
    assert_eq!(
        build_srv_desc(4, Tf::Rgba8Unorm, Ta::All, Tvd::D2, 0, 1, 0, 1, 0).ViewDimension,
        D3D12_SRV_DIMENSION_TEXTURE2DMS
    );
    for dim in [Tvd::D2Array, Tvd::D2] {
        let ms = build_srv_desc(4, Tf::Rgba8Unorm, Ta::All, dim, 0, 1, 1, 1, 0);
        assert_eq!(ms.ViewDimension, D3D12_SRV_DIMENSION_TEXTURE2DMSARRAY);
        // SAFETY: `ViewDimension == D3D12_SRV_DIMENSION_TEXTURE2DMSARRAY` verified above.
        let arr = unsafe { ms.Anonymous.Texture2DMSArray };
        assert_eq!((arr.FirstArraySlice, arr.ArraySize), (1, 1));
    }

    // Storage UAVs use Texture2DArray for D2Array or non-zero layer slices.
    assert_eq!(
        build_uav_desc(Tf::Rgba8Unorm, Tvd::D2, 0, 0, 1).ViewDimension,
        D3D12_UAV_DIMENSION_TEXTURE2D
    );
    for dim in [Tvd::D2Array, Tvd::D2] {
        let uav = build_uav_desc(Tf::Rgba8Unorm, dim, 1, 1, 1);
        assert_eq!(uav.ViewDimension, D3D12_UAV_DIMENSION_TEXTURE2DARRAY);
        // SAFETY: `ViewDimension == D3D12_UAV_DIMENSION_TEXTURE2DARRAY` verified above.
        let arr = unsafe { uav.Anonymous.Texture2DArray };
        assert_eq!((arr.MipSlice, arr.FirstArraySlice, arr.ArraySize, arr.PlaneSlice), (1, 1, 1, 0));
    }
}