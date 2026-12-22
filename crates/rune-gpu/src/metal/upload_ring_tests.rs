//! GPU-free planner tests for [`RingSlabPlan`] and hardware round-trip tests for
//! [`MetalUploadRing`].
//!
//! Because `crates/rune-gpu/src/lib.rs` gates `pub mod metal;` on
//! `#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]`, this suite compiles and runs
//! on Apple targets (including scheduled/manual macOS and iOS CI).

use std::sync::Arc;
use std::sync::atomic::Ordering;

use super::exports;
use super::upload_ring::{
    BASE_SLAB_BYTES, MIN_SLICE_ALIGN, RING_MAX_SLICE, RingSlabPlan, RingStats, align_up,
    normalize_align, slab_capacity_for,
};
use super::write_check::Span;
use crate::types::{
    BufferDescriptor, BufferSize, BufferUsages, CommandEncoderDescriptor, DeviceDescriptor,
    Extent3d, InstanceDescriptor, MapMode, Origin3d, PollType, RequestAdapterOptions,
    TexelCopyBufferInfo, TexelCopyBufferLayout, TexelCopyTextureInfo, TextureAspect,
    TextureDimension, TextureFormat, TextureUsages,
};

fn open_metal() -> Option<(exports::Device, exports::Queue)> {
    let instance = exports::Instance::new(InstanceDescriptor::new_without_display_handle());
    let adapter =
        rune_core::task::block_on(instance.request_adapter(&RequestAdapterOptions::default()))
            .ok()?;
    rune_core::task::block_on(adapter.request_device(&DeviceDescriptor::default())).ok()
}

fn sz(n: u64) -> BufferSize {
    BufferSize::new(n).expect("expected non-zero BufferSize")
}

#[test]
fn alignment_and_slab_capacity_growth_and_overflow() {
    assert_eq!(normalize_align(0), Some(MIN_SLICE_ALIGN));
    assert_eq!(normalize_align(4), Some(MIN_SLICE_ALIGN));
    assert_eq!(normalize_align(16), Some(16));
    assert_eq!(normalize_align(24), Some(32));
    assert_eq!(normalize_align(256), Some(256));
    assert_eq!(normalize_align(1u64 << 63), Some(1u64 << 63));
    assert_eq!(normalize_align((1u64 << 63) + 1), None);

    assert_eq!(align_up(0, 16), Some(0));
    assert_eq!(align_up(1, 16), Some(16));
    assert_eq!(align_up(16, 16), Some(16));
    assert_eq!(align_up(u64::MAX - 4, 16), None);

    let max = 256 * 1024 * 1024;
    assert_eq!(slab_capacity_for(0, max), None);
    assert_eq!(slab_capacity_for(4, max), Some(BASE_SLAB_BYTES));
    assert_eq!(slab_capacity_for(BASE_SLAB_BYTES, max), Some(BASE_SLAB_BYTES));
    assert_eq!(slab_capacity_for(BASE_SLAB_BYTES + 1, max), Some(BASE_SLAB_BYTES * 2));
    assert_eq!(slab_capacity_for(RING_MAX_SLICE, max), Some(RING_MAX_SLICE));
    assert_eq!(slab_capacity_for(300 * 1024, 320 * 1024), Some(320 * 1024));
    assert_eq!(slab_capacity_for(128, 64 * 1024), Some(64 * 1024));
    assert_eq!(slab_capacity_for(320 * 1024 + 1, 320 * 1024), None);
    assert_eq!(slab_capacity_for(u64::MAX, u64::MAX), None);

    let packed = Span::packed(64, 16, 64);
    let rebased = packed.rebased_to(128).expect("rebased_to");
    assert_eq!(rebased.offset(), 128);
    assert_eq!(rebased.bytes(), 128..192);
    assert_eq!((rebased.row(), rebased.image()), (16, 64));
    assert!(packed.rebased_to(usize::MAX - 32).is_none());
}

