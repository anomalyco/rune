//! Pure-Rust and live-Vulkan tests for batched direct queue writes (`pending_writes` / `write_plan`).

#![forbid(unsafe_code)]

use core::sync::atomic::{AtomicBool, Ordering};
use core::time::Duration;
use std::sync::Arc;

use crate::types::{
    BufferDescriptor, BufferUsages, DeviceDescriptor, Extent3d, InstanceFlags, LoadOp,
    MapMode, Operations, Origin3d, PollStatus, PollType, PowerPreference, StoreOp,
    TextureDescriptor, TextureDimension, TextureFormat, TextureUsages, TextureViewDescriptor,
};
use crate::vulkan::buffer::upload_ring::UPLOAD_SLAB_SIZE;
use crate::vulkan::command::{ColorAttachment, RenderPassDesc};
use crate::vulkan::copy_check::{BufferSpan, PendingTransferBatch};
use crate::vulkan::device::{ImageAccessState, VulkanDevice};
use crate::vulkan::vk_ffi as vk;
use crate::vulkan::{VulkanBuffer, VulkanError, VulkanInstance, lock_unpoison, state_for_layout};

use crate::error_hub::ErrorHub;

use super::fixup::{FixupTransition, plan_batch_layout_fixups};
use super::pending_init::{InitTouch, collect_skipped_pending_inits};
use super::pending_writes::{ClearPendingSerialGuard, PendingWrites, PendingWritesSlot};
use super::write_plan::{
    MAX_PENDING_WRITE_BYTES, MAX_PENDING_WRITE_OPS, OomRetryAction, PendingQueueCore,
    PendingSlotCore, PendingWritePlan, SerialRemapTable, WaitTargetDecision, classify_wait_serial,
    is_recoverable_submit_error, plan_pending_write, should_retry_alloc_oom,
};
use super::{VulkanQueue, VulkanQueueWait};

#[test]
fn pending_writes_types_are_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PendingWrites>();
    assert_send_sync::<PendingWritesSlot>();
    assert_send_sync::<VulkanQueue>();
}

#[test]
fn pending_write_plan_coalesces_up_to_byte_and_op_caps() {
    let stage = PendingWritePlan {
        flush_before: false,
        submit_immediately: false,
    };
    let flush_then_stage = PendingWritePlan {
        flush_before: true,
        submit_immediately: false,
    };

    assert_eq!(plan_pending_write(0, 0, false, 64, false), stage);
    assert_eq!(plan_pending_write(6400, 100, false, 64, false), stage);
    assert_eq!(
        plan_pending_write(1024, MAX_PENDING_WRITE_OPS - 1, false, 64, false),
        stage
    );
    assert_eq!(
        plan_pending_write(1024, MAX_PENDING_WRITE_OPS, false, 64, false),
        flush_then_stage
    );

    // Exact byte ceiling stays buffered; 1 byte over flushes the prior batch first.
    assert_eq!(
        plan_pending_write(UPLOAD_SLAB_SIZE, 1, false, UPLOAD_SLAB_SIZE, false),
        stage
    );
    assert_eq!(
        plan_pending_write(MAX_PENDING_WRITE_BYTES, 2, false, 1, false),
        flush_then_stage
    );
    assert_eq!(
        plan_pending_write(u64::MAX, 1, false, 4, false),
        flush_then_stage
    );
}

#[test]
fn pending_write_plan_handles_oversized_swapchain_and_stashed_finished() {
    let oversized = UPLOAD_SLAB_SIZE + 1;
    assert_eq!(
        plan_pending_write(0, 0, false, oversized, false),
        PendingWritePlan {
            flush_before: false,
            submit_immediately: true,
        }
    );
    assert_eq!(
        plan_pending_write(64, 1, false, oversized, false),
        PendingWritePlan {
            flush_before: true,
            submit_immediately: true,
        }
    );
    assert_eq!(
        plan_pending_write(0, 0, true, oversized, false),
        PendingWritePlan {
            flush_before: true,
            submit_immediately: true,
        }
    );

    // Swapchain-targeted writes join a non-full batch and flush immediately afterward.
    assert_eq!(
        plan_pending_write(64, 1, false, 256, true),
        PendingWritePlan {
            flush_before: false,
            submit_immediately: true,
        }
    );
    assert_eq!(
        plan_pending_write(MAX_PENDING_WRITE_BYTES, 2, false, 256, true),
        PendingWritePlan {
            flush_before: true,
            submit_immediately: true,
        }
    );

    // A stashed finished CB always flushes before a new write opens a recording encoder.
    assert_eq!(
        plan_pending_write(0, 0, true, 64, false),
        PendingWritePlan {
            flush_before: true,
            submit_immediately: false,
        }
    );
    assert_eq!(
        plan_pending_write(0, 0, true, 64, true),
        PendingWritePlan {
            flush_before: true,
            submit_immediately: true,
        }
    );
}

