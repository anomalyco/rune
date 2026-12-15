//! Pure unit tests for DX12 buffer read-state combination (#7762) and placed `DEFAULT` heap
//! alignment gating (#7761).

use windows::Win32::Graphics::Direct3D12::*;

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