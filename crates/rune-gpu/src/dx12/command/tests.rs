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
        build_uav_desc(1, Tf::Rgba8Unorm, Tvd::D2, 0, 0, 1, 1).expect("2D uav").ViewDimension,
        D3D12_UAV_DIMENSION_TEXTURE2D
    );
    for dim in [Tvd::D2Array, Tvd::D2] {
        let uav = build_uav_desc(1, Tf::Rgba8Unorm, dim, 1, 1, 1, 1).expect("2D array uav");
        assert_eq!(uav.ViewDimension, D3D12_UAV_DIMENSION_TEXTURE2DARRAY);
        // SAFETY: `ViewDimension == D3D12_UAV_DIMENSION_TEXTURE2DARRAY` verified above.
        let arr = unsafe { uav.Anonymous.Texture2DArray };
        assert_eq!((arr.MipSlice, arr.FirstArraySlice, arr.ArraySize, arr.PlaneSlice), (1, 1, 1, 0));
    }
}

#[test]
fn combine_texture_state_merges_depth_read_srv_and_copy_source_only() {
    use super::clear::{
        TEXTURE_COMBINABLE_READ_STATES, combine_texture_state, is_combinable_texture_read_state,
    };

    let common = D3D12_RESOURCE_STATE_COMMON;
    let present = D3D12_RESOURCE_STATE_PRESENT;
    let dr = D3D12_RESOURCE_STATE_DEPTH_READ;
    let cs = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    let ps = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    let copy_src = D3D12_RESOURCE_STATE_COPY_SOURCE;
    let dw = D3D12_RESOURCE_STATE_DEPTH_WRITE;
    let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let copy_dst = D3D12_RESOURCE_STATE_COPY_DEST;

    assert_eq!(TEXTURE_COMBINABLE_READ_STATES, dr | cs | ps | copy_src);
    for st in [dr, cs, ps, copy_src, dr | ps, cs | ps, dr | cs | ps, dr | cs | ps | copy_src] {
        assert!(is_combinable_texture_read_state(st), "expected {st:?} to be combinable");
    }
    for st in [
        common,
        present,
        dw,
        rt,
        uav,
        copy_dst,
        D3D12_RESOURCE_STATE_RESOLVE_SOURCE,
        D3D12_RESOURCE_STATE_RESOLVE_DEST,
        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
        D3D12_RESOURCE_STATE_GENERIC_READ,
        dr | dw,
        ps | copy_dst,
    ] {
        assert!(!is_combinable_texture_read_state(st), "expected {st:?} NOT to be combinable");
        assert_eq!(combine_texture_state(dr | ps, st), st);
        assert_eq!(combine_texture_state(st, dr), dr);
    }

    let dr_ps = combine_texture_state(dr, ps);
    assert_eq!(dr_ps, dr | ps);
    assert_eq!(combine_texture_state(dr_ps, dr), dr_ps);
    assert_eq!(combine_texture_state(dr_ps, ps), dr_ps);
    let dr_srv = combine_texture_state(dr_ps, cs);
    assert_eq!(dr_srv, dr | ps | cs);
    let all = combine_texture_state(dr_srv, copy_src);
    assert_eq!(all, TEXTURE_COMBINABLE_READ_STATES);
    assert_eq!(combine_texture_state(all, copy_src), all);
    assert_eq!(combine_texture_state(uav, uav), uav);
}

#[test]
fn plan_dsv_attachment_assigns_exact_read_only_flags_and_per_plane_states() {
    use super::clear::plan_dsv_attachment;
    use crate::types::{TextureAspect as Ta, TextureFormat as Tf};

    let none = D3D12_DSV_FLAG_NONE;
    let ro_d = D3D12_DSV_FLAG_READ_ONLY_DEPTH;
    let ro_s = D3D12_DSV_FLAG_READ_ONLY_STENCIL;
    let dw = D3D12_RESOURCE_STATE_DEPTH_WRITE;
    let dr = D3D12_RESOURCE_STATE_DEPTH_READ;

    for fmt in [Tf::Depth24PlusStencil8, Tf::Depth32FloatStencil8] {
        assert_eq!(plan_dsv_attachment(fmt, Ta::All, true, true), (none, [Some(dw), Some(dw)]));
        assert_eq!(plan_dsv_attachment(fmt, Ta::All, false, true), (ro_d, [Some(dr), Some(dw)]));
        assert_eq!(plan_dsv_attachment(fmt, Ta::All, true, false), (ro_s, [Some(dw), Some(dr)]));
        assert_eq!(plan_dsv_attachment(fmt, Ta::All, false, false), (ro_d | ro_s, [Some(dr), Some(dr)]));
        assert_eq!(plan_dsv_attachment(fmt, Ta::DepthOnly, true, true), (ro_s, [Some(dw), Some(dr)]));
        assert_eq!(plan_dsv_attachment(fmt, Ta::StencilOnly, true, true), (ro_d, [Some(dr), Some(dw)]));
        assert_eq!(plan_dsv_attachment(fmt, Ta::DepthOnly, false, true), (ro_d | ro_s, [Some(dr), Some(dr)]));
        assert_eq!(plan_dsv_attachment(fmt, Ta::StencilOnly, true, false), (ro_d | ro_s, [Some(dr), Some(dr)]));
    }

    assert_eq!(plan_dsv_attachment(Tf::Stencil8, Ta::All, false, true), (ro_d, [Some(dr), Some(dw)]));
    assert_eq!(plan_dsv_attachment(Tf::Stencil8, Ta::All, true, true), (ro_d, [Some(dr), Some(dw)]));
    assert_eq!(plan_dsv_attachment(Tf::Stencil8, Ta::All, false, false), (ro_d | ro_s, [Some(dr), Some(dr)]));

    for fmt in [Tf::Depth16Unorm, Tf::Depth24Plus, Tf::Depth32Float] {
        for has_stencil in [false, true] {
            let (wf, wp) = plan_dsv_attachment(fmt, Ta::All, true, has_stencil);
            assert_eq!((wf, wp), (none, [Some(dw), None]));
            assert!(!wf.contains(ro_s));

            let (rf, rp) = plan_dsv_attachment(fmt, Ta::All, false, has_stencil);
            assert_eq!((rf, rp), (ro_d, [Some(dr), None]));
            assert!(!rf.contains(ro_s));
        }
        assert_eq!(plan_dsv_attachment(fmt, Ta::DepthOnly, false, false), (ro_d, [Some(dr), None]));
        assert_eq!(plan_dsv_attachment(fmt, Ta::DepthOnly, true, false), (none, [Some(dw), None]));
    }
}