#[test]
fn pending_slot_core_lifecycle_finish_rollback_and_finish_error() {
    type Slot = PendingSlotCore<Vec<u8>, u32>;

    assert!(!Slot::plan_append(None, 64, false).flush_before);
    let rec = Slot::Recording {
        encoder: vec![1, 2, 3],
        reserved_serial: 7,
        bytes: 64,
        ops: 2,
    };
    assert_eq!(rec.reserved_serial(), 7);
    assert!(!Slot::plan_append(Some(&rec), 64, false).flush_before);

    // Finishing moves the encoder into `enc_out` and yields `(cb, reserved_serial)`.
    let mut enc_out = None;
    let (cb, reserved) = rec
        .finish_into_cb(&mut enc_out, |enc| {
            enc.push(99);
            Ok(42)
        })
        .expect("finish succeeds");
    assert_eq!((cb, reserved), (42, 7));
    assert_eq!(enc_out.as_deref(), Some(&[1u8, 2, 3, 99][..]));

    // Stashed finished slot requests pre-flush for new writes and re-finishes without re-encoding.
    let stashed = Slot::Finished {
        cb,
        reserved_serial: reserved,
    };
    assert_eq!(stashed.reserved_serial(), 7);
    assert!(Slot::plan_append(Some(&stashed), 4, false).flush_before);
    let mut enc_out2 = None;
    let (cb2, reserved2) = stashed
        .finish_into_cb(&mut enc_out2, |_| panic!("must not re-finish stashed cb"))
        .expect("stashed cb returned directly");
    assert_eq!((cb2, reserved2), (42, 7));
    assert!(enc_out2.is_none());

    // Finish failure still parks the encoder in `enc_out` for deferred drop outside `submit_lock`.
    let failing = Slot::Recording {
        encoder: vec![7, 8],
        reserved_serial: 9,
        bytes: 16,
        ops: 1,
    };
    let mut failed_enc = None;
    let err = failing
        .finish_into_cb(&mut failed_enc, |_| Err(VulkanError::OutOfMemory))
        .expect_err("finish failure propagates");
    assert!(matches!(err, VulkanError::OutOfMemory));
    assert_eq!(failed_enc.as_deref(), Some(&[7u8, 8][..]));
}

#[test]
fn serial_remap_table_records_resolves_dedups_and_prunes_completed() {
    let mut table = SerialRemapTable::default();
    assert!(table.is_empty());
    assert_eq!(table.resolve(5, 0), 5);

    // No-op when `actual <= reserved` or already completed.
    table.record(5, 5, 0);
    table.record(5, 4, 0);
    table.record(2, 3, 3);
    assert!(table.is_empty());

    // Record several remaps (spilling past inline capacity of 4) and deduplicate repeated key.
    for (r, a) in [(1, 2), (3, 5), (6, 8), (9, 12), (13, 15)] {
        table.record(r, a, 0);
    }
    table.record(3, 7, 0);
    table.record(3, 4, 0);
    assert_eq!(table.len(), 5);
    assert_eq!(table.resolve(1, 0), 2);
    assert_eq!(table.resolve(2, 0), 2);
    assert_eq!(table.resolve(3, 0), 7);
    assert_eq!(table.resolve(13, 0), 15);
    assert_eq!(table.resolve(99, 0), 99);

    // Advancing `completed` prunes finished remaps while keeping in-flight ones.
    assert_eq!(table.resolve(1, 2), 1);
    assert_eq!(table.len(), 4);
    assert_eq!(table.resolve(13, 10), 15);
    assert_eq!(table.len(), 2);
    assert_eq!(table.resolve(13, 15), 13);
    assert!(table.is_empty());
}

