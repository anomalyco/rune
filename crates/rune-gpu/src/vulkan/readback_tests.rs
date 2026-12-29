use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use core::time::Duration;
use std::sync::{Arc, Mutex};

use crate::types::{
    BufferAsyncError, BufferDescriptor, BufferUsages, DeviceDescriptor, InstanceFlags, MapMode,
    PollType, PowerPreference,
};
use crate::vulkan::device::VulkanDevice;
use crate::vulkan::sync::{RetainedObject, SubmitSignal, VulkanQueue};
use crate::vulkan::{VulkanError, VulkanInstance, lock_unpoison, vk_ffi as vk};

use super::upload_ring::{UPLOAD_SLAB_SIZE, validate_upload_slice_request};
use super::{BufferMapState, VulkanBuffer};

fn open_test_device() -> Option<(VulkanDevice, VulkanQueue)> {
    let inst = VulkanInstance::new(InstanceFlags::empty()).ok()?;
    let adapter = inst.request_adapter(PowerPreference::None, None).ok()??;
    adapter.open(&DeviceDescriptor::default()).ok()
}

fn create_readback_buffer(device: &VulkanDevice, label: &'static str, size: u64) -> VulkanBuffer {
    device
        .create_buffer(&BufferDescriptor {
            label: Some(label),
            size,
            usage: BufferUsages::COPY_DST | BufferUsages::MAP_READ,
            mapped_at_creation: false,
        })
        .expect("create readback buffer")
}

fn read_all_bytes(buf: &VulkanBuffer) -> Vec<u8> {
    let size = buf.size();
    buf.map_sync(MapMode::Read, 0..size, Some(Duration::from_secs(5)))
        .expect("map_sync readback");
    let out = buf.get_mapped_range(0..size).expect("get_mapped_range").to_vec();
    buf.unmap().expect("unmap readback");
    out
}

fn wait_serial(device: &VulkanDevice, serial: u64) {
    device
        .poll(PollType::Wait {
            submission_index: Some(serial),
            timeout: Some(Duration::from_secs(5)),
        })
        .expect("poll wait serial");
}

#[test]
fn unsubmitted_standard_upload_is_never_overwritten_across_intervening_submits_and_polls() {
    let Some((device, queue)) = open_test_device() else { return };
    const LEN: usize = 64;
    let payload_a = vec![0xA5u8; LEN];
    let payload_b = vec![0x3Cu8; LEN];
    let payload_c = vec![0x7Eu8; LEN];
    let payload_d = vec![0x11u8; LEN];

    let dst_a = create_readback_buffer(&device, "dst_a", LEN as u64);
    let dst_b = create_readback_buffer(&device, "dst_b", LEN as u64);

    // Stage upload A, drop its write guard and `UploadRef`, and keep only the unsubmitted CB.
    let (uref_a, mut slice_a) = queue.alloc_upload_slice(LEN as u64, 16).expect("alloc A");
    let slab_a_id = uref_a.slab_id;
    let off_a = uref_a.offset;
    slice_a.copy_from_slice(&payload_a);
    slice_a.flush().expect("flush A");

    let mut enc_a = device.create_command_encoder().expect("enc A");
    enc_a.copy_upload_to_buffer(&uref_a, &dst_a, 0, LEN as u64).expect("copy A");
    let cb_a = enc_a.finish().expect("finish A");
    drop(uref_a);

    // Unrelated empty submit must not seal or steal A's slab.
    assert!(device.shared.upload_ring.seal_pending_pins(&[]).is_empty());
    let empty_cb = device.create_command_encoder().expect("empty enc").finish().expect("empty cb");
    let s1 = queue.submit(vec![empty_cb]).expect("submit empty");
    wait_serial(&device, s1);

    // Intervening submit B sharing slab A must allocate after A and must not reset A on unpin.
    let (uref_b, mut slice_b) = queue.alloc_upload_slice(LEN as u64, 16).expect("alloc B");
    assert_eq!(uref_b.slab_id, slab_a_id);
    assert!(
        uref_b.offset >= off_a + LEN as u64,
        "empty submit must not reset cursor over unsubmitted upload A",
    );
    slice_b.copy_from_slice(&payload_b);
    slice_b.flush().expect("flush B");
    let mut enc_b = device.create_command_encoder().expect("enc B");
    enc_b.copy_upload_to_buffer(&uref_b, &dst_b, 0, LEN as u64).expect("copy B");
    drop(uref_b);
    let s2 = queue.submit(vec![enc_b.finish().expect("finish B")]).expect("submit B");
    wait_serial(&device, s2);

    // Subsequent allocation C after B's completion/unpin must still stay disjoint from A.
    let (uref_c, mut slice_c) = queue.alloc_upload_slice(LEN as u64, 16).expect("alloc C");
    assert_eq!(uref_c.slab_id, slab_a_id);
    assert!(
        uref_c.offset >= off_a + LEN as u64,
        "intervening unpin on shared slab must not reset cursor over unsubmitted upload A",
    );
    slice_c.copy_from_slice(&payload_c);
    slice_c.flush().expect("flush C");
    drop(uref_c);

    // Also exercise `queue.write_buffer` + completion while A remains unsubmitted.
    let s3 = queue.write_buffer(&dst_b, 0, &payload_d).expect("write_buffer D");
    wait_serial(&device, s3);

    // Finally submit delayed upload A and confirm its staging bytes were never overwritten.
    let s4 = queue.submit(vec![cb_a]).expect("submit A");
    wait_serial(&device, s4);
    assert_eq!(read_all_bytes(&dst_a), payload_a);
    assert_eq!(read_all_bytes(&dst_b), payload_d);

    // Once A completes and zero external owners remain, the standard slab resets to offset 0.
    let (uref_reuse, slice_reuse) = queue.alloc_upload_slice(LEN as u64, 16).expect("alloc reuse");
    assert_eq!(uref_reuse.slab_id, slab_a_id);
    assert_eq!(uref_reuse.offset, 0);
    drop(slice_reuse);
    drop(uref_reuse);
}

