#![cfg(target_os = "macos")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::super::submit::PaceWake;
use super::post_evict::{POST_EVICT_STALE_TIMEOUT, POST_EVICT_WAIT_TIMEOUT, PostEvictGate};

fn counter_wake() -> (Arc<AtomicUsize>, PaceWake) {
    let hits = Arc::new(AtomicUsize::new(0));
    let cb_hits = Arc::clone(&hits);
    let wake = PaceWake::new(Arc::new(move || {
        cb_hits.fetch_add(1, Ordering::SeqCst);
    }));
    (hits, wake)
}

#[test]
fn idle_and_first_post_evict_frame_are_unblocked() {
    let gate = PostEvictGate::new();
    let t0 = rune_core::time::now();
    assert!(!gate.is_active());
    assert!(!gate.check_busy_at(t0, true, None));

    gate.arm();
    assert!(gate.is_active());
    assert!(gate.is_armed());
    assert!(!gate.check_busy_at(t0, true, None));

    let lease = gate.claim();
    assert!(!gate.is_armed());
    assert!(lease.mark_presented_for_test(t0));
    assert!(gate.is_presented());

    let (hits, wake) = counter_wake();
    assert!(gate.check_busy_at(t0 + Duration::from_millis(5), true, Some(wake.arm())));
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    // Off-main `None` wake must not clobber an armed main-thread wake.
    assert!(gate.check_busy_at(t0 + Duration::from_millis(8), true, None));

    lease.complete_for_test();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(!gate.is_active());
    assert!(!gate.check_busy_at(t0 + Duration::from_millis(9), true, None));

    // Duplicate completion is a no-op.
    lease.complete_for_test();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn dropping_unpresented_drawable_rearms_gate_and_wakes_waiter() {
    let gate = PostEvictGate::new();
    let t0 = rune_core::time::now();
    gate.arm();

    let mut first = gate.claim();
    let (hits, wake) = counter_wake();
    assert!(gate.check_busy_at(t0, true, Some(wake.arm())));

    first.release_unpresented();
    assert!(gate.is_armed());
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    // Next real frame still claims the gate; dropping after `mark_presented` keeps it `Presented`.
    let mut second = gate.claim();
    assert!(second.mark_presented_for_test(t0));
    second.release_unpresented();
    assert!(gate.is_presented());
}

#[test]
fn deadline_starts_only_after_gpu_idle_and_stale_present_clears_immediately() {
    let gate = PostEvictGate::new();
    let t0 = rune_core::time::now();
    gate.arm();
    let lease = gate.claim();
    assert!(lease.mark_presented_for_test(t0));

    // While the first frame is still running on the GPU, the fallback deadline must not start.
    let gpu_busy = t0 + POST_EVICT_WAIT_TIMEOUT * 2;
    assert!(gate.check_busy_at(gpu_busy, false, None));
    assert!(gate.is_presented());

    // First GPU-idle probe starts the bounded fallback window.
    let gpu_done = gpu_busy + Duration::from_millis(10);
    assert!(gate.check_busy_at(gpu_done, true, None));
    assert!(gate.check_busy_at(gpu_done + POST_EVICT_WAIT_TIMEOUT - Duration::from_millis(1), true, None));
    assert!(!gate.check_busy_at(gpu_done + POST_EVICT_WAIT_TIMEOUT, true, None));
    assert!(!gate.is_active());

    // A much later GPU-idle probe after an unanswered handler clears immediately.
    gate.arm();
    let stale = gate.claim();
    assert!(stale.mark_presented_for_test(t0));
    assert!(!gate.check_busy_at(t0 + POST_EVICT_STALE_TIMEOUT, true, None));
    assert!(!gate.is_active());
}

#[test]
fn stale_tokens_reset_and_clear_wake_are_safe() {
    let gate = PostEvictGate::new();
    let t0 = rune_core::time::now();
    gate.arm();
    let old = gate.claim();
    assert!(old.mark_presented_for_test(t0));

    let (old_hits, old_wake) = counter_wake();
    assert!(gate.check_busy_at(t0, true, Some(old_wake.arm())));
    gate.clear_wake();
    assert!(gate.is_presented());

    // Re-arming invalidates `old`'s token and drops any prior waiter without firing it.
    gate.arm();
    let current = gate.claim();
    assert!(current.mark_presented_for_test(t0));
    let (cur_hits, cur_wake) = counter_wake();
    assert!(gate.check_busy_at(t0, true, Some(cur_wake.arm())));

    old.complete_for_test();
    assert!(gate.is_presented());
    assert_eq!(old_hits.load(Ordering::SeqCst), 0);
    assert_eq!(cur_hits.load(Ordering::SeqCst), 0);

    gate.reset();
    assert!(!gate.is_active());
    current.complete_for_test();
    assert_eq!(cur_hits.load(Ordering::SeqCst), 0);
}