#[test]
fn classify_wait_serial_covers_ready_flush_sync_and_invalid() {
    assert_eq!(classify_wait_serial(0, 0, 0, 0), WaitTargetDecision::Ready(0));
    assert_eq!(classify_wait_serial(0, 0, 1, 0), WaitTargetDecision::Ready(0));
    assert_eq!(classify_wait_serial(3, 5, 0, 3), WaitTargetDecision::Ready(3));
    assert_eq!(classify_wait_serial(3, 5, 6, 3), WaitTargetDecision::Ready(3));
    assert_eq!(classify_wait_serial(1, 2, 3, 2), WaitTargetDecision::Ready(2));

    assert_eq!(
        classify_wait_serial(6, 5, 6, 6),
        WaitTargetDecision::FlushAndRetry
    );
    // Displaced pending serial (e.g. `submit_empty_drain` advanced `last` to 6 while pending is 6).
    assert_eq!(
        classify_wait_serial(6, 6, 6, 6),
        WaitTargetDecision::FlushAndRetry
    );
    assert_eq!(
        classify_wait_serial(6, 5, 0, 6),
        WaitTargetDecision::SyncSubmitLock
    );
    assert_eq!(
        classify_wait_serial(1, 1, 0, 2),
        WaitTargetDecision::SyncSubmitLock
    );
    assert_eq!(
        classify_wait_serial(55, 5, 6, 55),
        WaitTargetDecision::Invalid { last: 5 }
    );
}

#[test]
fn oom_retry_and_pre_submit_restore_predicates() {
    let oom = VulkanError::OutOfMemory;
    assert_eq!(
        should_retry_alloc_oom(&oom, true, None, 0, 0),
        Some(OomRetryAction::FlushAndWait)
    );
    assert_eq!(
        should_retry_alloc_oom(&oom, true, Some(2), 5, 5),
        Some(OomRetryAction::FlushAndWait)
    );
    assert_eq!(
        should_retry_alloc_oom(&oom, false, Some(4), 4, 4),
        Some(OomRetryAction::WaitSerial(4))
    );
    assert_eq!(
        should_retry_alloc_oom(&oom, false, Some(0), 6, 3),
        Some(OomRetryAction::WaitSerial(6))
    );
    assert_eq!(should_retry_alloc_oom(&oom, false, None, 6, 6), None);
    assert_eq!(
        should_retry_alloc_oom(&VulkanError::DeviceLost, true, Some(1), 2, 0),
        None
    );
    assert_eq!(
        should_retry_alloc_oom(&VulkanError::BufferMapped, true, Some(1), 2, 0),
        None
    );

    assert!(is_recoverable_submit_error(false, &oom));
    assert!(is_recoverable_submit_error(false, &VulkanError::InvalidArgument("bad")));
    assert!(!is_recoverable_submit_error(false, &VulkanError::DeviceLost));
    assert!(!is_recoverable_submit_error(true, &oom));
}

#[test]
fn pending_queue_core_rollback_deferred_work_done_waits_and_loss_callback_drop() {
    type Queue = PendingQueueCore<Vec<u8>, u32, &'static str>;
    let mut q = Queue::default();
    assert_eq!(q.defer_work_done_if_active("no_batch"), Err("no_batch"));

    // Stage -> finish -> recoverable `vkQueueSubmit` failure restores Finished batch (never appends
    // to an ended CB) plus deferred work-done callbacks in FIFO order across repeated retries.
    q.slot = Some(PendingSlotCore::Recording {
        encoder: vec![1, 2],
        reserved_serial: 7,
        bytes: 64,
        ops: 1,
    });
    let (slot, done) = q.take_all();
    assert!(done.is_empty());
    let mut enc_out = None;
    let (cb, reserved) = slot
        .expect("recording slot")
        .finish_into_cb(&mut enc_out, |_| Ok(42))
        .expect("finish");
    q.restore_finished(cb, reserved, vec!["w1"]);
    assert!(PendingSlotCore::plan_append(q.slot.as_ref(), 4, false).flush_before);
    assert_eq!(q.defer_work_done_if_active("w2"), Ok(()));

    let (slot2, mut done2) = q.take_all();
    assert_eq!(done2, vec!["w1", "w2"]);
    let (cb2, reserved2) = slot2
        .expect("stashed slot")
        .finish_into_cb(&mut enc_out, |_| panic!("must not re-finish"))
        .expect("re-take finished");
    done2.push("w3");
    q.restore_finished(cb2, reserved2, done2);
    assert_eq!(q.defer_work_done_if_active("w4"), Ok(()));
    let (slot3, final_done) = q.take_all();
    assert!(matches!(slot3, Some(PendingSlotCore::Finished { cb: 42, reserved_serial: 7 })));
    assert_eq!(final_done, vec!["w1", "w2", "w3", "w4"]);
    assert_eq!(q.defer_work_done_if_active("after_commit"), Err("after_commit"));

    // Pending external semaphore waits preserve FIFO order across take + recoverable restore.
    let anchor = PendingWritesSlot::default();
    assert!(anchor.take_waits().is_empty());
    let mk_wait = |raw: u64, val| VulkanQueueWait {
        semaphore: vk::Semaphore::from_raw(raw),
        value: val,
        stage_mask: vk::PipelineStageFlags::ALL_COMMANDS,
    };
    anchor.push_wait(mk_wait(10, None));
    anchor.push_wait(mk_wait(20, Some(3)));
    let taken = anchor.take_waits();
    assert!(anchor.take_waits().is_empty());
    anchor.push_wait(mk_wait(30, None));
    anchor.restore_waits_front(taken);
    let restored: Vec<(u64, Option<u64>)> = anchor
        .take_waits()
        .into_iter()
        .map(|w| (w.semaphore.as_raw(), w.value))
        .collect();
    assert_eq!(restored, vec![(10, None), (20, Some(3)), (30, None)]);
    assert!(anchor.take_waits().is_empty());

    // Replacing a device-lost callback drops the old one outside `ErrorHub::loss` so dropping an
    // owned `VulkanQueue` (which calls `is_destroyed_or_lost`) cannot deadlock.
    struct CheckLossUnlocked(Arc<ErrorHub>, Arc<AtomicBool>);
    impl Drop for CheckLossUnlocked {
        fn drop(&mut self) {
            assert!(!self.0.is_destroyed_or_lost());
            self.1.store(true, Ordering::SeqCst);
        }
    }
    let hub = ErrorHub::new();
    let dropped_prev = Arc::new(AtomicBool::new(false));
    let guard = CheckLossUnlocked(Arc::clone(&hub), Arc::clone(&dropped_prev));
    hub.set_device_lost_callback(Box::new(move |_, _| {
        let _ = &guard;
    }));
    hub.set_device_lost_callback(Box::new(|_, _| {}));
    assert!(dropped_prev.load(Ordering::SeqCst));
}