#[test]
fn unsubmitted_oversized_upload_survives_intervening_unpin_without_use_after_free_and_reclaims_on_abandon() {
    let Some((device, queue)) = open_test_device() else { return };
    let big_size = UPLOAD_SLAB_SIZE + 256;

    // Seed a standard slab at index 0 so the oversized slab sits past the first fitting slot.
    let (std_init, std_guard) = queue.alloc_upload_slice(64, 16).expect("alloc initial standard");
    let std_slab_id = std_init.slab_id;
    drop(std_guard);
    drop(std_init);
    assert_eq!(device.shared.upload_ring.live_slab_count(), 1);

    let (big_ref, mut big_guard) = queue.alloc_upload_slice(big_size, 16).expect("alloc oversized");
    big_guard[..8].copy_from_slice(&0xDEAD_BEEF_CAFE_BABEu64.to_le_bytes());
    big_guard.flush().expect("flush oversized");
    assert!(big_ref.slab.oversized);
    assert_eq!(device.shared.upload_ring.live_slab_count(), 2);

    let big_slab = Arc::clone(&big_ref.slab);
    let dst_big = create_readback_buffer(&device, "dst_big", 64);
    let dst_small = create_readback_buffer(&device, "dst_small", 64);
    let mut enc_big = device.create_command_encoder().expect("enc big");
    enc_big.copy_upload_to_buffer(&big_ref, &dst_big, 0, 64).expect("copy big");
    drop(big_ref);

    // Intervening standard upload submit + unpin must not destroy the unsubmitted oversized slab.
    let s1 = queue.write_buffer(&dst_small, 0, &[0x5Au8; 64]).expect("write_buffer small");
    wait_serial(&device, s1);

    // Even a sibling submit pin/unpin on the same oversized slab must keep it live while referenced.
    let pinned = device.shared.upload_ring.seal_pending_pins(&[Arc::clone(&big_slab), Arc::clone(&big_slab)]);
    assert_eq!(pinned.len(), 1, "seal_pending_pins must deduplicate repeated slabs");
    for pin in pinned {
        device.shared.upload_ring.unpin_slab(device.raw(), &device.shared.allocator, &pin);
    }
    assert_eq!(device.shared.upload_ring.live_slab_count(), 2);
    assert!(lock_unpoison(&big_slab.allocation).is_some());

    // Dropping the unsubmitted encoder without submitting allows the next alloc_slice to reap it,
    // even though the standard slab at index 0 already satisfies the small request.
    drop(enc_big);
    drop(big_slab);
    let (probe_ref, probe_guard) = queue.alloc_upload_slice(32, 16).expect("alloc probe");
    assert_eq!(probe_ref.slab_id, std_slab_id);
    assert_eq!(device.shared.upload_ring.live_slab_count(), 1);
    drop(probe_guard);
    drop(probe_ref);

    // A delayed oversized upload submitted after an intervening submit/unpin still copies intact
    // bytes without UAF, and is reclaimed once its submission completes.
    let (big2_ref, mut big2_guard) = queue.alloc_upload_slice(big_size, 16).expect("alloc oversized 2");
    let magic = [0x42u8; 64];
    big2_guard[..64].copy_from_slice(&magic);
    big2_guard.flush().expect("flush oversized 2");
    let mut enc_big2 = device.create_command_encoder().expect("enc big 2");
    enc_big2.copy_upload_to_buffer(&big2_ref, &dst_big, 0, 64).expect("copy big 2");
    drop(big2_ref);

    let s2 = queue.write_buffer(&dst_small, 0, &[0x99u8; 64]).expect("intervening write");
    wait_serial(&device, s2);
    let s3 = queue.submit(vec![enc_big2.finish().expect("finish big 2")]).expect("submit big 2");
    wait_serial(&device, s3);
    assert_eq!(read_all_bytes(&dst_big), magic);
    assert_eq!(device.shared.upload_ring.live_slab_count(), 1);
}