#[test]
fn non_adjacent_pending_barrier_coalescing_eliminates_duplicate_subresource_transitions() {
    use super::PendingBarrier;
    use super::clear::coalesce_transition_entry;

    let all = D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES;
    let dw = D3D12_RESOURCE_STATE_DEPTH_WRITE;
    let dr = D3D12_RESOURCE_STATE_DEPTH_READ;
    let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
    let ps = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
    let uav = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    let copy_src = D3D12_RESOURCE_STATE_COPY_SOURCE;
    let copy_dst = D3D12_RESOURCE_STATE_COPY_DEST;
    let tb = |resource, subresource, before, after| PendingBarrier {
        resource, subresource, before, after, is_uav: false,
    };
    let ub = |resource, subresource| PendingBarrier {
        resource, subresource, before: uav, after: uav, is_uav: true,
    };

    // Non-adjacent texture subresource merge and round-trip cancellation across another resource.
    let mut b: Vec<PendingBarrier<u32>> = Vec::new();
    assert!(!coalesce_transition_entry(&mut b, &1, 0, dw, dw));
    assert!(b.is_empty());
    assert!(coalesce_transition_entry(&mut b, &1, 0, dw, dr));
    assert!(coalesce_transition_entry(&mut b, &2, 0, rt, ps));
    assert!(coalesce_transition_entry(&mut b, &1, 1, dw, ps));
    assert!(!coalesce_transition_entry(&mut b, &1, 0, dr, dr | ps));
    assert_eq!(b, [tb(1, 0, dw, dr | ps), tb(2, 0, rt, ps), tb(1, 1, dw, ps)]);
    assert!(!coalesce_transition_entry(&mut b, &1, 0, dr | ps, dw));
    assert_eq!(b, [tb(2, 0, rt, ps), tb(1, 1, dw, ps)]);

    // Non-adjacent buffer transitions (`ALL_SUBRESOURCES`) coalesce and cancel cleanly.
    b.clear();
    assert!(coalesce_transition_entry(&mut b, &10, all, copy_dst, copy_src));
    assert!(coalesce_transition_entry(&mut b, &11, all, copy_dst, uav));
    assert!(!coalesce_transition_entry(&mut b, &10, all, copy_src, copy_src | ps));
    assert_eq!(b, [tb(10, all, copy_dst, copy_src | ps), tb(11, all, copy_dst, uav)]);
    assert!(!coalesce_transition_entry(&mut b, &10, all, copy_src | ps, copy_dst));
    assert_eq!(b, [tb(11, all, copy_dst, uav)]);

    // Pending UAV barriers stay untouched across transition coalescing, including `UAV -> SRV -> UAV`.
    b = vec![ub(1, 0)];
    assert!(coalesce_transition_entry(&mut b, &1, 0, uav, ps));
    assert_eq!(b, [ub(1, 0), tb(1, 0, uav, ps)]);
    assert!(coalesce_transition_entry(&mut b, &2, 0, rt, ps));
    assert!(!coalesce_transition_entry(&mut b, &1, 0, ps, uav));
    assert_eq!(b, [ub(1, 0), tb(2, 0, rt, ps)]);

    // A cancelling `UAV -> SRV -> UAV` round-trip without a prior UAV barrier converts into one.
    b.clear();
    assert!(coalesce_transition_entry(&mut b, &1, 0, uav, ps));
    assert!(!coalesce_transition_entry(&mut b, &1, 0, ps, uav));
    assert_eq!(b, [ub(1, 0)]);

    b = vec![ub(10, all)];
    assert!(coalesce_transition_entry(&mut b, &10, all, uav, ps));
    assert!(!coalesce_transition_entry(&mut b, &10, all, ps, uav));
    assert_eq!(b, [ub(10, all)]);

    b = vec![tb(1, 0, rt, uav), ub(1, 0), ub(1, 1), ub(2, 0)];
    assert!(!coalesce_transition_entry(&mut b, &1, 0, uav, ps));
    assert_eq!(b, [tb(1, 0, rt, ps), ub(1, 0), ub(1, 1), ub(2, 0)]);

    b = vec![ub(1, 0), tb(1, 0, rt, uav)];
    assert!(!coalesce_transition_entry(&mut b, &1, 0, uav, rt));
    assert_eq!(b, [ub(1, 0)]);

    b = vec![tb(1, 0, rt, uav)];
    assert!(!coalesce_transition_entry(&mut b, &1, 0, uav, rt));
    assert!(b.is_empty());

    // Never coalesce across a mismatched `ALL_SUBRESOURCES` boundary for the same resource.
    b = vec![tb(3, 0, dw, dr), tb(3, all, dr, ps)];
    assert!(coalesce_transition_entry(&mut b, &3, 0, ps, copy_src));
    assert_eq!(b, [tb(3, 0, dw, dr), tb(3, all, dr, ps), tb(3, 0, ps, copy_src)]);
}

