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

#[test]
fn bounded_pool_trim_drains_idle_entries_and_preserves_cap() {
    let mut pool = BoundedPool::new(2);
    assert_eq!(pool.push(10), None);
    assert_eq!(pool.push(20), None);
    assert_eq!(pool.trim(), vec![10, 20]);
    assert!(pool.is_empty());
    assert_eq!(pool.len(), 0);
    assert_eq!(pool.pop(), None);
    assert_eq!(pool.trim(), Vec::<i32>::new());

    assert_eq!(pool.push(30), None);
    assert_eq!(pool.push(40), None);
    assert_eq!(pool.push(50), Some(50));
}

#[test]
fn command_pool_scratch_reuses_caps_trims_and_rejects_after_loss() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::pool::{ALLOCATOR_POOL_CAP, CommandPool};

    let removed = Arc::new(AtomicBool::new(false));
    let pool = CommandPool::new(0, Arc::clone(&removed));
    assert_eq!(pool.scratch_pool_len(), 0);

    let mut scratch = pool.acquire_scratch();
    assert!(scratch.is_empty());
    scratch.retained.buffers.reserve(32);
    pool.release_scratch(scratch);
    assert_eq!(pool.scratch_pool_len(), 1);

    let reused = pool.acquire_scratch();
    assert!(reused.is_empty());
    assert!(reused.retained.buffers.capacity() >= 32);
    assert_eq!(pool.scratch_pool_len(), 0);
    pool.release_scratch(reused);

    let extra: Vec<_> = (0..(ALLOCATOR_POOL_CAP + 4))
        .map(|_| pool.acquire_scratch())
        .collect();
    for s in extra {
        pool.release_scratch(s);
    }
    assert_eq!(pool.scratch_pool_len(), ALLOCATOR_POOL_CAP);

    pool.trim();
    assert_eq!(pool.scratch_pool_len(), 0);

    pool.release_scratch(pool.acquire_scratch());
    assert_eq!(pool.scratch_pool_len(), 1);
    removed.store(true, Ordering::Release);
    let after_loss = pool.acquire_scratch();
    assert!(after_loss.is_empty());
    assert_eq!(pool.scratch_pool_len(), 0);
    pool.release_scratch(after_loss);
    assert_eq!(pool.scratch_pool_len(), 0);
}

/// Serializes WARP pool tests because `rune_core::rest_hooks` global trim/rest hooks drain every
/// live DX12 device's idle command pool across the process.
#[cfg(not(feature = "test-gpu-noop"))]
static WARP_POOL_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(not(feature = "test-gpu-noop"))]
pub(super) fn lock_warp_pool_tests() -> std::sync::MutexGuard<'static, ()> {
    WARP_POOL_TEST_LOCK
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

#[cfg(not(feature = "test-gpu-noop"))]
pub(super) fn open_warp_device() -> (
    crate::dx12::Dx12Instance,
    crate::dx12::Dx12Device,
    crate::dx12::Dx12Queue,
) {
    use crate::dx12::Dx12Instance;
    use crate::types::{DeviceDescriptor, InstanceFlags, RequestAdapterOptions};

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
    (instance, device, queue)
}