#[test]
fn map_sync_timeout_rolls_back_pending_state_so_buffer_remains_usable() {
    let Some((device, queue)) = open_test_device() else { return };
    let buf = create_readback_buffer(&device, "map_sync_timeout_buf", 64);

    // Commit a serial without signaling its timeline semaphore or fence so `Duration::ZERO` times out.
    let (timeline_sig, fence_raw) = {
        let _submit = lock_unpoison(&device.shared.submit_lock);
        let (serial, signal) = device
            .shared
            .sync
            .prepare_submit(&device.shared.raw)
            .expect("prepare_submit");
        let info = match &signal {
            SubmitSignal::Timeline { semaphore, value } => {
                assert_eq!(*value, serial);
                (Some((*semaphore, *value)), None)
            }
            SubmitSignal::Fence { slot, .. } => (None, Some(slot.raw)),
        };
        device.shared.sync.commit_submit(signal, Vec::new());
        info
    };

    let err1 = buf
        .map_sync(MapMode::Read, 0..64, Some(Duration::ZERO))
        .expect_err("map_sync must time out while serial is unsignaled");
    assert!(
        matches!(err1, VulkanError::Vulkan { op: "buffer.map_sync", code: vk::Result::TIMEOUT }),
        "expected TIMEOUT, got {err1:?}",
    );
    let gen_after_first = {
        let state = lock_unpoison(&buf.inner.map_state);
        assert!(!state.is_mapped_or_pending(), "expected Unmapped after timeout, got {state:?}");
        state.generation()
    };

    // A second attempt must also time out (not fail with "already mapped or pending map").
    let err2 = buf
        .map_sync(MapMode::Read, 0..64, Some(Duration::ZERO))
        .expect_err("second map_sync must also time out");
    assert!(
        matches!(err2, VulkanError::Vulkan { op: "buffer.map_sync", code: vk::Result::TIMEOUT }),
        "expected second TIMEOUT, got {err2:?}",
    );
    {
        let state = lock_unpoison(&buf.inner.map_state);
        assert!(matches!(*state, BufferMapState::Unmapped { .. }));
        assert_ne!(state.generation(), gen_after_first);
    }

    // Stale generation rollback must never clobber a newer pending mapping.
    let stale_gen = buf.begin_map(MapMode::Read, 0..64).expect("begin stale");
    buf.unmap().expect("unmap stale");
    let live_gen = buf.begin_map(MapMode::Read, 0..64).expect("begin live");
    buf.rollback_pending_map(stale_gen);
    assert!(matches!(
        *lock_unpoison(&buf.inner.map_state),
        BufferMapState::Pending { generation, .. } if generation == live_gen.0
    ));
    buf.unmap().expect("unmap live");

    // Signal the committed serial cleanly on `graphics_queue`.
    {
        let _q = lock_unpoison(&device.shared.queue_lock);
        if let Some((sem, val)) = timeline_sig {
            let sems = [sem];
            let vals = [val];
            let mut tl_info = vk::TimelineSemaphoreSubmitInfo {
                signal_semaphore_value_count: 1,
                p_signal_semaphore_values: vals.as_ptr(),
                ..Default::default()
            };
            let mut submit_info = vk::SubmitInfo {
                signal_semaphore_count: 1,
                p_signal_semaphores: sems.as_ptr(),
                ..Default::default()
            };
            // SAFETY: `submit_info` and `tl_info` stay live across `vkQueueSubmit`.
            unsafe { vk::push_next(&mut submit_info, &mut tl_info) };
            // SAFETY: serialized by `queue_lock`; `sem` is the device's live timeline semaphore.
            unsafe {
                device.shared.raw.queue_submit(
                    device.shared.graphics_queue,
                    &[submit_info],
                    vk::Fence::null(),
                )
            }
            .expect("signal timeline serial");
        } else if let Some(fence) = fence_raw {
            // SAFETY: serialized by `queue_lock`; empty submit signals `fence` on `graphics_queue`.
            unsafe { device.shared.raw.queue_submit(device.shared.graphics_queue, &[], fence) }
                .expect("signal fence serial");
        }
    }

    // Buffer remains accepted by submission (not `BufferMapped`) and maps/reads back cleanly.
    let expected = [0xC3u8; 64];
    let s = queue.write_buffer(&buf, 0, &expected).expect("write_buffer after timeout");
    wait_serial(&device, s);
    assert_eq!(read_all_bytes(&buf), expected);

    // Non-timeout wait error (`DeviceLost`) also rolls back `Pending` state.
    {
        let _submit = lock_unpoison(&device.shared.submit_lock);
        let (_, signal) = device
            .shared
            .sync
            .prepare_submit(&device.shared.raw)
            .expect("prepare_submit lost");
        device.shared.sync.commit_submit(signal, Vec::new());
    }
    device.shared.mark_hardware_lost_locked();
    let err_lost = buf
        .map_sync(MapMode::Read, 0..64, Some(Duration::ZERO))
        .expect_err("map_sync must fail on lost device");
    assert!(matches!(err_lost, VulkanError::DeviceLost));
    assert!(!lock_unpoison(&buf.inner.map_state).is_mapped_or_pending());
}