#[test]
fn writable_dsv_ops_masks_read_only_and_aspect_excluded_planes() {
    use super::clear::{plan_dsv_attachment, writable_dsv_ops};
    use crate::types::{LoadOp, Operations, StoreOp, TextureAspect as Ta, TextureFormat as Tf};

    let dw = D3D12_RESOURCE_STATE_DEPTH_WRITE;
    let d_clear = Some(Operations { load: LoadOp::Clear(1.0_f32), store: StoreOp::Store });
    let d_discard = Some(Operations { load: LoadOp::Load, store: StoreOp::Discard });
    let s_clear = Some(Operations { load: LoadOp::Clear(7_u32), store: StoreOp::Store });
    let s_discard = Some(Operations { load: LoadOp::Load, store: StoreOp::Discard });

    let mask = |fmt: Tf, aspect: Ta, d: Option<Operations<f32>>, s: Option<Operations<u32>>| {
        let (flags, planes) = plan_dsv_attachment(fmt, aspect, d.is_some(), s.is_some());
        let (out_d, out_s) = writable_dsv_ops(fmt, flags, d, s);
        assert_eq!(out_d.is_some(), planes[0] == Some(dw), "{fmt:?} {aspect:?}");
        assert_eq!(out_s.is_some(), planes[1] == Some(dw), "{fmt:?} {aspect:?}");
        (out_d, out_s)
    };

    for fmt in [Tf::Depth24PlusStencil8, Tf::Depth32FloatStencil8] {
        assert_eq!(mask(fmt, Ta::All, d_clear, s_clear), (d_clear, s_clear));
        assert_eq!(mask(fmt, Ta::All, None, s_clear), (None, s_clear));
        assert_eq!(mask(fmt, Ta::All, d_clear, None), (d_clear, None));
        assert_eq!(mask(fmt, Ta::DepthOnly, d_clear, s_clear), (d_clear, None));
        assert_eq!(mask(fmt, Ta::DepthOnly, d_clear, s_discard), (d_clear, None));
        assert_eq!(mask(fmt, Ta::StencilOnly, d_clear, s_clear), (None, s_clear));
        assert_eq!(mask(fmt, Ta::StencilOnly, d_discard, s_clear), (None, s_clear));
    }

    assert_eq!(mask(Tf::Stencil8, Ta::All, d_clear, s_clear), (None, s_clear));
    assert_eq!(mask(Tf::Stencil8, Ta::StencilOnly, d_clear, s_clear), (None, s_clear));
    assert_eq!(mask(Tf::Stencil8, Ta::DepthOnly, d_clear, s_clear), (None, None));

    for fmt in [Tf::Depth16Unorm, Tf::Depth24Plus, Tf::Depth32Float] {
        assert_eq!(mask(fmt, Ta::All, d_clear, s_clear), (d_clear, None));
        assert_eq!(mask(fmt, Ta::DepthOnly, d_clear, s_clear), (d_clear, None));
        assert_eq!(mask(fmt, Ta::StencilOnly, d_clear, s_clear), (None, None));
    }

    let (flags, _) = plan_dsv_attachment(Tf::Rgba8Unorm, Ta::All, true, true);
    assert_eq!(writable_dsv_ops(Tf::Rgba8Unorm, flags, d_clear, s_clear), (None, None));
}