#[test]
fn pending_writes_slot_weak_anchor_has_no_cycle_and_clears_matching_serial() {
    let slot = PendingWritesSlot::default();
    assert!(!slot.has_pending());
    assert!(slot.upgrade().is_none());

    let pw1 = slot.attach();
    let pw2 = slot.attach();
    assert!(Arc::ptr_eq(&pw1, &pw2));
    assert!(!slot.is_unique(&pw1));
    assert!(slot.upgrade().is_some());
    drop(pw2);
    assert!(slot.is_unique(&pw1));
    drop(pw1);
    assert!(slot.upgrade().is_none(), "slot holds only Weak<PendingWrites>");

    // CAS clear only resets when expected matches.
    slot.set_pending_serial(4);
    assert!(slot.has_pending());
    slot.clear_pending_serial(3);
    assert_eq!(slot.pending_serial(), 4);
    slot.clear_pending_serial(0);
    assert_eq!(slot.pending_serial(), 4);
    slot.clear_pending_serial(4);
    assert!(!slot.has_pending());

    // Guard clears on drop and leaves serial intact when disarmed.
    slot.set_pending_serial(10);
    {
        let mut guard = ClearPendingSerialGuard::disarmed(&slot);
        guard.arm(10);
        guard.disarm();
    }
    assert_eq!(slot.pending_serial(), 10);
    {
        let mut guard = ClearPendingSerialGuard::disarmed(&slot);
        guard.arm(10);
    }
    assert!(!slot.has_pending());

    // Remap flag mirrors non-empty table and resets once completed.
    slot.record_remap(2, 3, 0);
    assert_eq!(slot.resolve_remapped(2, 1), 3);
    assert_eq!(slot.resolve_remapped(2, 3), 2);
}