#[test]
fn validate_upload_slice_request_rejects_zero_oversized_and_overflowing_align() {
    assert!(matches!(
        validate_upload_slice_request(0, 4),
        Err(VulkanError::InvalidArgument("upload slice size must be > 0"))
    ));
    assert!(matches!(
        validate_upload_slice_request(64, (1u64 << 63) + 1),
        Err(VulkanError::InvalidArgument("upload slice alignment overflow"))
    ));
    assert!(matches!(
        validate_upload_slice_request(64, u64::MAX),
        Err(VulkanError::InvalidArgument("upload slice alignment overflow"))
    ));
    assert!(matches!(validate_upload_slice_request(u64::MAX, 4), Err(VulkanError::OutOfMemory)));
    assert!(matches!(
        validate_upload_slice_request((isize::MAX as u64) + 1, 4),
        Err(VulkanError::OutOfMemory)
    ));
    assert_eq!(validate_upload_slice_request(64, 0).expect("min align clamps to 4"), (64, 4));
    assert_eq!(validate_upload_slice_request(64, 5).expect("rounds align up"), (64, 8));
    assert_eq!(
        validate_upload_slice_request(64, 1u64 << 63).expect("max power-of-two align"),
        (64, 1u64 << 63)
    );
}

#[test]
fn map_buffer_on_submit_capturing_buffer_releases_device_without_poll() {
    let Some((device, queue)) = open_test_device() else { return };
    let weak = Arc::downgrade(&device.shared);
    let buf = device
        .create_buffer(&BufferDescriptor {
            label: Some("staging_cycle"),
            size: 256,
            usage: BufferUsages::MAP_WRITE | BufferUsages::COPY_SRC,
            mapped_at_creation: true,
        })
        .expect("create staging buffer");
    buf.unmap().expect("unmap initial");

    let outcome: Arc<Mutex<Option<bool>>> = Arc::new(Mutex::new(None));
    let outcome_c = Arc::clone(&outcome);
    let held = buf.clone();
    let mut enc = device.create_command_encoder().expect("create encoder");
    enc.map_buffer_on_submit(
        &buf,
        MapMode::Write,
        0..256,
        Box::new(move |res| {
            *lock_unpoison(&outcome_c) = Some(res.is_ok());
            // Re-entrant buffer access and unmap inside the drained callback must not deadlock.
            if res.is_ok() {
                held.unmap().expect("re-entrant unmap");
            }
            drop(held);
        }),
    );
    queue.submit(vec![enc.finish().expect("finish")]).expect("submit");

    drop(buf);
    drop(queue);
    drop(device);

    assert_eq!(*lock_unpoison(&outcome), Some(true));
    assert!(weak.upgrade().is_none(), "VulkanDeviceShared leaked after dropping handles without poll");
}

