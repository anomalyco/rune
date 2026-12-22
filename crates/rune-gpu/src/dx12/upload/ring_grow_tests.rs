//! Geometric slab growth, best-fit reuse, and trim-to-base-slab tests for DX12 [`UploadRing`].

use super::{
    BASE_SLAB_BYTES, MAX_RECYCLED_SLABS, MAX_SLAB_BYTES, TRIM_RETAIN_SLABS, UPLOAD_SLAB_SIZE,
    UploadRing, slab_capacity_for,
};
use crate::dx12::Dx12Instance;
use crate::types::{DeviceDescriptor, InstanceFlags, RequestAdapterOptions};

fn slab_sizes(ring: &UploadRing) -> (Vec<u64>, Vec<u64>, Vec<u64>) {
    let g = ring.inner.lock().unwrap_or_else(|e| e.into_inner());
    let active = g.active.iter().map(|s| s.inner.size).collect();
    let in_flight = g.in_flight.iter().map(|s| s.inner.size).collect();
    let recycled = g.recycled.iter().map(|s| s.inner.size).collect();
    (active, in_flight, recycled)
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
fn upload_ring_grows_on_spill_reuses_smallest_fit_and_trims_grown_slabs() {
    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    let (device, _queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_upload_ring_grow"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");
    let raw = &device.raw;
    let ring = UploadRing::new();

    // Same-frame spills step 256 KiB -> 512 KiB -> 1 MiB -> 2 MiB and cap at 2 MiB.
    drop(ring.alloc_upload_slice(raw, 64, 16).expect("base 256 KiB"));
    assert_eq!(slab_sizes(&ring).0, vec![BASE_SLAB_BYTES]);
    drop(ring.alloc_upload_slice(raw, BASE_SLAB_BYTES, 16).expect("spill 512 KiB"));
    assert_eq!(slab_sizes(&ring).0, vec![BASE_SLAB_BYTES, 512 * 1024]);
    drop(ring.alloc_upload_slice(raw, 512 * 1024, 16).expect("spill 1 MiB"));
    assert_eq!(slab_sizes(&ring).0, vec![BASE_SLAB_BYTES, 512 * 1024, 1024 * 1024]);
    drop(ring.alloc_upload_slice(raw, 1024 * 1024, 16).expect("spill 2 MiB"));
    assert_eq!(slab_sizes(&ring).0, vec![BASE_SLAB_BYTES, 512 * 1024, 1024 * 1024, MAX_SLAB_BYTES]);
    let second_half = ring.alloc_upload_slice(raw, 1024 * 1024, 16).expect("pack 2 MiB tail");
    assert_eq!(second_half.upload_ref.offset, 1024 * 1024);
    drop(second_half);
    drop(ring.alloc_upload_slice(raw, 64, 16).expect("pack 1 MiB tail"));
    drop(ring.alloc_upload_slice(raw, 1024 * 1024, 16).expect("cap at 2 MiB"));
    assert_eq!(
        slab_sizes(&ring).0,
        vec![BASE_SLAB_BYTES, 512 * 1024, 1024 * 1024, MAX_SLAB_BYTES, MAX_SLAB_BYTES]
    );

    // Retiring keeps at most MAX_RECYCLED_SLABS; trim() retires grown slabs and keeps 1 x 256 KiB.
    ring.seal_active_serial(1);
    ring.retire_up_to(1);
    assert_eq!(slab_sizes(&ring), (vec![], vec![], vec![BASE_SLAB_BYTES, 512 * 1024]));
    assert_eq!(ring.stats().recycled_slabs, MAX_RECYCLED_SLABS);

    // Best-fit reuse picks the 256 KiB slab for small uploads and 512 KiB for 300 KiB uploads.
    let maps_before = ring.stats().total_map_calls;
    let small = ring.alloc_upload_slice(raw, 128, 16).expect("reuse 256 KiB");
    assert_eq!(slab_sizes(&ring).0, vec![BASE_SLAB_BYTES]);
    assert_eq!(slab_sizes(&ring).2, vec![512 * 1024]);
    let medium = ring.alloc_upload_slice(raw, 300 * 1024, 16).expect("reuse 512 KiB");
    assert_eq!(slab_sizes(&ring).0, vec![BASE_SLAB_BYTES, 512 * 1024]);
    assert_eq!(slab_sizes(&ring).2, vec![]);
    assert_eq!(ring.stats().total_map_calls, maps_before);
    drop((small, medium));
    ring.seal_active_serial(2);
    ring.retire_up_to(2);

    ring.trim();
    assert_eq!(slab_sizes(&ring).2, vec![BASE_SLAB_BYTES]);
    assert_eq!(ring.stats().recycled_slabs, TRIM_RETAIN_SLABS);

    // Full rest drops the final 256 KiB warm slab.
    ring.trim_to(0);
    assert_eq!(slab_sizes(&ring), (vec![], vec![], vec![]));

    // Separate sealed 64 B frames do not double from in-flight slabs.
    for serial in 3..=4u64 {
        drop(ring.alloc_upload_slice(raw, 64, 16).expect("steady 256 KiB"));
        ring.seal_active_serial(serial);
    }
    assert_eq!(slab_sizes(&ring).1, vec![BASE_SLAB_BYTES, BASE_SLAB_BYTES]);
    ring.retire_up_to(4);
    ring.trim_to(0);

    // When recycled holds only grown slabs, retiring a base slab replaces one so trim() keeps it.
    drop(ring.alloc_upload_slice(raw, 1024 * 1024, 16).expect("grown 1 MiB"));
    drop(ring.alloc_upload_slice(raw, 1024 * 1024, 16).expect("grown 2 MiB"));
    ring.seal_active_serial(5);
    drop(ring.alloc_upload_slice(raw, 64, 16).expect("fresh base 256 KiB"));
    ring.seal_active_serial(6);
    ring.retire_up_to(5);
    assert_eq!(slab_sizes(&ring).2, vec![1024 * 1024, MAX_SLAB_BYTES]);
    ring.retire_up_to(6);
    assert_eq!(slab_sizes(&ring).2, vec![BASE_SLAB_BYTES, MAX_SLAB_BYTES]);
    ring.trim();
    assert_eq!(slab_sizes(&ring).2, vec![BASE_SLAB_BYTES]);
    ring.trim_to(0);

    // Trim drops all recycled slabs when every recycled slab is grown (> BASE_SLAB_BYTES).
    drop(ring.alloc_upload_slice(raw, 1024 * 1024, 16).expect("only grown 1 MiB"));
    ring.seal_active_serial(7);
    ring.retire_up_to(7);
    assert_eq!(slab_sizes(&ring).2, vec![1024 * 1024]);
    ring.trim();
    assert_eq!(slab_sizes(&ring).2, vec![]);

    // Oversized transient slices do not poison prev_cap or enter recycled.
    let big_len = UPLOAD_SLAB_SIZE / 2 + 4;
    let big = ring.alloc_upload_slice(raw, big_len, 16).expect("transient oversized");
    let tiny = ring.alloc_upload_slice(raw, 64, 16).expect("base beside transient");
    assert_eq!(slab_sizes(&ring).0, vec![big_len, BASE_SLAB_BYTES]);
    drop((big, tiny));
    ring.seal_active_serial(8);
    ring.retire_up_to(8);
    assert_eq!(slab_sizes(&ring).2, vec![BASE_SLAB_BYTES]);
}
