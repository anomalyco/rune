use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex, Weak};

use super::trim::{
    PendingTrim, TRIM_PENDING_NONE, TRIM_PENDING_REST, TRIM_PENDING_SOFT, TrimState, WeakRegistry,
};
use core::time::Duration;

use super::{FenceSlot, RetainedObject, RetainedResources, SubmitSignal, SyncBackend, VulkanSync};
use crate::types::{
    BufferDescriptor, BufferUsages, DeviceDescriptor, InstanceFlags, PollType, PowerPreference,
};
use crate::vulkan::buffer::UploadRing;
use crate::vulkan::buffer::upload_ring::UploadTrimOutcome;
use crate::vulkan::command::scratch::EncoderScratchPool;
use crate::vulkan::vk_ffi as vk;
use crate::vulkan::{VulkanInstance, lock_unpoison, try_lock_unpoison};

#[test]
fn pending_trim_tracks_serial_mode_upgrades_lag_and_cancel() {
    let pending = PendingTrim::new();
    assert!(!pending.is_armed());
    assert_eq!(pending.take(0, 0, 0), TRIM_PENDING_NONE);

    // Reject stale completed snapshot, outstanding submit, `published < target`, and isolated
    // `published < last_submitted` while `published >= target`.
    pending.arm(TRIM_PENDING_REST, 6);
    assert!(pending.is_armed());
    assert_eq!(pending.take(5, 5, 5), TRIM_PENDING_NONE);
    assert_eq!(pending.take(6, 7, 7), TRIM_PENDING_NONE);
    assert_eq!(pending.take(6, 6, 5), TRIM_PENDING_NONE);
    assert_eq!(pending.take(7, 7, 6), TRIM_PENDING_NONE);
    assert!(pending.is_armed());
    assert_eq!(pending.take(6, 6, 6), TRIM_PENDING_REST);
    assert!(!pending.is_armed());
    assert_eq!(pending.take(6, 6, 6), TRIM_PENDING_NONE);

    // Mode and serial merge monotonically (`REST` never downgrades to `SOFT`).
    pending.arm(TRIM_PENDING_SOFT, 10);
    pending.arm(TRIM_PENDING_REST, 9);
    assert_eq!(pending.take(9, 9, 9), TRIM_PENDING_NONE);
    pending.arm(TRIM_PENDING_SOFT, 11);
    assert_eq!(pending.take(10, 10, 10), TRIM_PENDING_NONE);
    assert_eq!(pending.take(11, 11, 10), TRIM_PENDING_NONE);
    assert_eq!(pending.take(11, 11, 11), TRIM_PENDING_REST);

    // Target serial 0 remains distinguishable from unarmed 0.
    pending.arm(TRIM_PENDING_SOFT, 0);
    assert!(pending.is_armed());
    assert_eq!(pending.take(0, 0, 0), TRIM_PENDING_SOFT);

    // Saturated serial preserves mode bits without overflow.
    pending.arm(TRIM_PENDING_REST, u64::MAX);
    assert_eq!(pending.take(u64::MAX, u64::MAX, u64::MAX), TRIM_PENDING_REST);

    // Cancel clears strictly older target serials while preserving trims armed at `>= serial`.
    pending.arm(TRIM_PENDING_REST, 4);
    pending.cancel(4);
    assert!(pending.is_armed());
    pending.cancel(5);
    assert!(!pending.is_armed());
    assert_eq!(pending.take(5, 5, 5), TRIM_PENDING_NONE);

    pending.arm(TRIM_PENDING_REST, 0);
    pending.cancel(1);
    assert!(!pending.is_armed());

    pending.arm(TRIM_PENDING_REST, 8);
    pending.clear();
    assert!(!pending.is_armed());
}

