//! GPU-free unit tests for Metal idle-trim coordination (`PendingTrim`, `WeakRegistry`,
//! `TrimState`, `ReapGuard` last-reaper handoff, `scan_lock` soft-vs-rest escalation, and
//! serialized `rearm_if_unchanged`).

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering, fence};
use std::sync::{Arc, Weak, mpsc};

use rune_core::sync::Mutex;

use super::trim::{
    PendingTrim, TRIM_PENDING_NONE, TRIM_PENDING_REST, TRIM_PENDING_SOFT, TrimState, WeakRegistry,
};

struct FakeState {
    last: u64,
}

/// Disconnect-aware two-thread rendezvous that fails immediately if either peer panics and drops
/// its owned endpoint (avoiding `std::sync::Barrier` hangs on panic).
struct Rendezvous {
    tx: mpsc::Sender<()>,
    rx: mpsc::Receiver<()>,
}

impl Rendezvous {
    fn pair() -> (Self, Self) {
        let (tx_a, rx_b) = mpsc::channel();
        let (tx_b, rx_a) = mpsc::channel();
        (Self { tx: tx_a, rx: rx_a }, Self { tx: tx_b, rx: rx_b })
    }

    fn wait(&self) {
        self.tx.send(()).expect("peer panicked before rendezvous send");
        self.rx.recv().expect("peer panicked before rendezvous recv");
    }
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
    assert!(!g1.finish());
    assert_eq!(trim.active_reaps(), 1);
    assert!(g2.finish());
    assert_eq!(trim.active_reaps(), 0);

    // Unwind balances `reap_in_flight` via `Drop` without consuming armed `PendingTrim`.
    trim.pending.arm(TRIM_PENDING_REST, 1);
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let _guard = trim.begin_reap();
        assert_eq!(trim.active_reaps(), 1);
        panic!("reap unwind");
    }))
    .is_err());
    assert_eq!(trim.active_reaps(), 0);
    assert_eq!(trim.pending.take(1, 1), TRIM_PENDING_REST);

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
    let (gate_main, gate_worker) = Rendezvous::pair();
    let trim_ref = &trim;
    let state_ref = &state;
    let mut leaked = false;
    std::thread::scope(|scope| {
        let gate_main = gate_main;
        scope.spawn(move || {
            for i in 0..256u64 {
                gate_worker.wait();
                trim_ref.rearm_if_unchanged(state_ref, |s| s.last, TRIM_PENDING_REST, 10 + 2 * i);
                gate_worker.wait();
            }
        });
        for i in 0..256u64 {
            let base = 10 + 2 * i;
            trim.pending.clear();
            commit(base);
            gate_main.wait();
            commit(base + 1);
            gate_main.wait();
            leaked |= trim.pending.is_armed();
        }
    });
    assert!(!leaked);

    trim.pending.arm(TRIM_PENDING_SOFT, 1024);
    trim.request_scan(TRIM_PENDING_SOFT, true);
    trim.unregister();
    assert!(!trim.pending.is_armed());
    assert!(!trim.has_pending_scan());

    let mutex = Mutex::new(7u32);
    assert!(catch_unwind(AssertUnwindSafe(|| {
        let guard = mutex.lock();
        assert_eq!(*guard, 7);
        panic!("poison");
    }))
    .is_err());
    assert_eq!(*mutex.try_lock().expect("recover poisoned"), 7);
}

#[test]
fn last_reaper_handoff_runs_deferred_rest_after_skipped_poll() {
    let trim = TrimState::new();
    let consumed = AtomicU8::new(TRIM_PENDING_NONE);
    let drain_deferred = || {
        trim.request_scan(TRIM_PENDING_NONE, true);
        trim.drain_scans(
            |_| {},
            || {
                if trim.pending.is_armed_seq_cst() && trim.active_reaps() == 0 {
                    let mode = trim.pending.take(5, 5);
                    if mode != TRIM_PENDING_NONE {
                        consumed.store(mode, Ordering::SeqCst);
                    }
                }
            },
        );
    };

    // T1 holds the last popped `Keep`; T2's poll reports `QueueEmpty` and must skip consumption.
    trim.pending.arm(TRIM_PENDING_REST, 5);
    let guard1 = trim.begin_reap();
    let guard2 = trim.begin_reap();
    drain_deferred();
    assert_eq!(consumed.load(Ordering::SeqCst), TRIM_PENDING_NONE);
    assert!(trim.pending.is_armed_seq_cst());

    // Dropping from `2 -> 1` does not hand off while `guard1` still holds its `Keep`.
    assert!(!guard2.finish());
    assert_eq!(consumed.load(Ordering::SeqCst), TRIM_PENDING_NONE);
    assert!(trim.pending.is_armed_seq_cst());

    // Final reaper (`1 -> 0`) observes the armed `REST` and drains it immediately.
    assert!(guard1.finish());
    assert!(trim.pending.is_armed_seq_cst());
    drain_deferred();
    assert_eq!(consumed.load(Ordering::SeqCst), TRIM_PENDING_REST);
    assert!(!trim.pending.is_armed_seq_cst());

    // 256-round disconnect-aware race between `guard.finish()` and `arm(REST)` + skipped poll.
    let (gate_main, gate_worker) = Rendezvous::pair();
    let trim_ref = &trim;
    let consumed_ref = &consumed;
    let mut missed = false;
    std::thread::scope(|scope| {
        let gate_main = gate_main;
        scope.spawn(move || {
            for _ in 0..256 {
                gate_worker.wait();
                let guard = trim_ref.begin_reap();
                gate_worker.wait();
                if guard.finish() && trim_ref.pending.is_armed_seq_cst() {
                    trim_ref.request_scan(TRIM_PENDING_NONE, true);
                    trim_ref.drain_scans(
                        |_| {},
                        || {
                            if trim_ref.pending.is_armed_seq_cst() && trim_ref.active_reaps() == 0 {
                                let mode = trim_ref.pending.take(5, 5);
                                if mode != TRIM_PENDING_NONE {
                                    consumed_ref.store(mode, Ordering::SeqCst);
                                }
                            }
                        },
                    );
                }
                gate_worker.wait();
            }
        });
        for _ in 0..256 {
            trim.pending.clear();
            consumed.store(TRIM_PENDING_NONE, Ordering::SeqCst);
            gate_main.wait();
            gate_main.wait();
            trim.pending.arm(TRIM_PENDING_REST, 5);
            drain_deferred();
            gate_main.wait();
            missed |= consumed.load(Ordering::SeqCst) != TRIM_PENDING_REST
                || trim.pending.is_armed_seq_cst()
                || trim.active_reaps() != 0;
        }
    });
    assert!(!missed);
}