#[test]
fn prepended_write_cb_preserves_full_overwrite_skip_and_fixup_ordering() {
    let skipped = collect_skipped_pending_inits(
        [10, 20, 30, 40],
        [
            // Prepended pending-write CB: full overwrite on 10, partial on 20, full on 30.
            (
                false,
                vec![
                    InitTouch {
                        tex_key: 10,
                        first_use_full_overwrite: true,
                    },
                    InitTouch {
                        tex_key: 20,
                        first_use_full_overwrite: false,
                    },
                    InitTouch {
                        tex_key: 30,
                        first_use_full_overwrite: true,
                    },
                ],
            ),
            // User CB reads 10 (still skipped), full-overwrites 20 (stays must-init).
            (
                false,
                vec![
                    InitTouch {
                        tex_key: 10,
                        first_use_full_overwrite: false,
                    },
                    InitTouch {
                        tex_key: 20,
                        first_use_full_overwrite: true,
                    },
                ],
            ),
            // Raw VK CB after pending-write CB keeps unseen 40 initialized while 10 & 30 stay skipped.
            (
                true,
                vec![InitTouch {
                    tex_key: 40,
                    first_use_full_overwrite: true,
                }],
            ),
        ],
    );
    assert!(skipped.contains(10));
    assert!(!skipped.contains(20));
    assert!(skipped.contains(30));
    assert!(!skipped.contains(40));

    // Layout fixup across [pending_write_cb, user_cb] reconciles `TRANSFER_DST -> COLOR_ATTACHMENT`.
    let xfer_dst = state_for_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL);
    let color = state_for_layout(vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL);
    let write_tr = FixupTransition {
        tex_key: 10,
        image: vk::Image::from_raw(0x100),
        aspect_mask: vk::ImageAspectFlags::COLOR,
        mip: 0,
        layer: 0,
        assumed_initial: ImageAccessState::UNDEFINED,
        final_state: xfer_dst,
        first_use_barrier: true, skip_preamble_fixup: false,
        required_aspects: vk::ImageAspectFlags::empty(),
        final_valid_aspects: None,
    };
    let user_tr = FixupTransition {
        assumed_initial: color,
        final_state: color,
        first_use_barrier: false,
        ..write_tr
    };
    let plans =
        plan_batch_layout_fixups(&[vec![write_tr], vec![user_tr]], |_, _, _| {
            ImageAccessState::UNDEFINED
        });
    assert!(plans[0].is_empty());
    assert_eq!(plans[1].image_barriers.len(), 1);
    assert_eq!(
        plans[1].image_barriers[0].barrier.old_layout,
        vk::ImageLayout::TRANSFER_DST_OPTIMAL
    );
    assert_eq!(
        plans[1].image_barriers[0].barrier.new_layout,
        vk::ImageLayout::COLOR_ATTACHMENT_OPTIMAL
    );
}

#[test]
fn overlapping_write_spans_trigger_intra_batch_barrier() {
    let mut batch = PendingTransferBatch::new();
    let slab = vk::Buffer::from_raw(1);
    let dst = vk::Buffer::from_raw(2);
    let s0 = BufferSpan::new(slab, 0, 64);
    let d0 = BufferSpan::new(dst, 0, 64);
    let s1 = BufferSpan::new(slab, 64, 128);
    let d1_disjoint = BufferSpan::new(dst, 64, 128);
    let s2 = BufferSpan::new(slab, 128, 160);
    let d2_overlap = BufferSpan::new(dst, 16, 48);

    assert!(!batch.needs_flush_before(s0, d0));
    batch.record(s0, d0);
    assert!(!batch.needs_flush_before(s1, d1_disjoint));
    batch.record(s1, d1_disjoint);
    assert!(batch.needs_flush_before(s2, d2_overlap));
    assert!(batch.clear());
    batch.record(s2, d2_overlap);
    assert!(batch.clear());
}

fn open_test_device() -> Option<(VulkanDevice, VulkanQueue)> {
    let inst = VulkanInstance::new(InstanceFlags::empty()).ok()?;
    let adapter = inst.request_adapter(PowerPreference::None, None).ok()??;
    adapter.open(&DeviceDescriptor::default()).ok()
}

fn mk_buf(device: &VulkanDevice, size: u64, usage: BufferUsages, mapped: bool) -> VulkanBuffer {
    device
        .create_buffer(&BufferDescriptor {
            label: None,
            size,
            usage,
            mapped_at_creation: mapped,
        })
        .expect("create buffer")
}

fn read_bytes(buf: &VulkanBuffer) -> Vec<u8> {
    let size = buf.size();
    buf.map_sync(MapMode::Read, 0..size, Some(Duration::from_secs(5)))
        .expect("map_sync");
    let out = buf.get_mapped_range(0..size).expect("mapped lease").to_vec();
    buf.unmap().expect("unmap");
    out
}

