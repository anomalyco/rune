//! GPU-free unit tests for Metal idle-trim coordination (`PendingTrim`, `WeakRegistry`,
//! `TrimState`, `ReapGuard`, and serialized `rearm_if_unchanged`).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Weak};

use rune_core::sync::Mutex;

use super::trim::{
    PendingTrim, TRIM_PENDING_NONE, TRIM_PENDING_REST, TRIM_PENDING_SOFT, TrimState, WeakRegistry,
};

struct FakeState {
    last: u64,
}

#[test]
fn pending_trim_tracks_serial_mode_saturation_and_cancel() {
    let pending = PendingTrim::new();
    assert!(!pending.is_armed());
    assert_eq!(pending.take(0, 0), TRIM_PENDING_NONE);

    // Reject stale completed snapshot and outstanding submitted work.
    pending.arm(TRIM_PENDING_REST, 6);
    assert!(pending.is_armed());
    assert_eq!(pending.take(5, 5), TRIM_PENDING_NONE);
    assert_eq!(pending.take(6, 7), TRIM_PENDING_NONE);
    assert_eq!(pending.take(5, 6), TRIM_PENDING_NONE);
    assert!(pending.is_armed());
    assert_eq!(pending.take(6, 6), TRIM_PENDING_REST);
    assert!(!pending.is_armed());
    assert_eq!(pending.take(6, 6), TRIM_PENDING_NONE);

    // Mode and serial merge monotonically (`REST` never downgrades to `SOFT`).
    pending.arm(TRIM_PENDING_SOFT, 10);
    pending.arm(TRIM_PENDING_REST, 9);
    assert_eq!(pending.take(9, 9), TRIM_PENDING_NONE);
    pending.arm(TRIM_PENDING_SOFT, 11);
    assert_eq!(pending.take(10, 10), TRIM_PENDING_NONE);
    assert_eq!(pending.take(11, 12), TRIM_PENDING_NONE);
    assert_eq!(pending.take(11, 11), TRIM_PENDING_REST);
    assert!(!pending.is_armed());

    // Target serial 0 remains distinguishable from unarmed 0.
    pending.arm(TRIM_PENDING_SOFT, 0);
    assert!(pending.is_armed());
    assert_eq!(pending.take(0, 0), TRIM_PENDING_SOFT);
    pending.arm(TRIM_PENDING_REST, 0);
    assert_eq!(pending.take(0, 0), TRIM_PENDING_REST);

    // Saturated serial preserves mode bits without overflow.
    let max_serial = u64::MAX >> 2;
    pending.arm(TRIM_PENDING_SOFT, u64::MAX);
    pending.arm(TRIM_PENDING_REST, 1);
    assert_eq!(pending.take(max_serial - 1, max_serial - 1), TRIM_PENDING_NONE);
    assert_eq!(pending.take(max_serial, max_serial), TRIM_PENDING_REST);
    pending.arm(TRIM_PENDING_REST, u64::MAX);
    assert_eq!(pending.take(u64::MAX, u64::MAX), TRIM_PENDING_REST);

    // Cancel clears strictly older target serials while preserving trims armed at `>= serial`.
    pending.arm(TRIM_PENDING_REST, 4);
    pending.cancel(3);
    pending.cancel(4);
    assert!(pending.is_armed());
    pending.cancel(5);
    assert!(!pending.is_armed());
    assert_eq!(pending.take(5, 5), TRIM_PENDING_NONE);

    pending.arm(TRIM_PENDING_SOFT, 0);
    pending.cancel(0);
    assert!(pending.is_armed());
    pending.cancel(1);
    assert!(!pending.is_armed());

    pending.arm(TRIM_PENDING_REST, u64::MAX);
    pending.cancel(max_serial);
    assert!(pending.is_armed());
    pending.cancel(max_serial + 1);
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

    // Owner-guarded unregister removes only `b` while leaving `a` intact (and ignores dangling `Weak`).
    reg.unregister(&wb);
    reg.unregister(&Weak::new());
    let live = reg.snapshot_live();
    assert_eq!(live.len(), 1);
    assert!(Arc::ptr_eq(&live[0], &a));
    drop(live);

    // Registering a new owner prunes dead `Weak` entries; emptying shrinks backing capacity to 0.
    drop(a);
    let c = Arc::new(3u32);
    reg.register(&Arc::downgrade(&c));
    assert_eq!(reg.entries.lock().len(), 1);
    drop(c);
    assert!(reg.snapshot_live().is_empty());
    assert_eq!(reg.entries.lock().capacity(), 0);

    // Registering or unregistering a dead `Weak` is a safe no-op.
    reg.register(&wa);
    assert!(reg.entries.lock().is_empty());
    reg.unregister(&wa);
    assert_eq!(reg.entries.lock().capacity(), 0);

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
    assert_eq!(shared_reg.entries.lock().capacity(), 0);
}

