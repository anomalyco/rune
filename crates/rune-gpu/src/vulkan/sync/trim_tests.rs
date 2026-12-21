use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex, Weak};

use super::trim::{
    PendingTrim, TRIM_PENDING_NONE, TRIM_PENDING_REST, TRIM_PENDING_SOFT, TrimState, WeakRegistry,
};
use super::{RetainedObject, RetainedResources, SubmitSignal, VulkanSync};
use crate::vulkan::buffer::UploadRing;
use crate::vulkan::buffer::upload_ring::UploadTrimOutcome;
use crate::vulkan::command::scratch::EncoderScratchPool;
use crate::vulkan::vk_ffi as vk;
use crate::vulkan::{lock_unpoison, try_lock_unpoison};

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