#[test]
fn depth_stencil_lazy_init_omits_excluded_planes_and_keeps_included_readonly() {
    use super::clear::{dsv_included_planes, plan_dsv_attachment, writable_dsv_ops};
    use super::init::depth_stencil_lazy_init_planes;
    use crate::types::{LoadOp, Operations, StoreOp, TextureAspect as Ta, TextureFormat as Tf};

    let d_clear = Some(Operations { load: LoadOp::Clear(1.0_f32), store: StoreOp::Store });
    let d_clear_discard =
        Some(Operations { load: LoadOp::Clear(1.0_f32), store: StoreOp::Discard });
    let d_load_discard = Some(Operations { load: LoadOp::Load, store: StoreOp::Discard });
    let s_clear = Some(Operations { load: LoadOp::Clear(7_u32), store: StoreOp::Store });
    let s_load_store = Some(Operations { load: LoadOp::Load, store: StoreOp::Store });
    let s_load_discard = Some(Operations { load: LoadOp::Load, store: StoreOp::Discard });

    let record = |tex_fmt: Tf,
                  view_fmt: Tf,
                  aspect: Ta,
                  d: Option<Operations<f32>>,
                  s: Option<Operations<u32>>| {
        let (d_inc, s_inc) = dsv_included_planes(view_fmt, aspect);
        let (flags, _) = plan_dsv_attachment(view_fmt, aspect, d.is_some(), s.is_some());
        let (eff_d, eff_s) = writable_dsv_ops(view_fmt, flags, d, s);
        let (planes, len) = depth_stencil_lazy_init_planes(tex_fmt, d_inc, s_inc, eff_d, eff_s);
        planes[..len].to_vec()
    };

    for fmt in [Tf::Depth24PlusStencil8, Tf::Depth32FloatStencil8] {
        // DepthOnly: stencil plane 1 is omitted (neither needs_clear nor next_init recorded).
        assert_eq!(record(fmt, fmt, Ta::DepthOnly, None, s_clear), [(0, true, true)]);
        assert_eq!(record(fmt, fmt, Ta::DepthOnly, d_clear, s_clear), [(0, false, true)]);
        assert_eq!(
            record(fmt, fmt, Ta::DepthOnly, d_clear_discard, s_load_discard),
            [(0, false, false)]
        );
        // StencilOnly: depth plane 0 is omitted; stencil retains lazy-init plane index 1.
        assert_eq!(record(fmt, fmt, Ta::StencilOnly, d_clear, None), [(1, true, true)]);
        assert_eq!(record(fmt, fmt, Ta::StencilOnly, d_clear, s_clear), [(1, false, true)]);
        assert_eq!(
            record(fmt, fmt, Ta::StencilOnly, d_load_discard, s_load_store),
            [(1, true, true)]
        );
        // All: genuinely included read-only planes still record `(plane, true, true)`.
        assert_eq!(
            record(fmt, fmt, Ta::All, None, s_clear),
            [(0, true, true), (1, false, true)]
        );
        assert_eq!(
            record(fmt, fmt, Ta::All, d_clear_discard, None),
            [(0, false, false), (1, true, true)]
        );
        assert_eq!(record(fmt, fmt, Ta::All, None, None), [(0, true, true), (1, true, true)]);
    }

    // Single-aspect view formats over a combined depth-stencil texture omit the absent plane.
    assert_eq!(
        record(Tf::Depth24PlusStencil8, Tf::Stencil8, Ta::All, d_clear, s_clear),
        [(1, false, true)]
    );
    assert_eq!(
        record(Tf::Depth24PlusStencil8, Tf::Depth24Plus, Ta::All, d_clear, s_clear),
        [(0, false, true)]
    );

    // Single-aspect textures omit everything when excluded and preserve lazy-init plane index 0.
    assert_eq!(record(Tf::Stencil8, Tf::Stencil8, Ta::All, None, None), [(0, true, true)]);
    assert_eq!(record(Tf::Stencil8, Tf::Stencil8, Ta::All, d_clear, s_clear), [(0, false, true)]);
    assert!(record(Tf::Stencil8, Tf::Stencil8, Ta::DepthOnly, d_clear, s_clear).is_empty());

    assert_eq!(record(Tf::Depth32Float, Tf::Depth32Float, Ta::All, None, None), [(0, true, true)]);
    assert_eq!(
        record(Tf::Depth32Float, Tf::Depth32Float, Ta::DepthOnly, None, s_clear),
        [(0, true, true)]
    );
    assert_eq!(
        record(Tf::Depth32Float, Tf::Depth32Float, Ta::DepthOnly, d_clear, s_clear),
        [(0, false, true)]
    );
    assert!(record(Tf::Depth32Float, Tf::Depth32Float, Ta::StencilOnly, d_clear, s_clear).is_empty());
}