#[test]
fn weak_registry_dedups_prunes_dead_and_drops_outside_lock() {
    let reg: WeakRegistry<u32> = WeakRegistry::new();
    let a = Arc::new(1u32);
    let b = Arc::new(2u32);
    let wa = Arc::downgrade(&a);
    let wb = Arc::downgrade(&b);

    reg.register(&wa);
    reg.register(&wb);
    reg.register(&wa);
    assert_eq!(reg.snapshot_live().len(), 2);

    // Owner-guarded unregister removes only `b` while leaving `a` intact.
    reg.unregister(&wb);
    let live = reg.snapshot_live();
    assert_eq!(live.len(), 1);
    assert!(Arc::ptr_eq(&live[0], &a));
    drop(live);

    // Registering a new owner prunes dead `Weak` entries.
    drop(a);
    let c = Arc::new(3u32);
    reg.register(&Arc::downgrade(&c));
    assert_eq!(lock_unpoison(&reg.entries).len(), 1);
    drop(c);
    assert!(reg.snapshot_live().is_empty());
    assert_eq!(lock_unpoison(&reg.entries).capacity(), 0);

    // Registering or unregistering a dead `Weak` is a safe no-op.
    reg.register(&wa);
    assert!(lock_unpoison(&reg.entries).is_empty());
    reg.unregister(&wa);
    assert_eq!(lock_unpoison(&reg.entries).capacity(), 0);

    // Dropping the last `Arc` returned by `snapshot_live` must run strictly outside `entries`.
    struct DropProbe(Arc<WeakRegistry<Self>>, Arc<AtomicBool>);
    impl Drop for DropProbe {
        fn drop(&mut self) {
            self.0.unregister(&Weak::new());
            self.1.store(true, Ordering::Release);
        }
    }
    let shared_reg = Arc::new(WeakRegistry::new());
    let dropped = Arc::new(AtomicBool::new(false));
    let item = Arc::new(DropProbe(Arc::clone(&shared_reg), Arc::clone(&dropped)));
    shared_reg.register(&Arc::downgrade(&item));
    let snap = shared_reg.snapshot_live();
    drop(item);
    assert!(!dropped.load(Ordering::Acquire));
    drop(snap);
    assert!(dropped.load(Ordering::Acquire));
}

#[test]
fn trim_reap_cap_stops_strictly_before_earliest_callback() {
    let buf = |id| RetainedObject::Buffer { raw: vk::Buffer::from_raw(id), allocation: None };
    let mut queue = RetainedResources::default();
    assert_eq!(queue.trim_reap_cap(), Some(u64::MAX));

    queue.push(2, vec![buf(1)]);
    queue.push(5, vec![buf(2)]);
    assert_eq!(queue.trim_reap_cap(), Some(u64::MAX));

    queue.push(7, vec![buf(3), RetainedObject::Callback(Box::new(|| {}))]);
    queue.push(9, vec![RetainedObject::Callback(Box::new(|| {}))]);
    assert_eq!(queue.trim_reap_cap(), Some(6));

    // Out-of-order insertion of an earlier callback tightens the cap.
    queue.push(3, vec![RetainedObject::Callback(Box::new(|| {}))]);
    assert_eq!(queue.trim_reap_cap(), Some(2));

    queue.push(0, vec![RetainedObject::Callback(Box::new(|| {}))]);
    assert_eq!(queue.trim_reap_cap(), None);
}