#[test]
fn trim_state_reap_guards_submit_cancel_and_serialized_rearm() {
    let trim = TrimState::new();
    assert_eq!(trim.active_reaps(), 0);
    assert_eq!(trim.last_submitted(), 0);
    let g1 = trim.begin_reap();
    let g2 = trim.begin_reap();
    assert_eq!(trim.active_reaps(), 2);
    drop(g1);
    assert_eq!(trim.active_reaps(), 1);
    drop(g2);
    assert_eq!(trim.active_reaps(), 0);

    // `record_submit` preserves trims at `>= serial`, is idempotent on held-buffer flush, and
    // cancels strictly older trims.
    let state = Mutex::new(FakeState { last: 0 });
    let commit = |serial: u64| {
        let mut st = state.lock();
        st.last = serial;
        trim.record_submit(serial);
    };
    trim.pending.arm(TRIM_PENDING_REST, 3);
    commit(3);
    assert_eq!(trim.last_submitted(), 3);
    assert!(trim.pending.is_armed());
    commit(3);
    assert!(trim.pending.is_armed());
    commit(4);
    assert_eq!(trim.last_submitted(), 4);
    assert!(!trim.pending.is_armed());

    // Serialized re-arm succeeds on matching serial (merging mode without downgrade) and rejects stale.
    assert!(trim.rearm_if_unchanged(&state, |s| s.last, TRIM_PENDING_REST, 4));
    assert!(trim.rearm_if_unchanged(&state, |s| s.last, TRIM_PENDING_SOFT, 4));
    assert_eq!(trim.pending.take(4, 4), TRIM_PENDING_REST);
    assert!(!trim.rearm_if_unchanged(&state, |s| s.last, TRIM_PENDING_REST, 3));
    assert!(!trim.pending.is_armed());

    // Racing `rearm_if_unchanged(REST, base)` against `commit(base + 1)` never leaves a stale trim armed.
    let barrier = Barrier::new(2);
    let mut leaked = false;
    std::thread::scope(|scope| {
        scope.spawn(|| {
            for i in 0..256u64 {
                barrier.wait();
                trim.rearm_if_unchanged(&state, |s| s.last, TRIM_PENDING_REST, 10 + 2 * i);
                barrier.wait();
            }
        });
        for i in 0..256u64 {
            let base = 10 + 2 * i;
            trim.pending.clear();
            commit(base);
            barrier.wait();
            commit(base + 1);
            barrier.wait();
            leaked |= trim.pending.is_armed();
        }
    });
    assert!(!leaked);

    trim.pending.arm(TRIM_PENDING_SOFT, 1024);
    trim.unregister();
    assert!(!trim.pending.is_armed());

    let mutex = Mutex::new(7u32);
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let guard = mutex.lock();
        assert_eq!(*guard, 7);
        panic!("poison");
    }))
    .is_err());
    assert_eq!(*mutex.try_lock().expect("recover poisoned"), 7);
}