#[test]
fn live_vulkan_batches_writes_and_flushes_on_observable_boundaries() {
    let Some((device, queue)) = open_test_device() else {
        return;
    };
    let rw = BufferUsages::COPY_DST | BufferUsages::MAP_READ;
    let gpu = BufferUsages::COPY_DST | BufferUsages::COPY_SRC;
    let timeout = Some(Duration::from_secs(5));

    {
        // 1. Three independent writes + one submit collapse into a single queue submission.
        let (a, b, c) = (mk_buf(&device, 64, gpu, false), mk_buf(&device, 64, gpu, false), mk_buf(&device, 64, gpu, false));
        let rb = mk_buf(&device, 192, rw, false);
        let base = device.shared.sync.last_submitted_serial();
        let sa = queue.write_buffer(&a, 0, &[0x11; 64]).expect("write a");
        let sb = queue.write_buffer(&b, 0, &[0x22; 64]).expect("write b");
        let sc = queue.write_buffer(&c, 0, &[0x33; 64]).expect("write c");
        assert_eq!((sa, sb, sc), (base + 1, base + 1, base + 1));
        assert_eq!(device.shared.sync.last_submitted_serial(), base);
        assert!(device.shared.pending_writes.has_pending());

        let mut enc = device.create_command_encoder().expect("enc");
        enc.copy_buffer_to_buffer(&a, 0, &rb, 0, 64).expect("cp a");
        enc.copy_buffer_to_buffer(&b, 0, &rb, 64, 64).expect("cp b");
        enc.copy_buffer_to_buffer(&c, 0, &rb, 128, 64).expect("cp c");
        let submitted = queue.submit(vec![enc.finish().expect("fin")]).expect("submit");
        assert_eq!(submitted, base + 1);
        assert!(!device.shared.pending_writes.has_pending());
        let got = read_bytes(&rb);
        assert_eq!(&got[0..64], &[0x11; 64]);
        assert_eq!(&got[64..128], &[0x22; 64]);
        assert_eq!(&got[128..192], &[0x33; 64]);

        // 2. Empty submit flushes pending writes, and poll(Wait) flushes and resolves reserved serial.
        let s_empty_base = device.shared.sync.last_submitted_serial();
        let s_empty = queue.write_buffer(&rb, 0, &[0x44; 192]).expect("write empty");
        assert_eq!(queue.submit(vec![]).expect("empty submit"), s_empty);
        assert_eq!(device.shared.sync.last_submitted_serial(), s_empty_base + 1);

        // Non-blocking PollType::Poll submits pending writes so polling can reach QueueEmpty.
        let s_poll = queue.write_buffer(&rb, 0, &[0x4Cu8; 192]).expect("write poll");
        let _status = device.poll(PollType::Poll).expect("poll drains pending");
        assert!(!device.shared.pending_writes.has_pending());
        assert_eq!(device.shared.sync.last_submitted_serial(), s_poll);
        assert_eq!(read_bytes(&rb), vec![0x4C; 192]);
        assert!(matches!(
            device.poll(PollType::Poll).expect("poll after complete"),
            PollStatus::QueueEmpty
        ));

        let s_wait = queue.write_buffer(&rb, 0, &[0x55; 192]).expect("write wait");
        device
            .poll(PollType::Wait {
                submission_index: Some(s_wait),
                timeout,
            })
            .expect("poll wait reserved");
        assert!(!device.shared.pending_writes.has_pending());
        assert_eq!(read_bytes(&rb), vec![0x55; 192]);

        // 3. Direct map_sync, map_async_range, and on_submitted_work_done flush pending writes.
        queue.write_buffer(&rb, 0, &[0x66; 192]).expect("write map_sync");
        assert_eq!(read_bytes(&rb), vec![0x66; 192]);

        let mapped = Arc::new(AtomicBool::new(false));
        let mapped_c = Arc::clone(&mapped);
        queue.write_buffer(&rb, 0, &[0x77; 192]).expect("write map_async");
        rb.map_async_range(
            MapMode::Read,
            0..192,
            Box::new(move |res| {
                assert!(res.is_ok());
                mapped_c.store(true, Ordering::SeqCst);
            }),
        );
        assert!(!device.shared.pending_writes.has_pending());
        device
            .poll(PollType::Wait {
                submission_index: None,
                timeout,
            })
            .expect("wait map_async");
        assert!(mapped.load(Ordering::SeqCst));
        assert_eq!(
            rb.get_mapped_range(0..192).expect("lease").to_vec(),
            vec![0x77; 192]
        );
        rb.unmap().expect("unmap");

        let done = Arc::new(AtomicBool::new(false));
        let done_c = Arc::clone(&done);
        queue.write_buffer(&a, 0, &[0x88; 64]).expect("write wd");
        queue.on_submitted_work_done(move || done_c.store(true, Ordering::SeqCst));
        assert!(!device.shared.pending_writes.has_pending());
        device
            .poll(PollType::Wait {
                submission_index: None,
                timeout,
            })
            .expect("wait wd");
        assert!(done.load(Ordering::SeqCst));

        // 4. Overlapping buffer and texture writes keep strict order in one submission.
        let ov_base = device.shared.sync.last_submitted_serial();
        queue.write_buffer(&rb, 0, &[0xAA; 64]).expect("ov 1");
        queue.write_buffer(&rb, 16, &[0x55; 32]).expect("ov 2");
        assert_eq!(queue.submit(vec![]).expect("ov submit"), ov_base + 1);
        let ov = read_bytes(&rb);
        assert_eq!(&ov[0..16], &[0xAA; 16]);
        assert_eq!(&ov[16..48], &[0x55; 32]);
        assert_eq!(&ov[48..64], &[0xAA; 16]);

        let ext4 = Extent3d {
            width: 4,
            height: 4,
            depth_or_array_layers: 1,
        };
        let tex = device
            .create_texture(&TextureDescriptor {
                label: None,
                size: ext4,
                mip_level_count: 1,
                sample_count: 1,
                dimension: TextureDimension::D2,
                format: TextureFormat::Rgba8Unorm,
                usage: TextureUsages::COPY_DST | TextureUsages::COPY_SRC,
                view_formats: &[],
            })
            .expect("tex");
        let tex_base = device.shared.sync.last_submitted_serial();
        queue
            .write_texture(&tex, 0, Origin3d::ZERO, &[10u8; 64], 16, 4, ext4)
            .expect("wt full");
        queue
            .write_texture(
                &tex,
                0,
                Origin3d::ZERO,
                &[20u8; 16],
                8,
                2,
                Extent3d {
                    width: 2,
                    height: 2,
                    depth_or_array_layers: 1,
                },
            )
            .expect("wt patch");
        let mut tenc = device.create_command_encoder().expect("tenc");
        tenc.copy_texture_to_buffer(&tex, 0, Origin3d::ZERO, &rb, 0, 16, 4, ext4)
            .expect("cp tex");
        assert_eq!(queue.submit(vec![tenc.finish().expect("tfin")]).expect("tsub"), tex_base + 1);
        assert!(lock_unpoison(&device.shared.pending_init_textures).is_empty());
        let px = read_bytes(&rb);
        assert_eq!(&px[0..8], &[20u8; 8]);
        assert_eq!(&px[8..16], &[10u8; 8]);
        assert_eq!(&px[16..24], &[20u8; 8]);
        assert_eq!(&px[24..32], &[10u8; 8]);
    }

    // 5. Dropping the final VulkanQueue flushes its pending write and leaves zero Arc cycles.
    let drop_buf = mk_buf(&device, 16, rw, false);
    queue.write_buffer(&drop_buf, 0, &[0x99; 16]).expect("write drop");
    drop(queue);
    assert!(!device.shared.pending_writes.has_pending());
    assert_eq!(read_bytes(&drop_buf), vec![0x99; 16]);
    drop(drop_buf);
    device.poll(PollType::Poll).expect("reap");
    assert_eq!(device.strong_ref_count(), 1);
}