#[test]
fn raw_transitions_reject_combined_exclusive_write_states() {
    use super::EncodingState;
    use crate::dx12::{Dx12Device, Dx12Instance};
    use crate::types::{
        BufferDescriptor, BufferUsages, CommandEncoderDescriptor, DeviceDescriptor, Error,
        ErrorFilter, Extent3d, InstanceFlags, RequestAdapterOptions, TextureDescriptor,
        TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor,
    };

    fn assert_rejected(device: &Dx12Device, f: impl FnOnce()) {
        let before = device.error_gen();
        device.push_error_scope(ErrorFilter::Validation);
        f();
        let err = device.pop_error_scope();
        assert_eq!(device.error_gen(), before + 1);
        assert!(
            matches!(err, Some(Error::Validation { .. })),
            "expected validation error, got {err:?}"
        );
    }

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    let (device, _queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_raw_transition_validation"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");

    let tex = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 2,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT
                | TextureUsages::COPY_SRC
                | TextureUsages::COPY_DST
                | TextureUsages::TEXTURE_BINDING,
            view_formats: &[] as &[TextureFormat],
        })
        .expect("create texture");
    let view = tex.create_view(&TextureViewDescriptor::default()).expect("create view");
    let buf = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 64,
            usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
        .expect("create default buffer");
    let upload = device
        .create_buffer(&BufferDescriptor {
            label: None,
            size: 64,
            usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
        .expect("create upload buffer");

    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
    let bad_tex = [
        D3D12_RESOURCE_STATE_RENDER_TARGET | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
        D3D12_RESOURCE_STATE_DEPTH_WRITE | D3D12_RESOURCE_STATE_DEPTH_READ,
        D3D12_RESOURCE_STATE_COPY_DEST | D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_RESOLVE_DEST | D3D12_RESOURCE_STATE_RESOLVE_SOURCE,
    ];
    for state in bad_tex {
        assert_rejected(&device, || enc.queue_texture_subresource(&tex, 0, state));
    }
    assert_rejected(&device, || enc.queue_texture_subresource(&tex, 99, bad_tex[0]));
    // Multi-mip wrappers report once per call rather than once per subresource.
    assert_rejected(&device, || enc.queue_texture_transition(&tex, bad_tex[0]));
    assert_rejected(&device, || enc.queue_texture_view(&view, bad_tex[0]));

    let bad_buf = [
        D3D12_RESOURCE_STATE_COPY_DEST | D3D12_RESOURCE_STATE_COPY_SOURCE,
        D3D12_RESOURCE_STATE_UNORDERED_ACCESS | D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER,
        D3D12_RESOURCE_STATE_COPY_DEST | D3D12_RESOURCE_STATE_UNORDERED_ACCESS,
    ];
    for state in bad_buf {
        assert_rejected(&device, || enc.queue_buffer_transition(&buf, state));
    }
    assert_rejected(&device, || enc.queue_buffer_transition(&upload, bad_buf[0]));
    assert!(enc.scratch().local_tex_states.is_empty());
    assert!(enc.scratch().local_buf_states.is_empty());
    assert!(enc.scratch().pending_barriers.is_empty());
    assert_eq!(enc.encoding_state(), EncodingState::Lazy);

    // Valid transitions succeed, and a subsequent invalid transition leaves recorded state intact.
    let before = device.error_gen();
    let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
    let copy_dst = D3D12_RESOURCE_STATE_COPY_DEST;
    enc.queue_texture_subresource(&tex, 0, rt);
    enc.queue_buffer_transition(&buf, copy_dst);
    assert_eq!(device.error_gen(), before);
    assert_rejected(&device, || enc.queue_texture_subresource(&tex, 0, bad_tex[0]));
    assert_rejected(&device, || enc.queue_buffer_transition(&buf, bad_buf[0]));
    // `tex` has pending lazy-init (skipped); `buf` predicts `COMMON -> COPY_DEST` inline.
    let pb = &enc.scratch().pending_barriers;
    assert_eq!(pb.len(), 1);
    assert_eq!((pb[0].before, pb[0].after), (D3D12_RESOURCE_STATE_COMMON, copy_dst));
    assert_eq!(enc.scratch().local_tex_states[&tex.identity()].subs.get(0), Some(Some((rt, rt))));
    let brec = &enc.scratch().local_buf_states[&buf.identity()];
    assert_eq!((brec.first_needed, brec.final_state), (D3D12_RESOURCE_STATE_COMMON, copy_dst));

    let before = device.error_gen();
    enc.queue_texture_subresource(
        &tex,
        0,
        D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE | D3D12_RESOURCE_STATE_COPY_SOURCE,
    );
    enc.queue_buffer_transition(
        &buf,
        D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER | D3D12_RESOURCE_STATE_COPY_SOURCE,
    );
    assert_eq!(device.error_gen(), before);
    assert_eq!(enc.scratch().pending_barriers.len(), 2);
}

#[test]
fn uav_desc_supports_1d_3d_and_skips_invalid_formats_and_msaa() {
    use super::clear::{
        D3D12_UAV_DIMENSION_TEXTURE1D, D3D12_UAV_DIMENSION_TEXTURE3D, build_tex3d_uav,
        build_uav_desc,
    };
    use crate::types::{TextureFormat as Tf, TextureViewDimension as Tvd};
    use crate::win_com::dxgi::DXGI_FORMAT_R8G8B8A8_UNORM;

    let uav_1d = build_uav_desc(1, Tf::Rgba8Unorm, Tvd::D1, 2, 0, 1, 1).expect("1D uav");
    assert_eq!(uav_1d.Format, DXGI_FORMAT_R8G8B8A8_UNORM);
    assert_eq!(uav_1d.ViewDimension, D3D12_UAV_DIMENSION_TEXTURE1D);

    let uav_3d = build_uav_desc(1, Tf::Rgba8Unorm, Tvd::D3, 1, 0, 1, 8).expect("3D uav");
    assert_eq!(uav_3d.Format, DXGI_FORMAT_R8G8B8A8_UNORM);
    assert_eq!(uav_3d.ViewDimension, D3D12_UAV_DIMENSION_TEXTURE3D);

    for (mip, depth, expected_w) in [(0, 8, 8), (1, 8, 4), (3, 8, 1), (5, 8, 1), (1, 7, 3), (32, 8, 1)] {
        let p = build_tex3d_uav(mip, depth);
        assert_eq!((p.MipSlice, p.FirstWSlice, p.WSize), (mip, 0, expected_w));
    }

    for sample_count in [0, 2, 4] {
        assert!(build_uav_desc(sample_count, Tf::Rgba8Unorm, Tvd::D2, 0, 0, 1, 1).is_none());
    }
    for fmt in [
        Tf::Rgba8UnormSrgb,
        Tf::Bgra8UnormSrgb,
        Tf::Depth32Float,
        Tf::Depth24PlusStencil8,
        Tf::Stencil8,
        Tf::Bc1RgbaUnorm,
        Tf::Bc7RgbaUnorm,
        Tf::NV12,
        Tf::P010,
    ] {
        assert!(build_uav_desc(1, fmt, Tvd::D2, 0, 0, 1, 1).is_none(), "expected None for {fmt:?}");
    }
}

#[test]
fn rtv_1d_and_uav_1d_3d_srgb_skip_on_warp() {
    use super::clear::{D3D12_RTV_DIMENSION_TEXTURE1D, build_rtv_desc};
    use crate::dx12::{Dx12Error, Dx12Instance};
    use crate::types::{
        DeviceDescriptor, Extent3d, InstanceFlags, RequestAdapterOptions, TextureDescriptor,
        TextureDimension as Td, TextureFormat as Tf, TextureUsages, TextureViewDescriptor,
        TextureViewDimension as Tvd,
    };

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    let (device, _queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_1d_3d_srgb_views"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");

    let tex1d = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d { width: 16, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: Td::D1,
            format: Tf::Rgba8Unorm,
            usage: TextureUsages::STORAGE_BINDING | TextureUsages::TEXTURE_BINDING,
            view_formats: &[] as &[Tf],
        })
        .expect("create 1D texture");
    let rtv1d = build_rtv_desc(&tex1d, Tf::Rgba8Unorm, Tvd::D1, 0, 0, 1);
    assert_eq!(rtv1d.ViewDimension, D3D12_RTV_DIMENSION_TEXTURE1D);
    let v1d = tex1d
        .create_view(&TextureViewDescriptor {
            dimension: Some(Tvd::D1),
            base_mip_level: 0,
            mip_level_count: Some(1),
            ..Default::default()
        })
        .expect("create 1D view");
    assert!(v1d.rtv().is_none() && v1d.srv().is_some() && v1d.uav().is_some());
    assert!(matches!(
        tex1d.create_view(&TextureViewDescriptor { dimension: Some(Tvd::D2), ..Default::default() }),
        Err(Dx12Error::InvalidArgument(_))
    ));

    let tex3d = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d { width: 8, height: 8, depth_or_array_layers: 8 },
            mip_level_count: 4,
            sample_count: 1,
            dimension: Td::D3,
            format: Tf::Rgba8Unorm,
            usage: TextureUsages::STORAGE_BINDING | TextureUsages::TEXTURE_BINDING,
            view_formats: &[] as &[Tf],
        })
        .expect("create 3D texture");
    let v3d = tex3d
        .create_view(&TextureViewDescriptor {
            dimension: Some(Tvd::D3),
            base_mip_level: 2,
            mip_level_count: Some(1),
            ..Default::default()
        })
        .expect("create 3D view");
    assert!(v3d.srv().is_some() && v3d.uav().is_some());
    assert!(matches!(
        tex3d.create_view(&TextureViewDescriptor { base_array_layer: 1, ..Default::default() }),
        Err(Dx12Error::InvalidArgument(_))
    ));

    let tex2d = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: Td::D2,
            format: Tf::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT
                | TextureUsages::STORAGE_BINDING
                | TextureUsages::TEXTURE_BINDING,
            view_formats: &[Tf::Rgba8UnormSrgb] as &[Tf],
        })
        .expect("create typeless 2D texture");
    let srgb_usage = Some(TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING);
    let srgb = tex2d
        .create_view(&TextureViewDescriptor { format: Some(Tf::Rgba8UnormSrgb), usage: srgb_usage, ..Default::default() })
        .expect("create sRGB view");
    assert!(srgb.rtv().is_some() && srgb.srv().is_some() && srgb.uav().is_none());
    let linear = tex2d
        .create_view(&TextureViewDescriptor { format: Some(Tf::Rgba8Unorm), ..Default::default() })
        .expect("create linear view");
    assert!(linear.rtv().is_some() && linear.srv().is_some() && linear.uav().is_some());
}