#[test]
fn concurrent_soft_scan_drains_escalated_rest_after_restoring_spares() {
    let trim = TrimState::new();
    let spares = Mutex::new(vec![1u32, 2u32]);
    let soft_runs = AtomicUsize::new(0);
    let rest_runs = AtomicUsize::new(0);
    let (gate_soft, gate_rest) = Rendezvous::pair();
    let trim_ref = &trim;
    let spares_ref = &spares;
    let soft_ref = &soft_runs;
    let rest_ref = &rest_runs;

    std::thread::scope(|scope| {
        let gate_rest = gate_rest;
        scope.spawn(move || {
            trim_ref.request_scan(TRIM_PENDING_SOFT, false);
            trim_ref.drain_scans(
                |mode| {
                    if mode >= TRIM_PENDING_REST {
                        spares_ref.lock().clear();
                        rest_ref.fetch_add(1, Ordering::SeqCst);
                    } else {
                        // Mirrors `store.rs::trim_spares_at` taking the registry while scanning.
                        let taken = std::mem::take(&mut *spares_ref.lock());
                        gate_soft.wait();
                        gate_soft.wait();
                        spares_ref.lock().extend(taken);
                        soft_ref.fetch_add(1, Ordering::SeqCst);
                    }
                },
                || {},
            );
        });

        // Wait until `SOFT` holds `scan_lock` with `spares` taken, then submit a concurrent `REST`.
        gate_rest.wait();
        trim.pending.arm(TRIM_PENDING_REST, 5);
        trim.request_scan(TRIM_PENDING_REST, false);
        trim.drain_scans(
            |mode| {
                if mode >= TRIM_PENDING_REST {
                    spares.lock().clear();
                    rest_runs.fetch_add(1, Ordering::SeqCst);
                }
            },
            || {},
        );
        assert_eq!(rest_runs.load(Ordering::SeqCst), 0);
        gate_rest.wait();
    });

    assert!(spares.lock().is_empty());
    assert_eq!(soft_runs.load(Ordering::SeqCst), 1);
    assert_eq!(rest_runs.load(Ordering::SeqCst), 1);
    assert!(trim.pending.is_armed_seq_cst());

    // Direct `scan_lock` holder (mirroring `trim_spares_guarded`) also drains a deferred `REST`
    // requested before it dropped `scan_lock` and restored warm spares.
    spares.lock().extend([3u32, 4u32]);
    let scan = trim.scan_lock.lock();
    let taken = std::mem::take(&mut *spares.lock());
    trim.request_scan(TRIM_PENDING_NONE, true);
    trim.drain_scans(|_| {}, || unreachable!("scan_lock is held"));
    assert!(trim.pending.is_armed_seq_cst());
    spares.lock().extend(taken);
    drop(scan);
    fence(Ordering::SeqCst);
    assert!(trim.has_pending_scan());
    trim.drain_scans(
        |_| {},
        || {
            if trim.pending.take(5, 5) >= TRIM_PENDING_REST {
                spares.lock().clear();
            }
        },
    );
    assert!(spares.lock().is_empty());
    assert!(!trim.pending.is_armed_seq_cst());

    // 256-round disconnect-aware race between `scan_lock` soft restore and concurrent `REST`.
    let (gate_a, gate_b) = Rendezvous::pair();
    let mut leaked_spares = false;
    std::thread::scope(|scope| {
        let gate_b = gate_b;
        scope.spawn(move || {
            for _ in 0..256 {
                gate_a.wait();
                let scan = trim_ref.scan_lock.lock();
                let taken = std::mem::take(&mut *spares_ref.lock());
                gate_a.wait();
                spares_ref.lock().extend(taken);
                drop(scan);
                fence(Ordering::SeqCst);
                if trim_ref.has_pending_scan() {
                    trim_ref.drain_scans(
                        |mode| {
                            if mode >= TRIM_PENDING_REST {
                                spares_ref.lock().clear();
                            }
                        },
                        || {},
                    );
                }
                gate_a.wait();
            }
        });
        for _ in 0..256 {
            trim.pending.clear();
            spares.lock().extend([9u32, 10u32]);
            gate_b.wait();
            gate_b.wait();
            trim.pending.arm(TRIM_PENDING_REST, 5);
            trim.request_scan(TRIM_PENDING_REST, false);
            trim.drain_scans(
                |mode| {
                    if mode >= TRIM_PENDING_REST {
                        spares.lock().clear();
                    }
                },
                || {},
            );
            gate_b.wait();
            leaked_spares |= !spares.lock().is_empty() || trim.has_pending_scan();
        }
    });
    assert!(!leaked_spares);
}