#[test]
fn upload_ring_take_idle_for_trim_retains_floor_and_handles_contention() {
    let ring = UploadRing::new();
    let (empty, out) = ring.take_idle_for_trim(0);
    assert!(empty.is_empty());
    assert_eq!(out, UploadTrimOutcome::default());

    let (s1, s2, s3, big) = (ring.push_test_slab(false, 0, 0), ring.push_test_slab(false, 0, 0), ring.push_test_slab(false, 0, 0), ring.push_test_slab(true, 0, 0));
    let weaks = [Arc::downgrade(&s1), Arc::downgrade(&s2), Arc::downgrade(&s3)];
    drop((s1, s2, s3, big));

    let (dead_soft, out_soft) = ring.take_idle_for_trim(1);
    assert_eq!(dead_soft.len(), 3);
    assert_eq!(out_soft, UploadTrimOutcome { contended: false, has_pinned: false });
    assert_eq!(ring.live_slab_count(), 1);
    drop(dead_soft);
    let survivors: Vec<_> = weaks.iter().filter_map(Weak::upgrade).collect();
    assert_eq!(survivors.len(), 1);
    assert_eq!(survivors[0].test_cursor(), 0);
    drop(survivors);

    let (dead_rest, out_rest) = ring.take_idle_for_trim(0);
    assert_eq!((dead_rest.len(), out_rest, ring.live_slab_count()), (1, UploadTrimOutcome::default(), 0));

    // Unsubmitted external `Arc` stays preserved without reporting `has_pinned`.
    let external = ring.push_test_slab(false, 0, 0);
    let (dead_ext, out_ext) = ring.take_idle_for_trim(0);
    assert!(dead_ext.is_empty());
    assert_eq!(out_ext, UploadTrimOutcome { contended: false, has_pinned: false });
    assert_eq!(ring.live_slab_count(), 1);

    // Active lease and pinned submission stay preserved; `pinned_submissions > 0` sets `has_pinned`.
    drop((ring.push_test_slab(false, 1, 0), ring.push_test_slab(false, 0, 1), ring.push_test_slab(false, 0, 0)));
    let (dead_mix, out_mix) = ring.take_idle_for_trim(0);
    assert_eq!(dead_mix.len(), 1);
    assert_eq!(out_mix, UploadTrimOutcome { contended: false, has_pinned: true });
    assert_eq!(ring.live_slab_count(), 3);

    // Contended `slab.meta` still returns sibling idle slabs so callers never leak them.
    let sibling_idle = ring.push_test_slab(false, 0, 0);
    drop(sibling_idle);
    let (dead_meta, out_meta) = external.with_locked_meta_for_test(|| ring.take_idle_for_trim(0));
    assert_eq!(dead_meta.len(), 1);
    assert!(out_meta.contended);

    // Contended `UploadRing::state` returns empty and flags contention without blocking.
    let (dead_state, out_state) = ring.with_locked_state_for_test(|| ring.take_idle_for_trim(0));
    assert!(dead_state.is_empty());
    assert_eq!(out_state, UploadTrimOutcome { contended: true, has_pinned: false });
    drop(external);
}

#[test]
fn scratch_try_clear_reap_guard_commit_cancel_and_poison_recovery() {
    let pool = EncoderScratchPool::default();
    pool.release(pool.acquire());
    assert!(!pool.with_locked_items_for_test(|| pool.try_clear()));
    assert_eq!(pool.len(), 1); assert!(pool.try_clear()); assert_eq!(pool.len(), 0);

    let trim = TrimState::new();
    assert!(trim.begin_reap(false).is_none());
    let (g1, g2) = (trim.begin_reap(true).expect("g1"), trim.begin_reap(true).expect("g2"));
    assert_eq!(trim.active_reaps(), 2); drop(g1);
    assert_eq!(trim.active_reaps(), 1); drop(g2);
    assert_eq!(trim.active_reaps(), 0);

    let sync = VulkanSync::new_fence_ring();
    sync.trim.pending.arm(TRIM_PENDING_REST, 3);
    sync.commit_submit(SubmitSignal::Timeline { semaphore: vk::Semaphore::null(), value: 3 }, Vec::new());
    assert!(sync.trim.pending.is_armed());
    sync.commit_submit(SubmitSignal::Timeline { semaphore: vk::Semaphore::null(), value: 4 }, Vec::new());
    assert!(!sync.trim.pending.is_armed());
    assert!(sync.rearm_if_unchanged(TRIM_PENDING_REST, 4));
    assert!(sync.rearm_if_unchanged(TRIM_PENDING_SOFT, 4));
    assert_eq!(sync.trim.pending.take(4, 4, 4), TRIM_PENDING_REST);
    assert!(!sync.rearm_if_unchanged(TRIM_PENDING_REST, 3));
    assert!(!sync.trim.pending.is_armed());

    // Racing `rearm_if_unchanged(REST, base)` against `commit_submit(base + 1)` never leaves a stale trim armed.
    let barrier = Barrier::new(2);
    let mut leaked = false;
    std::thread::scope(|scope| {
        scope.spawn(|| { for i in 0..256u64 { barrier.wait(); sync.rearm_if_unchanged(TRIM_PENDING_REST, 10 + 2 * i); barrier.wait(); } });
        for i in 0..256u64 {
            let base = 10 + 2 * i;
            sync.trim.pending.clear();
            sync.commit_submit(SubmitSignal::Timeline { semaphore: vk::Semaphore::null(), value: base }, Vec::new());
            barrier.wait();
            sync.commit_submit(SubmitSignal::Timeline { semaphore: vk::Semaphore::null(), value: base + 1 }, Vec::new());
            barrier.wait();
            leaked |= sync.trim.pending.is_armed();
        }
    });
    assert!(!leaked);
    sync.trim.pending.arm(TRIM_PENDING_SOFT, 1024); sync.trim.unregister(); assert!(!sync.trim.pending.is_armed());

    let mutex = Mutex::new(7u32);
    assert!(catch_unwind(AssertUnwindSafe(|| { let _guard = lock_unpoison(&mutex); panic!("poison"); })).is_err());
    assert_eq!(*try_lock_unpoison(&mutex).expect("recover poisoned"), 7);
}