#[test]
fn map_async_capturing_buffer_device_or_queue_releases_device_without_poll() {
    // 1. Capture `Buffer` + `Device`, drop `device` then `queue`.
    {
        let Some((device, queue)) = open_test_device() else { return };
        let weak = Arc::downgrade(&device.shared);
        let buf = create_readback_buffer(&device, "map_async_buf_dev", 64);
        let _ = queue.write_buffer(&buf, 0, &[0xAB; 64]).expect("write_buffer");
        let fired = Arc::new(AtomicBool::new(false));
        let fired_c = Arc::clone(&fired);
        let (held_buf, held_dev) = (buf.clone(), device.clone());
        buf.map_async_range(
            MapMode::Read,
            0..64,
            Box::new(move |res| {
                assert!(res.is_ok());
                let _ = held_dev.is_lost();
                held_buf.unmap().expect("unmap inside callback");
                fired_c.store(true, Ordering::Release);
            }),
        );
        drop(buf);
        drop(device);
        drop(queue);
        assert!(fired.load(Ordering::Acquire));
        assert!(weak.upgrade().is_none(), "Buffer+Device capture leaked VulkanDeviceShared");
    }

    // 2. Capture `Buffer` + `Queue`, drop `queue` then `device`.
    {
        let Some((device, queue)) = open_test_device() else { return };
        let weak = Arc::downgrade(&device.shared);
        let buf = create_readback_buffer(&device, "map_async_buf_queue", 64);
        let _ = queue.write_buffer(&buf, 0, &[0xCD; 64]).expect("write_buffer");
        let fired = Arc::new(AtomicBool::new(false));
        let fired_c = Arc::clone(&fired);
        let (held_buf, held_queue) = (buf.clone(), queue.clone());
        buf.map_async_range(
            MapMode::Read,
            0..64,
            Box::new(move |res| {
                assert!(res.is_ok());
                drop((held_buf, held_queue));
                fired_c.store(true, Ordering::Release);
            }),
        );
        drop(buf);
        drop(queue);
        drop(device);
        assert!(fired.load(Ordering::Acquire));
        assert!(weak.upgrade().is_none(), "Buffer+Queue capture leaked VulkanDeviceShared");
    }

    // 3. Capture `Device` + `Queue` (not `Buffer`) on an uncompleted serial: dropping `buf`
    // immediately cancels the pending callback and releases the device.
    {
        let Some((device, queue)) = open_test_device() else { return };
        let weak = Arc::downgrade(&device.shared);
        let buf = create_readback_buffer(&device, "map_async_dev_only", 64);
        let cancelled = Arc::new(AtomicBool::new(false));
        let cancelled_c = Arc::clone(&cancelled);
        let (held_dev, held_queue) = (device.clone(), queue.clone());
        let scheduled = {
            let _submit = lock_unpoison(&device.shared.submit_lock);
            buf.schedule_map_at_locked(
                u64::MAX,
                MapMode::Read,
                0..64,
                Box::new(move |res| {
                    assert!(matches!(res, Err(BufferAsyncError)));
                    drop((held_dev, held_queue));
                    cancelled_c.store(true, Ordering::Release);
                }),
            )
        };
        let Ok(obj) = scheduled else { panic!("expected scheduled map") };
        device.shared.sync.retire_at(&device.shared, u64::MAX, obj);
        drop(buf);
        assert!(cancelled.load(Ordering::Acquire), "dropping buffer must cancel pending map");
        drop(queue);
        drop(device);
        assert!(weak.upgrade().is_none(), "Device+Queue capture leaked after buffer drop");
    }
}

