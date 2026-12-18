//! Unit and WARP integration tests for [`super::pool::CommandPool`] and [`super::pool::BoundedPool`].

use super::pool::BoundedPool;

#[test]
fn bounded_pool_is_lifo_and_returns_overflow_at_cap() {
    let mut pool = BoundedPool::new(2);
    assert!(pool.is_empty());
    assert_eq!(pool.pop(), None);
    assert_eq!(pool.push(10), None);
    assert_eq!(pool.push(20), None);
    assert_eq!(pool.push(30), Some(30));
    assert_eq!(pool.len(), 2);
    assert_eq!(pool.pop(), Some(20));
    assert_eq!(pool.pop(), Some(10));
    assert_eq!(pool.pop(), None);
    assert!(pool.is_empty());
}

#[cfg(not(feature = "test-gpu-noop"))]
#[test]
fn command_pool_reuses_allocators_and_lists_across_uploads_preambles_and_encoders() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use crate::dx12::Dx12Instance;
    use crate::types::{
        BufferDescriptor, BufferUsages, CommandEncoderDescriptor, DeviceDescriptor, InstanceFlags,
        MapMode, PollType, RequestAdapterOptions,
    };

    let instance = Dx12Instance::new(InstanceFlags::empty()).expect("create Dx12Instance");
    let adapter = instance
        .request_adapter(&RequestAdapterOptions {
            force_fallback_adapter: true,
            ..Default::default()
        })
        .expect("select WARP adapter");
    let (device, queue) = adapter
        .request_device(&DeviceDescriptor {
            label: Some("dx12_pool_test"),
            ..Default::default()
        })
        .expect("create WARP D3D12 device");

    let src = device
        .create_buffer(&BufferDescriptor {
            label: Some("pool_src"),
            size: 64,
            usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
        .expect("create src");
    let dst = device
        .create_buffer(&BufferDescriptor {
            label: Some("pool_dst"),
            size: 64,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("create dst");

    let run_frame = |byte: u8| {
        queue
            .write_buffer(&src, 0, &[byte; 64])
            .expect("write_buffer");
        let mut enc = device
            .create_command_encoder(&CommandEncoderDescriptor::default())
            .expect("create encoder");
        enc.copy_buffer_to_buffer(&src, 0, &dst, 0, 64)
            .expect("copy");
        queue
            .submit([enc.finish().expect("finish")])
            .expect("submit");
        device.poll(PollType::wait_indefinitely()).expect("poll");
    };

    // Warm up upload, state-transition preamble, and user encoder pools.
    run_frame(0x11);
    run_frame(0x22);
    let (alloc_warm, list_warm, reset_warm) = queue.sync.cmd_pool.test_counters();
    let (alloc_len_warm, list_len_warm) = queue.sync.cmd_pool.pool_lens();
    assert!(alloc_len_warm >= 2 && list_len_warm >= 2);

    // Steady-state frames reuse both allocators and command lists with zero new creations
    // (staying below `COOLDOWN_RESETS` so WARP's spike-cooldown trim does not recreate).
    for i in 0..8u8 {
        run_frame(0x30 + i);
    }
    let (alloc_after, list_after, reset_after) = queue.sync.cmd_pool.test_counters();
    assert_eq!(
        alloc_after, alloc_warm,
        "steady-state frames must reuse allocators"
    );
    assert_eq!(
        list_after, list_warm,
        "steady-state frames must reuse command lists"
    );
    assert!(
        reset_after >= reset_warm + 16,
        "expected pooled command list resets"
    );

    // Dropping an abandoned open encoder closes and returns both handles to the pool.
    {
        let mut abandoned = device
            .create_command_encoder(&CommandEncoderDescriptor::default())
            .expect("abandoned encoder");
        abandoned
            .copy_buffer_to_buffer(&src, 0, &dst, 0, 64)
            .expect("record abandoned");
    }
    run_frame(0x5A);
    let (alloc_final, list_final, _) = queue.sync.cmd_pool.test_counters();
    assert_eq!(
        alloc_final, alloc_warm,
        "abandoned encoder allocator must return to pool"
    );
    assert_eq!(
        list_final, list_warm,
        "abandoned encoder command list must return to pool"
    );

    // Verify reused command list executed the final copy accurately.
    let done = Arc::new(AtomicBool::new(false));
    let done_cb = Arc::clone(&done);
    dst.map_async(MapMode::Read, 0..64, move |res| {
        assert!(res.is_ok(), "readback map_async failed");
        done_cb.store(true, Ordering::Release);
    });
    device
        .poll(PollType::wait_indefinitely())
        .expect("poll readback");
    assert!(done.load(Ordering::Acquire));
    let bytes = dst.get_mapped_range(0..64).expect("mapped range").to_vec();
    dst.unmap().expect("unmap");
    assert_eq!(bytes, vec![0x5Au8; 64]);
}