#[test]
fn has_callback_free_work_tracks_prior_work_and_callback_cap() {
    let buf = |id| RetainedObject::Buffer { raw: vk::Buffer::from_raw(id), allocation: None };
    let tl = |value| SubmitSignal::Timeline { semaphore: vk::Semaphore::null(), value };
    let sync = VulkanSync::new_fence_ring();
    assert!(!lock_unpoison(&sync.state).has_callback_free_work());

    // Empty timeline submissions leave nothing to reap; a retained batch triggers the next submit.
    assert!(!sync.commit_submit(tl(1), Vec::new()));
    assert!(!sync.commit_submit(tl(2), vec![buf(1)]));
    assert!(sync.commit_submit(tl(3), Vec::new()));
    drop(lock_unpoison(&sync.state).retained.drain_all());
    assert!(!lock_unpoison(&sync.state).has_callback_free_work());

    // In-flight fallback fences count as reapable work even when no retained objects are queued.
    let fence = Arc::new(FenceSlot::new(vk::Fence::from_raw(10)));
    assert!(!sync.commit_submit(SubmitSignal::Fence { slot: fence, serial: 4 }, Vec::new()));
    assert!(sync.commit_submit(tl(5), Vec::new()));
    {
        let mut state = lock_unpoison(&sync.state);
        if let SyncBackend::FenceRing { in_flight, .. } = &mut state.backend {
            in_flight.clear();
        }
        assert!(!state.has_callback_free_work());

        // A callback at the head (including a sibling non-callback at the same serial) blocks
        // callback-free reaping, while strictly earlier batches, framebuffers, or views stay eligible.
        state.retained.push(10, vec![buf(2)]);
        state.retained.push(10, vec![RetainedObject::Callback(Box::new(|| {}))]);
        assert!(!state.has_callback_free_work());

        state.retired_framebuffers.push((10, vk::Framebuffer::from_raw(1)));
        state.retired_image_views.push((11, vk::ImageView::from_raw(2)));
        assert!(!state.has_callback_free_work());

        state.retired_framebuffers.push((9, vk::Framebuffer::from_raw(3)));
        assert!(state.has_callback_free_work());
        state.retired_framebuffers.clear();
        assert!(!state.has_callback_free_work());

        state.retired_image_views.push((9, vk::ImageView::from_raw(4)));
        assert!(state.has_callback_free_work());
        state.retired_image_views.clear();
        assert!(!state.has_callback_free_work());

        state.retained.push(9, vec![buf(3)]);
        assert!(state.has_callback_free_work());

        // A callback at serial 0 suppresses callback-free reaping completely.
        state.retained.push(0, vec![RetainedObject::Callback(Box::new(|| {}))]);
        assert!(!state.has_callback_free_work());
    }
}