#[test]
fn bump_alignment_wrap_and_smallest_free_reuse() {
    let mut plan: RingSlabPlan<u64> = RingSlabPlan::new();
    assert_eq!(plan.stats(), RingStats::default());
    assert!(plan.try_lease(16, 16).is_none());

    let (s1, o0, _) = plan.install_and_lease(BASE_SLAB_BYTES, 1, 4, 4).expect("install s1");
    assert_eq!(o0, 0);
    let (s1_b, o1, _) = plan.try_lease(20, 4).expect("bump s1");
    assert_eq!((s1_b, o1), (s1, 16));
    let (s1_c, o2, _) = plan.try_lease(8, 256).expect("bump aligned s1");
    assert_eq!((s1_c, o2), (s1, 256));
    assert_eq!(plan.stats().active_cursor, 264);
    assert_eq!(plan.stats().active_leases, 3);

    // Exhaust remaining space on s1 -> caller must install a second slab; s1 moves to in_flight
    // because it still holds active leases.
    assert!(plan.try_lease(BASE_SLAB_BYTES, 16).is_none());
    let (s2, o_big, _) = plan
        .install_and_lease(BASE_SLAB_BYTES * 2, 2, BASE_SLAB_BYTES + 16, 16)
        .expect("install s2");
    assert_ne!(s1, s2);
    assert_eq!(o_big, 0);
    assert_eq!(plan.stats().in_flight_slabs, 1);

    // Release all leases without encoding; both slabs retire at serial 0 into free.
    plan.release_lease(s1, o0, 4, false);
    plan.release_lease(s1, o1, 20, false);
    plan.release_lease(s1, o2, 8, false);
    assert_eq!(plan.retire_completed(0, |_| true), 1);
    plan.mark_encoded(s2);
    plan.release_lease(s2, o_big, BASE_SLAB_BYTES + 16, true);
    plan.seal_pending(1);
    assert_eq!(plan.retire_completed(1, |_| true), 1);
    assert_eq!(plan.stats().free_slabs, 2);

    // Small lease picks the smallest fitting free slab (s1, 256 KiB) over s2 (512 KiB).
    let (picked, off, &tag) = plan.try_lease(64, 16).expect("reuse smallest");
    assert_eq!((picked, off, tag), (s1, 0, 1));
}

#[test]
fn reclaim_unused_tail_non_tail_and_full_reset() {
    let mut plan: RingSlabPlan<()> = RingSlabPlan::new();
    let (s, o1, _) = plan.install_and_lease(BASE_SLAB_BYTES, (), 16, 16).expect("l1");
    let (_, o2, _) = plan.try_lease(16, 16).expect("l2");
    assert_eq!((o1, o2, plan.stats().active_cursor), (0, 16, 32));

    // Releasing non-tail while l2 is still open leaves cursor intact.
    plan.release_lease(s, o1, 16, false);
    assert_eq!(plan.stats().active_cursor, 32);
    assert_eq!(plan.stats().active_leases, 1);

    // Releasing the last lease on an undirty active slab resets cursor to 0.
    plan.release_lease(s, o2, 16, false);
    assert_eq!(plan.stats().active_cursor, 0);
    assert_eq!(plan.stats().active_leases, 0);

    // When an earlier slice is encoded, tail reclaim stops at the unused slice's offset and
    // middle unused reclaim leaves later encoded bytes untouched.
    let (_, e1, _) = plan.try_lease(16, 16).expect("e1");
    plan.mark_encoded(s);
    plan.release_lease(s, e1, 16, true);
    let (_, u_tail, _) = plan.try_lease(32, 16).expect("u_tail");
    assert_eq!(plan.stats().active_cursor, 48);
    plan.release_lease(s, u_tail, 32, false);
    assert_eq!(plan.stats().active_cursor, 16);

    let (_, u_mid, _) = plan.try_lease(16, 16).expect("u_mid");
    let (_, e2, _) = plan.try_lease(16, 16).expect("e2");
    assert_eq!((u_mid, e2), (16, 32));
    plan.mark_encoded(s);
    plan.release_lease(s, e2, 16, true);
    plan.release_lease(s, u_mid, 16, false);
    assert_eq!(plan.stats().active_cursor, 48);
}

