//! GPU-free sizing, monotonic high-water zeroing, and trim tests for Vulkan [`UploadRing`].

use std::sync::{Arc, Mutex, Weak};

use super::{
    BASE_SLAB_BYTES, MAX_SLAB_BYTES, UPLOAD_SLAB_SIZE, UploadRing, UploadSlab, UploadSlabMeta,
    UploadTrimOutcome, advance_high_water, aligned_upload_reservation, slab_capacity_for,
};
use crate::vulkan::allocator::align_up;
use crate::vulkan::{lock_unpoison, vk_ffi as vk};

fn push_sized_slab(
    ring: &UploadRing,
    size: u64,
    oversized: bool,
    cursor: u64,
    high_water: u64,
    active_leases: u32,
    pinned_submissions: u32,
) -> Arc<UploadSlab> {
    let mut state = lock_unpoison(&ring.state);
    let id = state.next_id;
    state.next_id += 1;
    let slab = Arc::new(UploadSlab {
        id,
        buffer: vk::Buffer::from_raw(id),
        allocation: Mutex::new(None),
        size,
        oversized,
        meta: Mutex::new(UploadSlabMeta { cursor, high_water, active_leases, pinned_submissions }),
    });
    state.slabs.push(Arc::clone(&slab));
    slab
}

#[test]
fn slab_capacity_for_grows_geometrically_and_clamps() {
    assert_eq!(BASE_SLAB_BYTES, 256 * 1024);
    assert_eq!(MAX_SLAB_BYTES, 2 * 1024 * 1024);
    assert_eq!(UPLOAD_SLAB_SIZE, MAX_SLAB_BYTES);

    assert_eq!(slab_capacity_for(0, 0), BASE_SLAB_BYTES);
    assert_eq!(slab_capacity_for(1, 0), BASE_SLAB_BYTES);
    assert_eq!(slab_capacity_for(BASE_SLAB_BYTES, 0), BASE_SLAB_BYTES);
    assert_eq!(slab_capacity_for(BASE_SLAB_BYTES + 1, 0), 512 * 1024);
    assert_eq!(slab_capacity_for(512 * 1024, 0), 512 * 1024);
    assert_eq!(slab_capacity_for(512 * 1024 + 1, 0), 1024 * 1024);
    assert_eq!(slab_capacity_for(1024 * 1024, 0), 1024 * 1024);
    assert_eq!(slab_capacity_for(1024 * 1024 + 1, 0), MAX_SLAB_BYTES);
    assert_eq!(slab_capacity_for(MAX_SLAB_BYTES, 0), MAX_SLAB_BYTES);
    assert_eq!(slab_capacity_for(MAX_SLAB_BYTES + 1, 0), MAX_SLAB_BYTES);

    assert_eq!(slab_capacity_for(64, 64 * 1024), BASE_SLAB_BYTES);
    assert_eq!(slab_capacity_for(64, BASE_SLAB_BYTES), 512 * 1024);
    assert_eq!(slab_capacity_for(64, 512 * 1024), 1024 * 1024);
    assert_eq!(slab_capacity_for(64, 1024 * 1024), MAX_SLAB_BYTES);
    assert_eq!(slab_capacity_for(64, MAX_SLAB_BYTES), MAX_SLAB_BYTES);

    assert_eq!(slab_capacity_for(u64::MAX, 0), MAX_SLAB_BYTES);
    assert_eq!(slab_capacity_for(64, u64::MAX), MAX_SLAB_BYTES);
    assert_eq!(slab_capacity_for(u64::MAX, u64::MAX), MAX_SLAB_BYTES);
}

#[test]
fn advance_high_water_zeroes_only_newly_exposed_bytes_and_stays_monotonic() {
    let mut backing = [0xCCu8; 256];
    let mut hw = 0u64;

    // Initial lease zeroes only [0..16), leaving untouched tail at sentinel 0xCC.
    let (s0, e0) = advance_high_water(&mut hw, 16);
    assert_eq!((s0, e0, hw), (0, 16, 16));
    backing[s0 as usize..e0 as usize].fill(0);
    backing[0..16].fill(0x11);
    assert!(backing[16..].iter().all(|&b| b == 0xCC));

    // Alignment gap [16..64) plus aligned lease [64..80) are both zeroed; [0..16) stays intact.
    let aligned = align_up(16, 64).expect("align_up");
    assert_eq!(aligned, 64);
    let (s1, e1) = advance_high_water(&mut hw, aligned + 16);
    assert_eq!((s1, e1, hw), (16, 80, 80));
    backing[s1 as usize..e1 as usize].fill(0);
    assert!(backing[0..16].iter().all(|&b| b == 0x11));
    assert!(backing[16..80].iter().all(|&b| b == 0));
    assert!(backing[80..].iter().all(|&b| b == 0xCC));

    // Recycled lease strictly below high_water returns an empty range (0 bytes zeroed).
    let (s2, e2) = advance_high_water(&mut hw, 48);
    assert_eq!((s2, e2, hw), (80, 80, 80));
    assert!(backing[0..16].iter().all(|&b| b == 0x11));

    // Partial overlap after reset zeroes strictly [80..128), preserving prior initialized bytes.
    let (s3, e3) = advance_high_water(&mut hw, 128);
    assert_eq!((s3, e3, hw), (80, 128, 128));
    backing[s3 as usize..e3 as usize].fill(0);
    assert!(backing[0..16].iter().all(|&b| b == 0x11));
    assert!(backing[16..128].iter().all(|&b| b == 0));
    assert!(backing[128..].iter().all(|&b| b == 0xCC));

    // Non-coherent reservation keeps zeroed ranges aligned to nonCoherentAtomSize (64 B).
    let (eff_align, reserved) =
        aligned_upload_reservation(12, 4, false, 64).expect("non-coherent reservation");
    let nc_aligned = align_up(128, eff_align).expect("nc align_up");
    assert_eq!((eff_align, reserved, nc_aligned), (64, 64, 128));
    let (s4, e4) = advance_high_water(&mut hw, nc_aligned + reserved);
    assert_eq!((s4, e4, hw), (128, 192, 192));
    assert_eq!(s4 % 64, 0);
    assert_eq!(e4 % 64, 0);
}