#[cfg(not(feature = "test-gpu-noop"))]
#[test]
fn in_flight_entries_before_fence_completion_are_never_recycled_or_dropped_by_trim() {
    use crate::types::{BufferDescriptor, BufferUsages, CommandEncoderDescriptor};

    let _test_guard = lock_warp_pool_tests();
    let (_instance, device, queue) = open_warp_device();
    let src = device
        .create_buffer(&BufferDescriptor {
            label: Some("in_flight_src"),
            size: 64,
            usage: BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
        .expect("create src");
    let dst = device
        .create_buffer(&BufferDescriptor {
            label: Some("in_flight_dst"),
            size: 64,
            usage: BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
        .expect("create dst");

    // Hold one recorded command buffer to pin as in-flight, and park one idle pair in the pool.
    let mut pending_enc = device
        .create_command_encoder(&CommandEncoderDescriptor::default())
        .expect("create pending encoder");
    pending_enc
        .copy_buffer_to_buffer(&src, 0, &dst, 0, 64)
        .expect("record pending copy");
    let pending_cb = pending_enc.finish().expect("finish pending");
    assert!(pending_cb.list.is_some() && pending_cb.allocator.is_some());

    {
        let mut idle_enc = device
            .create_command_encoder(&CommandEncoderDescriptor::default())
            .expect("create idle encoder");
        idle_enc
            .copy_buffer_to_buffer(&src, 0, &dst, 0, 64)
            .expect("record idle copy");
    }
    assert_eq!(queue.sync.cmd_pool.pool_lens(), (1, 1));
    assert_eq!(queue.sync.cmd_pool.scratch_pool_len(), 1);

    let pending_serial = queue.sync.fence.last_submitted() + 100;
    queue
        .sync
        .in_flight
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push_back(super::InFlightSubmission {
            serial: pending_serial,
            buffers: std::iter::once(pending_cb).collect(),
        });

    // Reaping before `pending_serial` must not retire or recycle the in-flight entry.
    queue.sync.reap_completed(pending_serial - 1).run();
    queue.sync.try_reap_idle_buffers();
    assert_eq!(
        queue
            .sync
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len(),
        1
    );
    assert_eq!(queue.sync.cmd_pool.pool_lens(), (1, 1));

    // Firing thread trim hooks (`trim_unused` / `memory_warning` path) drops idle pooled entries
    // without touching the in-flight entry.
    rune_core::rest_hooks::run_thread_trim_hooks();
    assert_eq!(queue.sync.cmd_pool.pool_lens(), (0, 0));
    assert_eq!(queue.sync.cmd_pool.scratch_pool_len(), 0);
    assert_eq!(
        queue
            .sync
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len(),
        1
    );

    // Acquiring from the empty pool must allocate fresh handles rather than recycling in-flight.
    let (alloc_before, list_before, _) = queue.sync.cmd_pool.test_counters();
    let (fresh_alloc, fresh_trim, fresh_list) = queue
        .sync
        .acquire_command_pair("CreateCommandAllocator", "CreateCommandList")
        .expect("acquire fresh pair");
    let (alloc_after, list_after, _) = queue.sync.cmd_pool.test_counters();
    assert_eq!(alloc_after, alloc_before + 1);
    assert_eq!(list_after, list_before + 1);
    assert_eq!(
        queue
            .sync
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .len(),
        1
    );
    queue
        .sync
        .release_abandoned_open(fresh_list, fresh_alloc, fresh_trim);
    device.trim_unused();
    assert_eq!(queue.sync.cmd_pool.pool_lens(), (0, 0));

    // Once the fence reaches `pending_serial`, the entry retires into the pool cleanly.
    queue.sync.reap_completed(pending_serial).run();
    assert!(
        queue
            .sync
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
    );
    assert_eq!(queue.sync.cmd_pool.pool_lens(), (1, 1));
    assert_eq!(queue.sync.cmd_pool.scratch_pool_len(), 1);
    rune_core::rest_hooks::run_thread_rest_hooks();
    assert_eq!(queue.sync.cmd_pool.pool_lens(), (0, 0));
    assert_eq!(queue.sync.cmd_pool.scratch_pool_len(), 0);
}

#[cfg(not(feature = "test-gpu-noop"))]
#[test]
fn device_loss_clears_pool_and_rejects_reuse() {
    use std::sync::atomic::Ordering;

    let _test_guard = lock_warp_pool_tests();
    let (_instance, device, queue) = open_warp_device();

    // Populate one idle pair and verify loss callback cleanup clears it.
    let (a1, t1, l1) = queue
        .sync
        .acquire_command_pair("CreateCommandAllocator", "CreateCommandList")
        .expect("acquire pair 1");
    queue.sync.release_abandoned_open(l1, a1, t1);
    assert_eq!(queue.sync.cmd_pool.pool_lens(), (1, 1));
    queue.sync.fail_and_run_pending_maps_on_loss();
    assert_eq!(queue.sync.cmd_pool.pool_lens(), (0, 0));

    // Re-populate one idle pair and keep a second pair checked out when device loss strikes.
    let (a2, t2, l2) = queue
        .sync
        .acquire_command_pair("CreateCommandAllocator", "CreateCommandList")
        .expect("acquire pair 2");
    let (held_alloc, held_trim, held_list) = queue
        .sync
        .acquire_command_pair("CreateCommandAllocator", "CreateCommandList")
        .expect("acquire held pair");
    queue.sync.release_abandoned_open(l2, a2, t2);
    assert_eq!(queue.sync.cmd_pool.pool_lens(), (1, 1));

    queue.sync.removed.store(true, Ordering::Release);

    // Every acquire entry point rejects reuse with DeviceLost and drains previously pooled items.
    let alloc_err = queue
        .sync
        .acquire_allocator(device.vendor_id)
        .err()
        .expect("acquire_allocator must reject lost device");
    assert!(
        alloc_err.is_device_lost(),
        "expected DeviceLost, got {alloc_err:?}"
    );
    assert_eq!(queue.sync.cmd_pool.pool_lens(), (0, 0));

    let list_err = queue
        .sync
        .acquire_command_list(&held_alloc)
        .err()
        .expect("acquire_command_list must reject lost device");
    assert!(
        list_err.is_device_lost(),
        "expected DeviceLost, got {list_err:?}"
    );

    let pair_err = queue
        .sync
        .acquire_command_pair("CreateCommandAllocator", "CreateCommandList")
        .err()
        .expect("acquire_command_pair must reject lost device");
    assert!(
        pair_err.is_device_lost(),
        "expected DeviceLost, got {pair_err:?}"
    );

    // Returning checked-out handles after device loss drops them instead of repopulating the pool.
    queue
        .sync
        .release_abandoned_open(held_list, held_alloc, held_trim);
    assert_eq!(queue.sync.cmd_pool.pool_lens(), (0, 0));
    device.destroy();
    assert_eq!(queue.sync.cmd_pool.pool_lens(), (0, 0));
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

    let _test_guard = lock_warp_pool_tests();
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

#[cfg(not(feature = "test-gpu-noop"))]
#[test]
fn cross_thread_handover_trim_and_rest_hooks_drain_idle_entries_and_prune_dead_weak() {
    let _test_guard = lock_warp_pool_tests();
    super::pool::trim_all_pools();

    // Create the device on a temporary worker thread (matching Windows GPU handover) and let the
    // worker exit after moving `(device, queue)` back to this thread.
    let (device, queue) = std::thread::spawn(|| {
        let (_instance, device, queue) = open_warp_device();
        let (a, t, l) = queue
            .sync
            .acquire_command_pair("CreateCommandAllocator", "CreateCommandList")
            .expect("acquire pair on worker");
        queue.sync.release_abandoned_open(l, a, t);
        assert_eq!(queue.sync.cmd_pool.pool_lens(), (1, 1));
        (device, queue)
    })
    .join()
    .expect("worker thread creating WARP device panicked");

    // Firing trim hooks on a fresh thread that never created a DX12 device must still drain it.
    std::thread::spawn(rune_core::rest_hooks::run_thread_trim_hooks)
        .join()
        .expect("trim thread panicked");
    assert_eq!(queue.sync.cmd_pool.pool_lens(), (0, 0));

    // Re-populate and verify rest hooks (give_back / memory_warning) also drain cross-thread.
    let (a2, t2, l2) = queue
        .sync
        .acquire_command_pair("CreateCommandAllocator", "CreateCommandList")
        .expect("acquire pair on main thread");
    queue.sync.release_abandoned_open(l2, a2, t2);
    assert_eq!(queue.sync.cmd_pool.pool_lens(), (1, 1));
    std::thread::spawn(rune_core::rest_hooks::run_thread_rest_hooks)
        .join()
        .expect("rest thread panicked");
    assert_eq!(queue.sync.cmd_pool.pool_lens(), (0, 0));
    let weak = std::sync::Arc::downgrade(&queue.sync);
    assert!(super::pool::is_pool_registered(&weak));

    // Dropping the device and triggering trim prunes the dead `Weak` entry without leaking.
    drop(queue);
    drop(device);
    super::pool::trim_all_pools();
    assert!(!super::pool::is_pool_registered(&weak));
}

#[cfg(not(feature = "test-gpu-noop"))]
#[test]
fn reset_device_loss_sets_removed_flag_and_fails_fast() {
    use crate::win_com::HResult;
    use std::sync::atomic::Ordering;

    let _test_guard = lock_warp_pool_tests();
    for hr in [0x887A_0005u32, 0x887A_0007u32] {
        let (_instance, _device, queue) = open_warp_device();
        let (a, t, l) = queue
            .sync
            .acquire_command_pair("CreateCommandAllocator", "CreateCommandList")
            .expect("acquire pair");
        queue.sync.release_abandoned_open(l, a, t);
        assert_eq!(queue.sync.cmd_pool.pool_lens(), (1, 1));

        // Non-device-loss HRESULT leaves `removed` false and preserves idle pooled handles.
        let non_loss = queue
            .sync
            .cmd_pool
            .note_win_error("Reset", &HResult(0x8000_4005u32 as i32));
        assert!(!non_loss.is_device_lost());
        assert!(!queue.sync.removed.load(Ordering::Acquire));
        assert_eq!(queue.sync.cmd_pool.pool_lens(), (1, 1));

        // DXGI_ERROR_DEVICE_REMOVED / DXGI_ERROR_DEVICE_RESET latch `removed` and drain the pool.
        let loss = queue
            .sync
            .cmd_pool
            .note_win_error("Reset", &HResult(hr as i32));
        assert!(loss.is_device_lost());
        assert!(queue.sync.removed.load(Ordering::Acquire));
        assert_eq!(queue.sync.cmd_pool.pool_lens(), (0, 0));

        // Subsequent acquisition fails fast with DeviceLost without creating fresh handles.
        let counters_before = queue.sync.cmd_pool.test_counters();
        let err = queue
            .sync
            .acquire_command_pair("CreateCommandAllocator", "CreateCommandList")
            .err()
            .expect("post-loss acquire must fail fast");
        assert!(err.is_device_lost());
        assert_eq!(queue.sync.cmd_pool.test_counters(), counters_before);
    }
}

#[cfg(not(feature = "test-gpu-noop"))]
#[test]
fn trim_unused_and_global_hooks_trim_recycled_upload_slabs() {
    let _test_guard = lock_warp_pool_tests();
    let (_instance, device, _queue) = open_warp_device();
    let ring = &device.sync.upload_ring;
    let raw = &device.raw;

    for serial in 1..=3u64 {
        drop(ring.alloc_upload_slice(raw, 64, 16).expect("alloc upload slab"));
        ring.seal_active_serial(serial);
    }
    ring.retire_up_to(2);
    let st = ring.stats();
    assert_eq!((st.in_flight_slabs, st.recycled_slabs), (1, 2));

    device.trim_unused();
    let st = ring.stats();
    assert_eq!((st.in_flight_slabs, st.recycled_slabs), (1, 1));

    ring.retire_up_to(3);
    assert_eq!(ring.stats().recycled_slabs, 2);

    super::pool::trim_all_pools();
    assert_eq!(ring.stats().recycled_slabs, 1);
}