#[test]
fn live_vulkan_validation_and_failed_submit_preserve_pending_batch() {
    let Some((device, queue)) = open_test_device() else {
        return;
    };
    let rw = BufferUsages::COPY_DST | BufferUsages::MAP_READ;
    let buf = mk_buf(&device, 16, rw, false);
    let mapped = mk_buf(&device, 16, BufferUsages::COPY_SRC | BufferUsages::COPY_DST | BufferUsages::MAP_WRITE, true);
    let ext4 = Extent3d {
        width: 4,
        height: 4,
        depth_or_array_layers: 1,
    };
    let no_copy = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: ext4,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        })
        .expect("no_copy");

    let no_copy_buf = mk_buf(&device, 16, BufferUsages::UNIFORM, false);
    queue.write_buffer(&buf, 0, &[0x11; 16]).expect("stage valid");
    assert!(matches!(
        queue.write_buffer(&no_copy_buf, 0, &[0; 16]),
        Err(VulkanError::InvalidArgument(_))
    ));
    assert!(matches!(
        queue.write_buffer(&buf, 0, &[0; 32]),
        Err(VulkanError::InvalidArgument(_))
    ));
    assert!(matches!(
        queue.write_buffer(&mapped, 0, &[0; 16]),
        Err(VulkanError::BufferMapped)
    ));
    assert!(matches!(
        queue.write_texture(&no_copy, 0, Origin3d::ZERO, &[0; 64], 16, 4, ext4),
        Err(VulkanError::InvalidArgument(_))
    ));
    let mut bad_enc = device.create_command_encoder().expect("bad enc");
    bad_enc.copy_buffer_to_buffer(&mapped, 0, &buf, 0, 16).expect("cp");
    assert!(matches!(
        queue.submit(vec![bad_enc.finish().expect("fin")]),
        Err(VulkanError::BufferMapped)
    ));
    assert!(device.shared.pending_writes.has_pending());
    mapped.unmap().expect("unmap");
    assert_eq!(read_bytes(&buf), vec![0x11; 16]);

    // Pre-submit fixup failure stashes the finished pending CB without losing the write.
    let transient = device
        .create_texture(&TextureDescriptor {
            label: None,
            size: ext4,
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::TRANSIENT_ATTACHMENT,
            view_formats: &[],
        })
        .expect("transient");
    let tview = transient.create_view(&TextureViewDescriptor::default()).expect("tview");
    let mut tenc = device.create_command_encoder().expect("tenc");
    {
        let _rp = tenc
            .begin_render_pass(&RenderPassDesc {
                color_attachments: &[Some(ColorAttachment {
                    view: &tview,
                    resolve_target: None,
                    ops: Operations {
                        load: LoadOp::Load,
                        store: StoreOp::Discard,
                    },
                })],
                depth_stencil_attachment: None,
            })
            .expect("rp");
    }
    let bad_transient = tenc.finish().expect("tfin");
    queue.write_buffer(&buf, 0, &[0x33; 16]).expect("stage before fixup err");
    assert!(matches!(
        queue.submit(vec![bad_transient]),
        Err(VulkanError::InvalidArgument(_))
    ));
    assert!(device.shared.pending_writes.has_pending());
    queue.write_buffer(&buf, 8, &[0x44; 8]).expect("flush stashed and stage next");
    let got = read_bytes(&buf);
    assert_eq!(&got[0..8], &[0x33; 8]);
    assert_eq!(&got[8..16], &[0x44; 8]);
    // `device.destroy()` discards pending writes cleanly without leaking or hanging.
    queue.write_buffer(&buf, 0, &[0xFF; 16]).expect("stage before destroy");
    assert!(device.shared.pending_writes.has_pending());
    device.destroy();
    assert!(!device.shared.pending_writes.has_pending());
    assert!(matches!(
        queue.write_buffer(&buf, 0, &[1, 2, 3, 4]),
        Err(VulkanError::DeviceLost)
    ));
}