#[test]
fn take_idle_for_trim_retires_grown_slabs_and_preserves_high_water() {
    let ring = UploadRing::new();
    let base_a = push_sized_slab(&ring, BASE_SLAB_BYTES, false, 128, 4096, 0, 0);
    let base_b = push_sized_slab(&ring, BASE_SLAB_BYTES, false, 64, 2048, 0, 0);
    let grown_512 = push_sized_slab(&ring, 512 * 1024, false, 64, 300 * 1024, 0, 0);
    let grown_1m = push_sized_slab(&ring, 1024 * 1024, false, 64, 600 * 1024, 0, 0);
    let grown_2m = push_sized_slab(&ring, MAX_SLAB_BYTES, false, 64, 1024 * 1024, 0, 0);
    let over = push_sized_slab(&ring, MAX_SLAB_BYTES + 256, true, 64, MAX_SLAB_BYTES + 256, 0, 0);
    let base_weaks = [Arc::downgrade(&base_a), Arc::downgrade(&base_b)];
    let grown_weaks = [
        Arc::downgrade(&grown_512),
        Arc::downgrade(&grown_1m),
        Arc::downgrade(&grown_2m),
        Arc::downgrade(&over),
    ];
    drop((base_a, base_b, grown_512, grown_1m, grown_2m, over));

    // Soft trim (retain = 1) drops all grown/oversized idle slabs and keeps 1 x 256 KiB slab.
    let (dead, out) = ring.take_idle_for_trim(1);
    assert_eq!(dead.len(), 5);
    assert_eq!(out, UploadTrimOutcome { contended: false, has_pinned: false });
    assert_eq!(ring.live_slab_count(), 1);
    drop(dead);
    assert!(grown_weaks.iter().all(|w| w.upgrade().is_none()));
    let survivors: Vec<_> = base_weaks.iter().filter_map(Weak::upgrade).collect();
    assert_eq!(survivors.len(), 1);
    let survivor = &survivors[0];
    assert_eq!(survivor.size, BASE_SLAB_BYTES);
    let meta = lock_unpoison(&survivor.meta);
    assert_eq!(meta.cursor, 0);
    assert!(meta.high_water >= 2048, "high_water must stay monotonic across cursor reset");
    drop(meta);
    drop(survivors);

    // Full rest (retain = 0) drops the final 256 KiB slab.
    let (dead_rest, out_rest) = ring.take_idle_for_trim(0);
    assert_eq!((dead_rest.len(), out_rest, ring.live_slab_count()), (1, UploadTrimOutcome::default(), 0));
    drop(dead_rest);

    // Soft trim when only grown slabs are idle drops all of them.
    drop((
        push_sized_slab(&ring, 512 * 1024, false, 64, 64, 0, 0),
        push_sized_slab(&ring, MAX_SLAB_BYTES, false, 64, 64, 0, 0),
    ));
    let (dead_grown, out_grown) = ring.take_idle_for_trim(1);
    assert_eq!((dead_grown.len(), out_grown, ring.live_slab_count()), (2, UploadTrimOutcome::default(), 0));
    drop(dead_grown);

    // Pinned, leased, or externally referenced grown slabs are never dropped.
    let pinned = push_sized_slab(&ring, 1024 * 1024, false, 64, 64, 0, 1);
    let leased = push_sized_slab(&ring, 512 * 1024, false, 64, 64, 1, 0);
    let external = push_sized_slab(&ring, MAX_SLAB_BYTES, false, 64, 64, 0, 0);
    let idle_grown = push_sized_slab(&ring, 512 * 1024, false, 64, 64, 0, 0);
    drop((pinned, leased, idle_grown));
    let (dead_busy, out_busy) = ring.take_idle_for_trim(1);
    assert_eq!(dead_busy.len(), 1);
    assert_eq!(dead_busy[0].size, 512 * 1024);
    assert_eq!(out_busy, UploadTrimOutcome { contended: false, has_pinned: true });
    assert_eq!(ring.live_slab_count(), 3);
    drop(external);
}

#[test]
fn push_test_slab_uses_base_size_and_initializes_high_water() {
    let ring = UploadRing::new();
    let base = ring.push_test_slab(false, 0, 0);
    let over = ring.push_test_slab(true, 0, 0);
    assert_eq!((base.size, base.oversized), (BASE_SLAB_BYTES, false));
    assert_eq!((over.size, over.oversized), (MAX_SLAB_BYTES + 256, true));
    assert_eq!(lock_unpoison(&base.meta).high_water, 64);
    assert_eq!(lock_unpoison(&over.meta).high_water, 64);
}