#[test]
fn submit_reaps_completed_work_without_poll_and_defers_callbacks() {
    let Ok(inst) = VulkanInstance::new(InstanceFlags::empty()) else { return };
    let Ok(Some(adapter)) = inst.request_adapter(PowerPreference::None, None) else { return };
    let Ok((device, queue)) = adapter.open(&DeviceDescriptor::default()) else { return };

    let upload_bytes = 256 * 1024;
    let buffer = device
        .create_buffer(&BufferDescriptor {
            label: Some("submit_reap_dst"),
            size: upload_bytes as u64,
            usage: BufferUsages::COPY_DST | BufferUsages::COPY_SRC,
            mapped_at_creation: false,
        })
        .expect("create buffer");
    let data = vec![1u8; upload_bytes];

    // 200 * 256 KiB = 50 MiB (~25 standard 2 MiB slabs) submitted without calling `Device::poll`.
    // `wait_idle` waits on the GPU without invoking `poll_completed`, keeping the check deterministic.
    let mut last_serial = 0u64;
    for _ in 0..200 {
        queue.write_buffer(&buffer, 0, &data).expect("write_buffer");
        let cb = device.create_command_encoder().expect("enc").finish().expect("finish");
        last_serial = queue.submit_one(cb).expect("submit");
        assert!(
            lock_unpoison(&device.shared.sync.state).retained.pending_batches() <= 2,
            "completed batches must be reclaimed on subsequent submit without poll",
        );
        assert!(
            device.shared.upload_ring.live_slab_count() <= 5,
            "upload slabs must stay bounded across surface-less submits without poll",
        );
        queue.wait_idle().expect("wait_idle");
    }
    assert!(device.shared.sync.last_completed_serial() >= last_serial.saturating_sub(1));

    // Queued user callbacks stay deferred across `submit` and run only on `poll`/wait.
    let cb_ran = Arc::new(AtomicBool::new(false));
    let cb_flag = Arc::clone(&cb_ran);
    let cb = device.create_command_encoder().expect("enc").finish().expect("finish");
    let cb_serial = queue.submit_one(cb).expect("submit");
    assert!(device.shared.sync.last_completed_serial() < cb_serial);
    queue.on_submitted_work_done(move || cb_flag.store(true, Ordering::Release));
    assert!(!cb_ran.load(Ordering::Acquire));
    queue.wait_idle().expect("wait_idle");

    let follow_cb = device.create_command_encoder().expect("enc").finish().expect("finish");
    let follow_serial = queue.submit_one(follow_cb).expect("follow submit");
    assert!(!cb_ran.load(Ordering::Acquire), "submit must not invoke queued user callbacks");
    assert!(device.shared.sync.last_completed_serial() < cb_serial);

    device
        .poll(PollType::Wait {
            submission_index: Some(follow_serial),
            timeout: Some(Duration::from_secs(5)),
        })
        .expect("poll wait");
    assert!(cb_ran.load(Ordering::Acquire), "poll must run deferred callbacks");
    assert_eq!(lock_unpoison(&device.shared.sync.state).retained.pending_batches(), 0);

    // Contended `sync.state` returns immediately without blocking, and reaping never takes `queue_lock`.
    let probe_cb = device.create_command_encoder().expect("enc").finish().expect("finish");
    let probe_serial = queue.submit_one(probe_cb).expect("probe submit");
    queue.wait_idle().expect("wait_idle");
    {
        let state_guard = lock_unpoison(&device.shared.sync.state);
        device.shared.sync.try_reap_after_submit(&device.shared, probe_serial);
        assert!(state_guard.retained.pending_batches() >= 1);
    }
    {
        let _q_guard = lock_unpoison(&device.shared.queue_lock);
        device.shared.sync.try_reap_after_submit(&device.shared, probe_serial);
    }
    assert_eq!(lock_unpoison(&device.shared.sync.state).retained.pending_batches(), 0);
}
