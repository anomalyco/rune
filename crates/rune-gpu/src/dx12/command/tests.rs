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