#[test]
fn unmap_and_destroy_cancel_pending_map_outside_locks_without_double_fire() {
    let Some((device, queue)) = open_test_device() else { return };
    let weak = Arc::downgrade(&device.shared);
    let buf = create_readback_buffer(&device, "cancel_pending_map", 64);

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);
    let (held_buf, held_dev, held_q) = (buf.clone(), device.clone(), queue.clone());
    let scheduled_1 = {
        let _submit = lock_unpoison(&device.shared.submit_lock);
        buf.schedule_map_at_locked(
            u64::MAX,
            MapMode::Read,
            0..64,
            Box::new(move |res| {
                assert!(matches!(res, Err(BufferAsyncError)));
                assert!(held_buf.inner.map_state.try_lock().is_ok());
                assert!(held_buf.inner.pending_map_cb.try_lock().is_ok());
                assert!(held_dev.shared.submit_lock.try_lock().is_ok());
                drop((held_buf, held_dev, held_q));
                calls_c.fetch_add(1, Ordering::AcqRel);
            }),
        )
    };
    let Ok(RetainedObject::Callback(stale_cb_1)) = scheduled_1 else {
        panic!("expected scheduled callback 1");
    };
    buf.unmap().expect("unmap cancels pending map");
    assert_eq!(calls.load(Ordering::Acquire), 1);
    assert!(!buf.inner.is_mapped_or_pending());

    // Schedule a second pending map; running the stale first callback must not touch it.
    let calls_2 = Arc::new(AtomicUsize::new(0));
    let calls_2_c = Arc::clone(&calls_2);
    let (held_buf, held_dev, held_q) = (buf.clone(), device.clone(), queue.clone());
    let scheduled_2 = {
        let _submit = lock_unpoison(&device.shared.submit_lock);
        buf.schedule_map_at_locked(
            u64::MAX,
            MapMode::Read,
            0..64,
            Box::new(move |res| {
                assert!(matches!(res, Err(BufferAsyncError)));
                assert!(held_buf.inner.map_state.try_lock().is_ok());
                assert!(held_buf.inner.pending_map_cb.try_lock().is_ok());
                assert!(held_dev.shared.submit_lock.try_lock().is_ok());
                drop((held_buf, held_dev, held_q));
                calls_2_c.fetch_add(1, Ordering::AcqRel);
            }),
        )
    };
    let Ok(RetainedObject::Callback(stale_cb_2)) = scheduled_2 else {
        panic!("expected scheduled callback 2");
    };
    stale_cb_1();
    assert_eq!(calls.load(Ordering::Acquire), 1);
    assert_eq!(calls_2.load(Ordering::Acquire), 0);
    assert!(buf.inner.is_mapped_or_pending());

    buf.destroy();
    assert_eq!(calls_2.load(Ordering::Acquire), 1);
    assert!(!buf.inner.is_mapped_or_pending());
    stale_cb_2();
    assert_eq!(calls_2.load(Ordering::Acquire), 1);

    drop(buf);
    drop(queue);
    drop(device);
    assert!(weak.upgrade().is_none(), "cancelled pending maps must not leak VulkanDeviceShared");
}

#[test]
fn device_destroy_drains_pending_map_capturing_all_handles() {
    let Some((device, queue)) = open_test_device() else { return };
    let weak = Arc::downgrade(&device.shared);
    let buf = create_readback_buffer(&device, "destroy_drain_all", 64);
    let fired = Arc::new(AtomicBool::new(false));
    let fired_c = Arc::clone(&fired);
    let (held_buf, held_dev, held_q) = (buf.clone(), device.clone(), queue.clone());
    let mut enc = device.create_command_encoder().expect("create encoder");
    enc.map_buffer_on_submit(
        &buf,
        MapMode::Read,
        0..64,
        Box::new(move |_res| {
            drop((held_buf, held_dev, held_q));
            fired_c.store(true, Ordering::Release);
        }),
    );
    queue.submit(vec![enc.finish().expect("finish")]).expect("submit");

    device.destroy();
    assert!(fired.load(Ordering::Acquire), "device.destroy must drain pending map callbacks");
    assert!(!device.is_lost(), "device.destroy must not mark is_lost before poll");
    drop(buf);
    drop(queue);
    drop(device);
    assert!(weak.upgrade().is_none(), "VulkanDeviceShared leaked after device.destroy");
}