#[test]
fn live_vulkan_oversized_and_op_threshold_writes_preserve_order() {
    let Some((device, queue)) = open_test_device() else {
        return;
    };
    let rw = BufferUsages::COPY_DST | BufferUsages::MAP_READ;
    let total_ops = MAX_PENDING_WRITE_OPS + 1;
    let buf = mk_buf(&device, u64::from(total_ops) * 4, rw, false);
    let base = device.shared.sync.last_submitted_serial();
    for i in 0..MAX_PENDING_WRITE_OPS {
        queue
            .write_buffer(&buf, u64::from(i) * 4, &i.to_le_bytes())
            .expect("staged write");
    }
    assert_eq!(device.shared.sync.last_submitted_serial(), base);
    queue
        .write_buffer(
            &buf,
            u64::from(MAX_PENDING_WRITE_OPS) * 4,
            &MAX_PENDING_WRITE_OPS.to_le_bytes(),
        )
        .expect("threshold flush write");
    assert_eq!(device.shared.sync.last_submitted_serial(), base + 1);
    assert!(device.shared.pending_writes.has_pending());
    queue.submit(vec![]).expect("flush remainder");
    assert_eq!(device.shared.sync.last_submitted_serial(), base + 2);
    let raw = read_bytes(&buf);
    for (i, chunk) in raw.chunks_exact(4).enumerate() {
        assert_eq!(u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]), i as u32);
    }

    // Oversized write flushes immediately (and flushes any preceding pending write first).
    let big_len = UPLOAD_SLAB_SIZE + 256;
    let big = mk_buf(&device, big_len, rw, false);
    queue.write_buffer(&buf, 0, &[0xAB; 4]).expect("preceding");
    let before_big = device.shared.sync.last_submitted_serial();
    let payload = vec![0x5Cu8; big_len as usize];
    let big_serial = queue.write_buffer(&big, 0, &payload).expect("oversized");
    assert!(big_serial > before_big);
    assert_eq!(device.shared.sync.last_submitted_serial(), big_serial);
    assert!(!device.shared.pending_writes.has_pending());
    let big_out = read_bytes(&big);
    assert_eq!(big_out[0], 0x5C);
    assert_eq!(big_out[big_out.len() - 1], 0x5C);
    assert_eq!(&read_bytes(&buf)[0..4], &[0xAB; 4]);
}