#[test]
fn active_lease_external_owner_and_late_dirty_block_recycle() {
    let mut plan: RingSlabPlan<Arc<()>> = RingSlabPlan::new();
    let owner = Arc::new(());
    let (s1, o1, _) = plan.install_and_lease(BASE_SLAB_BYTES, Arc::clone(&owner), 16, 16).expect("s1");
    let (_, o2, _) = plan.try_lease(16, 16).expect("s1_b");
    plan.mark_encoded(s1);
    plan.release_lease(s1, o1, 16, true);
    plan.seal_pending(1);
    assert!(!plan.has_unsealed());
    assert_eq!(plan.stats().in_flight_slabs, 1);

    // Add a second slab sealed at serial 1 with no external owner to verify non-HOL retirement.
    let (s2, o3, _) = plan.install_and_lease(BASE_SLAB_BYTES, Arc::new(()), 16, 16).expect("s2");
    plan.mark_encoded(s2);
    plan.release_lease(s2, o3, 16, true);
    plan.seal_pending(1);

    // s1 stays in_flight because o2 is still leased; s2 retires immediately.
    assert_eq!(plan.retire_completed(1, |a| Arc::strong_count(a) == 1), 1);
    assert_eq!(plan.stats().in_flight_slabs, 1);
    assert_eq!(plan.stats().free_slabs, 1);

    // o2 commits late into the next batch: marks s1 dirty while already in_flight.
    plan.mark_encoded(s1);
    plan.release_lease(s1, o2, 16, true);
    assert!(plan.has_unsealed());
    assert_eq!(plan.retire_completed(1, |_| true), 0);

    // Next submit stamps serial 2; serial 1 cannot retire it, nor can serial 2 while `owner` lives.
    plan.seal_pending(2);
    assert_eq!(plan.retire_completed(1, |_| true), 0);
    assert_eq!(plan.retire_completed(2, |a| Arc::strong_count(a) == 1), 0);

    drop(owner);
    assert_eq!(plan.retire_completed(2, |a| Arc::strong_count(a) == 1), 1);
    assert_eq!(plan.stats().in_flight_slabs, 0);
    assert_eq!(plan.stats().free_slabs, 2);
}

#[test]
fn soft_trim_drops_oversized_and_excess_and_clear_empties_idle() {
    let mut plan: RingSlabPlan<u64> = RingSlabPlan::new();
    for (tag, size, serial) in [(1, BASE_SLAB_BYTES, 1), (2, BASE_SLAB_BYTES * 2, 2), (3, BASE_SLAB_BYTES, 3)] {
        let (id, off, _) = plan.install_and_lease(size, tag, 16, 16).expect("install");
        plan.mark_encoded(id);
        plan.release_lease(id, off, 16, true);
        plan.seal_pending(serial);
    }
    assert_eq!(plan.retire_completed(3, |_| true), 3);
    assert!(plan.needs_soft_trim());

    let mut dropped = Vec::new();
    plan.soft_trim(&mut dropped);
    dropped.sort_unstable();
    assert_eq!(dropped, vec![2, 3]);
    assert!(!plan.needs_soft_trim());
    assert_eq!(plan.stats().free_slabs, 1);

    // Lease the warm slab and add a live oversized active slab; clear drops only idle slabs.
    let (warm, off, _) = plan.try_lease(16, 16).expect("warm");
    plan.release_lease(warm, off, 16, false);
    assert_eq!(plan.stats().active_slabs, 1);
    let mut rest_dropped = Vec::new();
    plan.clear(&mut rest_dropped);
    assert_eq!(rest_dropped, vec![1]);
    assert_eq!(plan.stats(), RingStats::default());

    // Idle oversized active slab is dropped by soft_trim, while leased active slab survives clear.
    let (big, boff, _) = plan.install_and_lease(BASE_SLAB_BYTES * 2, 9, 16, 16).expect("big");
    let mut keep_leased = Vec::new();
    plan.clear(&mut keep_leased);
    assert!(keep_leased.is_empty());
    plan.release_lease(big, boff, 16, false);
    assert!(plan.needs_soft_trim());
    plan.soft_trim(&mut keep_leased);
    assert_eq!(keep_leased, vec![9]);
    assert!(!plan.has_any_slabs());
}