#[test]
fn sub_states_stores_single_subresource_inline_and_handles_empty_and_many() {
    use super::scratch::SubStates;

    let rt = D3D12_RESOURCE_STATE_RENDER_TARGET;
    let srv = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;

    let mut empty = SubStates::new(0);
    assert_eq!(empty.len(), 0);
    assert_eq!(empty.get(0), None);
    assert_eq!(empty.get_mut(0), None);
    assert_eq!(empty.iter().count(), 0);
    let SubStates::Many(v) = &empty else {
        panic!("expected empty Many for 0 subresources");
    };
    assert_eq!(v.capacity(), 0);

    let mut one = SubStates::new(1);
    assert!(matches!(one, SubStates::One(None)));
    assert_eq!(one.len(), 1);
    assert_eq!(one.get(0), Some(None));
    assert_eq!(one.get(1), None);
    assert_eq!(one.get_mut(1), None);
    *one.get_mut(0).expect("slot 0") = Some((rt, srv));
    assert_eq!(one.get(0), Some(Some((rt, srv))));
    assert_eq!(
        one.iter().copied().collect::<Vec<_>>(),
        vec![Some((rt, srv))]
    );

    let mut many = SubStates::new(3);
    assert!(matches!(many, SubStates::Many(_)));
    assert_eq!(many.len(), 3);
    assert_eq!(many.get(3), None);
    *many.get_mut(1).expect("slot 1") = Some((rt, rt));
    assert_eq!(many.get(0), Some(None));
    assert_eq!(many.get(1), Some(Some((rt, rt))));
    assert_eq!(many.get(2), Some(None));
}

#[test]
fn encoder_scratch_clear_preserves_bounded_capacity_and_is_send() {
    use super::Dx12EncoderScratch;
    use super::scratch::{SCRATCH_MAP_RETAIN_CAP, SCRATCH_VEC_RETAIN_CAP};

    fn assert_send<T: Send>() {}
    assert_send::<Dx12EncoderScratch>();
    assert_send::<Box<Dx12EncoderScratch>>();

    let mut scratch = Dx12EncoderScratch::default();
    assert!(scratch.is_empty());
    scratch.retained.buffers.reserve(16);
    scratch
        .retained
        .textures
        .reserve(SCRATCH_VEC_RETAIN_CAP * 4);
    scratch.local_tex_states.reserve(8);
    scratch.local_buf_states.reserve(SCRATCH_MAP_RETAIN_CAP * 4);
    scratch.clear();
    assert!(scratch.is_empty());
    assert!(scratch.retained.buffers.capacity() >= 16);
    assert!(scratch.retained.buffers.capacity() <= SCRATCH_VEC_RETAIN_CAP);
    assert!(scratch.retained.textures.capacity() <= SCRATCH_VEC_RETAIN_CAP);
    assert!(scratch.local_tex_states.capacity() >= 8);
    assert!(scratch.local_tex_states.capacity() <= SCRATCH_MAP_RETAIN_CAP);
    assert_eq!(scratch.local_buf_states.capacity(), 0);
}