#[test]
fn metal_upload_ring_packs_reuses_and_rests_to_baseline() {
    let Some((device, queue)) = open_metal() else { return };
    device.poll(PollType::wait_indefinitely()).expect("baseline poll");
    let base_buffers = device.0.shared.buffers.load(Ordering::Acquire);
    let ring = &device.0.shared.trim.upload_ring;
    assert_eq!(ring.stats(), RingStats::default());

    let dst = device.create_buffer(&BufferDescriptor {
        label: Some("ring_dst"),
        size: 64,
        usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
        mapped_at_creation: false,
    });
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("ring_rb"),
        size: 64,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    // Idle partial `write_buffer_with` copies via `Store::write_ahead` and reclaims its slice.
    let mut idle_view = queue.write_buffer_with(&dst, 0, sz(16)).expect("idle_view");
    idle_view.fill(0x11);
    assert_eq!(ring.stats().active_leases, 1);
    drop(idle_view);
    assert_eq!(ring.stats().active_leases, 0);
    assert_eq!(ring.stats().active_cursor, 0);

    // Hold an open encoder over `dst` so partial `write_buffer_with` and `write_buffer` stage
    // through `MetalUploadRing` instead of swapping `Store` storage.
    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.copy_buffer_to_buffer(&dst, 0, &rb, 0, Some(64));
    let mut v1 = queue.write_buffer_with(&dst, 0, sz(16)).expect("v1");
    let mut v2 = queue.write_buffer_with(&dst, 16, sz(16)).expect("v2");
    assert_ne!(v1.as_ptr(), v2.as_ptr());
    v1.fill(0xAA);
    v2.fill(0xBB);
    drop(v1);
    drop(v2);
    queue.write_buffer(&dst, 32, &[0xCC; 32]);
    assert_eq!(ring.stats().active_slabs, 1);
    assert_eq!(ring.stats().in_flight_slabs, 0);

    enc.map_buffer_on_submit(&rb, MapMode::Read, .., |res| assert!(res.is_ok()));
    let idx = queue.submit([enc.finish()]);
    device
        .poll(PollType::Wait { submission_index: Some(idx), timeout: None })
        .expect("wait submit");
    let got = rb.slice(..).get_mapped_range().expect("map").to_vec();
    rb.unmap();
    assert_eq!((&got[0..16], &got[16..32], &got[32..64]), (&[0xAA; 16][..], &[0xBB; 16][..], &[0xCC; 32][..]));
    assert_eq!(ring.stats().free_slabs, 1);

    // Second frame reuses the warm 256 KiB slab with zero extra Metal buffers created.
    let warm_buffers = device.0.shared.buffers.load(Ordering::Acquire);
    let mut enc2 = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc2.copy_buffer_to_buffer(&dst, 0, &rb, 0, Some(64));
    queue.write_buffer(&dst, 0, &[0x55; 64]);
    assert_eq!(device.0.shared.buffers.load(Ordering::Acquire), warm_buffers);
    let _ = queue.submit([enc2.finish()]);

    // Full rest (`wait_indefinitely`) drops the warm slab and returns `hal.buffers` to baseline.
    drop((dst, rb));
    device.poll(PollType::wait_indefinitely()).expect("rest poll");
    assert_eq!(ring.stats(), RingStats::default());
    assert_eq!(device.0.shared.buffers.load(Ordering::Acquire), base_buffers);
}

#[test]
fn metal_upload_ring_write_texture_rebased_offset_round_trip() {
    let Some((device, queue)) = open_metal() else { return };
    device.poll(PollType::wait_indefinitely()).expect("baseline poll");
    let base_buffers = device.0.shared.buffers.load(Ordering::Acquire);

    let tex = device.create_texture(&exports::TextureDescriptor {
        label: Some("ring_tex"),
        size: Extent3d { width: 4, height: 2, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: TextureDimension::D2,
        format: TextureFormat::Rgba8Unorm,
        usage: TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let rb = device.create_buffer(&BufferDescriptor {
        label: Some("ring_tex_rb"),
        size: 256 * 2,
        usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let row_a = [10u8, 20, 30, 255].repeat(4);
    let row_b = [40u8, 50, 60, 255].repeat(4);
    let half = Extent3d { width: 4, height: 1, depth_or_array_layers: 1 };
    queue.write_texture(
        TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: Origin3d { x: 0, y: 0, z: 0 }, aspect: TextureAspect::All },
        &row_a,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(1) },
        half,
    );
    queue.write_texture(
        TexelCopyTextureInfo { texture: &tex, mip_level: 0, origin: Origin3d { x: 0, y: 1, z: 0 }, aspect: TextureAspect::All },
        &row_b,
        TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(16), rows_per_image: Some(1) },
        half,
    );
    let stats = device.0.shared.trim.upload_ring.stats();
    assert_eq!(stats.active_slabs, 1);
    assert!(stats.active_cursor >= 32);

    let mut enc = device.create_command_encoder(&CommandEncoderDescriptor::default());
    enc.copy_texture_to_buffer(
        tex.as_image_copy(),
        TexelCopyBufferInfo {
            buffer: &rb,
            layout: TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: Some(2) },
        },
        Extent3d { width: 4, height: 2, depth_or_array_layers: 1 },
    );
    enc.map_buffer_on_submit(&rb, MapMode::Read, .., |res| assert!(res.is_ok()));
    let _ = queue.submit([enc.finish()]);
    device.poll(PollType::wait_indefinitely()).expect("poll tex");
    let bytes = rb.slice(..).get_mapped_range().expect("map tex");
    assert_eq!(&bytes[0..16], row_a.as_slice());
    assert_eq!(&bytes[256..272], row_b.as_slice());
    drop(bytes);
    rb.unmap();
    drop((tex, rb));
    device.poll(PollType::wait_indefinitely()).expect("rest poll");
    assert_eq!(device.0.shared.buffers.load(Ordering::Acquire), base_buffers);
}