#[test]
fn predicted_first_use_barriers_fold_preamble_and_preserve_fallbacks() {
    use std::sync::atomic::Ordering;

    use super::{
        Dx12ComputePassDescriptor, Dx12RenderPassColorAttachment, Dx12RenderPassDescriptor,
        ListState,
    };
    use crate::dx12::Dx12Instance;
    use crate::types::{
        BufferDescriptor, BufferUsages, Color, CommandEncoderDescriptor, DeviceDescriptor,
        Extent3d, InstanceFlags, LoadOp, Operations, PollType, RequestAdapterOptions, StoreOp,
        TextureDescriptor, TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor,
    };

    assert_eq!(D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_COMMON);
    let (present, rt) = (D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET);
    let (copy_dst, copy_src) = (D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE);
    let vb = D3D12_RESOURCE_STATE_VERTEX_AND_CONSTANT_BUFFER;

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let (device, queue) = instance
        .request_adapter(&RequestAdapterOptions { force_fallback_adapter: true, ..Default::default() })
        .expect("select WARP adapter")
        .request_device(&DeviceDescriptor { label: Some("dx12_pred_preamble"), ..Default::default() })
        .expect("create WARP D3D12 device");
    let new_enc = || device.create_command_encoder(&CommandEncoderDescriptor::default()).expect("enc");
    let total_lists = || { let (_, c, r) = queue.sync.cmd_pool.test_counters(); c + r };
    let tex = device.create_texture(&TextureDescriptor {
        label: None, size: Extent3d { width: 4, height: 4, depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC | TextureUsages::COPY_DST,
        view_formats: &[] as &[TextureFormat],
    }).expect("create texture");
    let view = tex.create_view(&TextureViewDescriptor::default()).expect("create view");
    let mk_buf = |usage| device.create_buffer(&BufferDescriptor { label: None, size: 64, usage, mapped_at_creation: false }).expect("buf");
    let (buf, rb) = (mk_buf(BufferUsages::COPY_SRC | BufferUsages::COPY_DST), mk_buf(BufferUsages::COPY_DST | BufferUsages::MAP_READ));
    let pass_desc = Dx12RenderPassDescriptor {
        label: None,
        color_attachments: &[Some(Dx12RenderPassColorAttachment {
            view: &view, resolve_target: None,
            ops: Operations { load: LoadOp::Clear(Color::BLUE), store: StoreOp::Store },
        })],
        depth_stencil_attachment: None,
    };

    // Pending lazy zero-init (texture & buffer) and staged uploads skip prediction.
    let assert_tex_unpredicted = |enc: &mut super::Dx12CommandEncoder, st| {
        enc.queue_texture_subresource(&tex, 0, st);
        assert!(enc.scratch().pending_barriers.is_empty());
        assert_eq!(enc.scratch().local_tex_states[&tex.identity()].subs.get(0), Some(Some((st, st))));
    };
    let assert_buf_unpredicted = |enc: &mut super::Dx12CommandEncoder, st| {
        enc.queue_buffer_transition(&buf, st);
        assert!(enc.scratch().pending_barriers.is_empty());
        assert_eq!(enc.scratch().local_buf_states[&buf.identity()].first_needed, st);
    };
    assert_tex_unpredicted(&mut new_enc(), rt);
    assert_eq!(tex.committed_subresource_state(0), present);

    buf.needs_zero_init.store(true, Ordering::Release);
    assert_buf_unpredicted(&mut new_enc(), copy_dst);
    buf.needs_zero_init.store(false, Ordering::Release);

    queue.write_buffer(&buf, 0, &[0xAB; 64]).expect("stage write");
    assert_buf_unpredicted(&mut new_enc(), copy_src);

    // Initialize `tex` to `PRESENT` and flush `buf` to `COPY_DEST`.
    let mut enc = new_enc();
    drop(enc.begin_render_pass(&pass_desc).expect("init pass"));
    enc.transition_for_present(&tex);
    queue.submit([enc.finish().expect("finish")]).expect("submit init");
    device.poll(PollType::wait_indefinitely()).expect("poll init");
    assert!(!tex.lazy_init.as_ref().expect("rt lazy_init").has_uninit());
    assert_eq!((tex.committed_subresource_state(0), buf.committed_state()), (present, copy_dst));

    // Steady state folds into 1 list (0 preamble); descriptor heaps bind lazily on first pass.
    let t0 = total_lists();
    let mut enc = new_enc();
    enc.copy_buffer_to_buffer(&buf, 0, &rb, 0, 64).expect("copy");
    assert!(!enc.heaps_bound, "copy-only work must not bind descriptor heaps");
    drop(enc.begin_render_pass(&pass_desc).expect("steady pass"));
    assert!(enc.heaps_bound);
    enc.transition_for_present(&tex);
    assert_eq!(enc.scratch().local_tex_states[&tex.identity()].subs.get(0), Some(Some((present, present))));
    assert_eq!(enc.scratch().local_buf_states[&buf.identity()].first_needed, copy_dst);
    let cb = enc.finish().expect("finish steady");
    let t1 = total_lists();
    assert_eq!(t1 - t0, 1);
    queue.submit([cb]).expect("submit steady");
    assert_eq!(total_lists() - t1, 0, "steady-state submit must skip preamble list");
    assert_eq!((tex.committed_subresource_state(0), buf.committed_state()), (present, copy_src));

    // Compute pass binds heaps lazily; abandoning a predicted barrier leaves shared state intact.
    let mut comp = new_enc();
    drop(comp.begin_compute_pass(&Dx12ComputePassDescriptor::default()).expect("compute pass"));
    assert!(comp.heaps_bound);
    let mut abandoned = new_enc();
    abandoned.queue_buffer_transition(&buf, copy_dst);
    assert_eq!((abandoned.list_state(), abandoned.scratch().pending_barriers.len()), (ListState::Closed, 1));
    drop((comp, abandoned));
    assert_eq!(buf.committed_state(), copy_src);

    // Concurrent mismatch (`X != pred`, with `X == target`): preamble emits `X -> pred`.
    let (mut stale, mut racer) = (new_enc(), new_enc());
    drop(stale.begin_render_pass(&pass_desc).expect("stale pass"));
    stale.clear_buffer(&buf, 0, Some(64)).expect("stale clear");
    drop(racer.begin_render_pass(&pass_desc).expect("racer pass"));
    racer.clear_buffer(&buf, 0, Some(64)).expect("racer clear");
    queue.submit([racer.finish().expect("racer finish")]).expect("racer submit");
    let stale_cb = stale.finish().expect("stale finish");
    assert_eq!(stale_cb.scratch.initial_buf_states[0].first_needed, copy_src);
    assert_eq!(stale_cb.scratch.initial_tex_states[0].subs.get(0), Some(Some((present, rt))));
    let before_stale = total_lists();
    queue.submit([stale_cb]).expect("stale submit");
    assert_eq!(total_lists() - before_stale, 1, "stale prediction must emit fallback preamble");
    assert_eq!((tex.committed_subresource_state(0), buf.committed_state()), (rt, copy_dst));
    device.poll(PollType::wait_indefinitely()).expect("poll final");

    // Subsequent read-only combination preserves `first_needed` and coalesces the barrier.
    let mut combo = new_enc();
    combo.queue_buffer_transition(&buf, copy_src);
    combo.queue_buffer_transition(&buf, vb);
    let r = &combo.scratch().local_buf_states[&buf.identity()];
    assert_eq!((r.first_needed, r.final_state, combo.scratch().pending_barriers.len()), (copy_dst, copy_src | vb, 1));
}
