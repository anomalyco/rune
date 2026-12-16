use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::{Attempt, LazyCompleter, LazyError, LazyOptions, LazySlot, LazyState, next_attempt};
use crate::Waker;

fn counting_waker() -> (Waker, Arc<AtomicUsize>) {
    let wakes = Arc::new(AtomicUsize::new(0));
    let count = Arc::clone(&wakes);
    (
        Arc::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        }),
        wakes,
    )
}

#[test]
fn idle_to_loading_to_ready_and_wake_fires_once() {
    let (waker, wakes) = counting_waker();
    let opts = LazyOptions::default().with_deadline(Some(Duration::from_secs(5)));
    let mut slot: LazySlot<String, &'static str> = LazySlot::with_waker(opts, waker);

    assert!(slot.is_idle());
    assert_eq!(slot.active_attempt(), None);
    assert_eq!(slot.next_wake_at(), None);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    let start = slot.load(1.0);
    assert!(start.changed);
    let attempt = start.started_attempt().expect("load starts an attempt");
    assert_eq!(start.wake_at(), Some(6.0));
    assert!(slot.is_loading());
    assert_eq!(slot.active_attempt(), Some(attempt));
    assert_eq!(slot.next_wake_at(), Some(6.0));
    assert_eq!(wakes.load(Ordering::SeqCst), 0, "load itself does not fire async wake");

    // Repeated load while already in flight is a no-op.
    let again = slot.load(1.5);
    assert!(!again.changed);
    assert!(again.effects.is_empty());
    assert_eq!(slot.active_attempt(), Some(attempt));

    // Poll before deadline changes nothing and emits no wakes.
    let mid = slot.poll(5.99);
    assert!(!mid.changed);
    assert!(mid.effects.is_empty());
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // Resolving transitions Loading -> Ready, cancels deadline, and fires wake once.
    let done = slot.resolve(attempt, "feature-pack".to_owned());
    assert!(done.changed);
    assert!(done.cancels_wake());
    assert!(slot.is_ready());
    assert_eq!(slot.value().map(String::as_str), Some("feature-pack"));
    assert_eq!(slot.active_attempt(), None);
    assert_eq!(slot.next_wake_at(), None);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Duplicate resolution for the same attempt is ignored and never wakes again.
    let dup = slot.resolve(attempt, "duplicate".to_owned());
    assert!(!dup.changed);
    assert!(dup.effects.is_empty());
    assert_eq!(slot.value().map(String::as_str), Some("feature-pack"));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
}

#[test]
fn deadline_timeout_transitions_to_failed_and_retry_recovers() {
    let (waker, wakes) = counting_waker();
    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(3)))
        .with_max_retries(0);
    let mut slot: LazySlot<u32, &'static str> = LazySlot::with_waker(opts, waker);

    let start = slot.load(2.0);
    let attempt1 = start.started_attempt().expect("attempt 1");
    assert_eq!(start.wake_at(), Some(5.0));

    // Just before deadline: still loading.
    let before = slot.poll(4.999);
    assert!(!before.changed);
    assert!(slot.is_loading());
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // At deadline: transitions Loading -> Failed(TimedOut), cancels timer, wakes once.
    let timed_out = slot.poll(5.0);
    assert!(timed_out.changed);
    assert!(timed_out.cancels_wake());
    assert!(slot.is_failed());
    assert_eq!(slot.error(), Some(&LazyError::TimedOut));
    assert!(slot.error().is_some_and(LazyError::is_timeout));
    assert_eq!(slot.active_attempt(), None);
    assert_eq!(slot.next_wake_at(), None);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Subsequent polls while Failed do nothing and do not re-wake.
    let after = slot.poll(20.0);
    assert!(!after.changed);
    assert!(after.effects.is_empty());
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Late reply for timed-out attempt 1 is rejected.
    let late = slot.resolve(attempt1, 999);
    assert!(!late.changed);
    assert!(slot.is_failed());
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Explicit retry() starts a new attempt and recovers to Ready.
    let retry = slot.retry(6.0);
    assert!(retry.changed);
    let attempt2 = retry.started_attempt().expect("attempt 2");
    assert_ne!(attempt2, attempt1);
    assert_eq!(retry.wake_at(), Some(9.0));
    assert!(slot.is_loading());

    let recovered = slot.resolve(attempt2, 42);
    assert!(recovered.changed);
    assert_eq!(slot.value(), Some(&42));
    assert_eq!(wakes.load(Ordering::SeqCst), 2);

    // retry() on Ready is a no-op; reload() replaces it.
    let noop_retry = slot.retry(10.0);
    assert!(!noop_retry.changed);
    assert!(noop_retry.effects.is_empty());
    assert_eq!(slot.value(), Some(&42));
}

#[test]
fn stale_reply_from_superseded_attempt_is_ignored() {
    let (waker, wakes) = counting_waker();
    let mut slot: LazySlot<&'static str, &'static str> = LazySlot::with_waker(
        LazyOptions::default().with_deadline(Some(Duration::from_secs(10))),
        waker,
    );

    let step1 = slot.load(0.0);
    let attempt1 = step1.started_attempt().expect("attempt 1");
    let completer1 = slot.completer(attempt1);
    assert!(completer1.is_current());

    // Supersede in-flight attempt 1 via reload().
    let step2 = slot.reload(1.0);
    assert!(!step2.changed, "already Loading, so visible state did not change");
    let attempt2 = step2.started_attempt().expect("attempt 2");
    assert_ne!(attempt2, attempt1);
    assert!(!completer1.is_current());

    // Both off-thread completer1 and direct resolve(attempt1, ..) are ignored with zero wakes.
    assert!(!completer1.resolve("stale-off-thread"));
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    let stale_sync = slot.resolve(attempt1, "stale-sync");
    assert!(!stale_sync.changed);
    assert!(stale_sync.effects.is_empty());
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
    assert!(slot.is_loading());
    assert_eq!(slot.active_attempt(), Some(attempt2));

    // Attempt 2 completes cleanly via off-thread completer, firing wake once total.
    let completer2 = slot.completer(attempt2);
    assert!(completer2.is_current());
    assert!(completer2.resolve("fresh"));
    assert_eq!(wakes.load(Ordering::SeqCst), 1, "completer wakes once");

    let drained = slot.poll(2.0);
    assert!(drained.changed);
    assert!(drained.cancels_wake());
    assert_eq!(slot.value(), Some(&"fresh"));
    assert_eq!(wakes.load(Ordering::SeqCst), 1, "poll must not double-wake for mailbox delivery");
}

#[test]
fn reset_cancels_inflight_load_and_rejects_late_replies() {
    let (waker, wakes) = counting_waker();
    let mut slot: LazySlot<u32, &'static str> = LazySlot::with_waker(
        LazyOptions::default().with_deadline(Some(Duration::from_secs(4))),
        waker,
    );

    let a1 = slot.load(0.0).started_attempt().expect("attempt 1");
    let c1 = slot.completer(a1);
    assert!(c1.is_current());

    let reset = slot.reset();
    assert!(reset.changed);
    assert!(reset.cancels_wake());
    assert!(slot.is_idle());
    assert_eq!(slot.active_attempt(), None);
    assert_eq!(slot.next_wake_at(), None);
    assert!(!c1.is_current());

    // Late off-thread and sync replies are both ignored.
    assert!(!c1.resolve(7));
    let late = slot.resolve(a1, 7);
    assert!(!late.changed);
    assert!(slot.is_idle());
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // Resetting an already-Idle slot is a no-op.
    let reset_again = slot.reset();
    assert!(!reset_again.changed);
    assert!(reset_again.effects.is_empty());
}

#[test]
fn bounded_automatic_retries_with_exponential_backoff() {
    let (waker, wakes) = counting_waker();
    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(2)))
        .with_max_retries(2)
        .with_backoff(Duration::from_millis(250), Duration::from_millis(400));
    assert_eq!(opts.backoff_for(0), Duration::ZERO);
    assert_eq!(opts.backoff_for(1), Duration::from_millis(250));
    assert_eq!(opts.backoff_for(2), Duration::from_millis(400));
    assert_eq!(opts.backoff_for(10), Duration::from_millis(400));

    let mut slot: LazySlot<&'static str, &'static str> = LazySlot::with_waker(opts, waker);
    let a1 = slot.load(0.0).started_attempt().expect("attempt 1");
    assert_eq!(slot.retries_used(), 0);

    // Failure 1 -> stays Loading, enters 250 ms backoff, zero wakes.
    let f1 = slot.fail(a1, "net-1", 1.0);
    assert!(!f1.changed);
    assert_eq!(f1.wake_at(), Some(1.25));
    assert!(slot.is_loading());
    assert!(slot.is_waiting_retry());
    assert_eq!(slot.retries_used(), 1);
    assert_eq!(slot.active_attempt(), None);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // Poll before backoff expires does nothing.
    let early = slot.poll(1.2);
    assert!(!early.changed);
    assert!(early.effects.is_empty());
    assert!(slot.is_waiting_retry());

    // Poll at backoff expiry launches attempt 2 with fresh deadline (1.25 + 2.0 = 3.25).
    let launch2 = slot.poll(1.25);
    assert!(!launch2.changed, "already Loading");
    let a2 = launch2.started_attempt().expect("attempt 2");
    assert_ne!(a2, a1);
    assert_eq!(launch2.wake_at(), Some(3.25));
    assert!(!slot.is_waiting_retry());
    assert_eq!(slot.retries_used(), 1);

    // Attempt 2 times out at 3.25 -> enters capped 400 ms backoff until 3.65.
    let t2 = slot.poll(3.25);
    assert!(!t2.changed);
    assert_eq!(t2.wake_at(), Some(3.65));
    assert!(slot.is_waiting_retry());
    assert_eq!(slot.retries_used(), 2);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // Poll at 3.65 launches final retry (attempt 3).
    let launch3 = slot.poll(3.65);
    let a3 = launch3.started_attempt().expect("attempt 3");
    assert_ne!(a3, a2);
    assert_eq!(slot.retries_used(), 2);

    // Attempt 3 fails -> retries exhausted -> transitions Loading -> Failed and wakes once!
    let f3 = slot.fail(a3, "net-final", 4.0);
    assert!(f3.changed);
    assert!(f3.cancels_wake());
    assert_eq!(slot.error(), Some(&LazyError::Load("net-final")));
    assert_eq!(slot.error().and_then(LazyError::as_load), Some(&"net-final"));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Manual retry resets the retry counter back to 0.
    let manual = slot.retry(5.0);
    assert!(manual.changed);
    let a4 = manual.started_attempt().expect("attempt 4");
    assert_eq!(slot.retries_used(), 0);
    let done = slot.resolve(a4, "ok");
    assert!(done.changed);
    assert_eq!(slot.value(), Some(&"ok"));
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
}

#[test]
fn zero_backoff_retries_immediately_and_dropping_slot_suppresses_late_wake() {
    let (waker, wakes) = counting_waker();
    let opts = LazyOptions::default()
        .with_deadline(None)
        .with_max_retries(1)
        .with_backoff(Duration::ZERO, Duration::ZERO);
    let mut slot: LazySlot<u32, &'static str> = LazySlot::with_waker(opts, waker);

    let a1 = slot.load(0.0).started_attempt().expect("attempt 1");
    let step = slot.fail(a1, "transient", 0.5);
    assert!(!step.changed);
    let a2 = step.started_attempt().expect("immediate retry starts attempt 2");
    assert_ne!(a2, a1);
    assert_eq!(slot.retries_used(), 1);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // Drop the slot while attempt 2 is in flight; completer must neither accept nor wake.
    let completer2 = slot.completer(a2);
    drop(slot);
    assert!(!completer2.is_current());
    assert!(!completer2.resolve(123));
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
}

#[test]
fn off_thread_completion_precedes_timeout_when_already_delivered() {
    let (waker, wakes) = counting_waker();
    let mut slot: LazySlot<u32, &'static str> = LazySlot::with_waker(
        LazyOptions::default().with_deadline(Some(Duration::from_secs(2))),
        waker,
    );

    let a1 = slot.load(0.0).started_attempt().expect("attempt 1");
    let c1 = slot.completer(a1);
    assert!(c1.resolve(77));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Even if poll() runs after the deadline, the already-delivered reply wins cleanly.
    let step = slot.poll(5.0);
    assert!(step.changed);
    assert!(step.cancels_wake());
    assert_eq!(slot.value(), Some(&77));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
}

#[test]
fn lazy_state_and_error_helpers_behave_consistently() {
    let ready: LazyState<u32, &str> = LazyState::Ready(10).map(|n| n * 2);
    assert_eq!(ready.as_ready(), Some(&20));
    assert_eq!(ready.as_failed(), None);

    let failed: LazyState<u32, String> = LazyState::<u32, &str>::Failed("boom").map_err(str::to_owned);
    assert_eq!(failed.as_failed().map(String::as_str), Some("boom"));
    assert_eq!(failed.as_ready(), None);

    let timeout: LazyError<&str> = LazyError::TimedOut;
    assert!(timeout.is_timeout());
    assert_eq!(timeout.to_string(), "lazy load timed out");
    assert_eq!(timeout.into_load(), None);

    let load_err = LazyError::Load("404");
    assert!(!load_err.is_timeout());
    assert_eq!(load_err.to_string(), "404");
    assert_eq!(load_err.into_load(), Some("404"));
}

#[test]
fn completer_is_atomic_one_shot_and_never_double_wakes() {
    let (waker, wakes) = counting_waker();
    let mut slot: LazySlot<u32, &'static str> = LazySlot::with_waker(
        LazyOptions::default().with_deadline(Some(Duration::from_secs(5))),
        waker,
    );

    let a1 = slot.load(0.0).started_attempt().expect("attempt 1");
    let c1 = slot.completer(a1);
    let c2 = slot.completer(a1);
    assert!(c1.is_current());
    assert!(c2.is_current());

    // First completer atomically disarms the active token before storing/waking.
    assert!(c1.resolve(10));
    assert!(!c2.is_current(), "second completer must immediately observe disarmed attempt");
    assert!(!c2.resolve(20), "second completer for same attempt must return false");
    assert_eq!(wakes.load(Ordering::SeqCst), 1, "must wake strictly once");

    // A completer minted after completion (before poll drains mailbox) is already disarmed,
    // and synchronous completion for the already-claimed attempt is also ignored.
    let c3 = slot.completer(a1);
    assert!(!c3.is_current());
    assert!(!c3.resolve(30));
    let sync_dup = slot.resolve(a1, 40);
    assert!(!sync_dup.changed);
    assert!(sync_dup.effects.is_empty());
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    let drained = slot.poll(1.0);
    assert!(drained.changed);
    assert!(drained.cancels_wake());
    assert_eq!(slot.value(), Some(&10));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Conversely, once synchronous resolve claims the attempt, an existing completer fails.
    let a2 = slot.reload(2.0).started_attempt().expect("attempt 2");
    let c_bg = slot.completer(a2);
    assert!(c_bg.is_current());
    let sync_win = slot.resolve(a2, 99);
    assert!(sync_win.changed);
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
    assert!(!c_bg.is_current());
    assert!(!c_bg.resolve(100));
    assert_eq!(slot.value(), Some(&99));
    assert_eq!(wakes.load(Ordering::SeqCst), 2);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn concurrent_completers_for_same_attempt_accept_and_wake_exactly_once() {
    use std::sync::Barrier;

    const THREADS: usize = 8;
    for round in 0..16u32 {
        let (waker, wakes) = counting_waker();
        let mut slot: LazySlot<usize, &'static str> = LazySlot::with_waker(
            LazyOptions::default().with_deadline(Some(Duration::from_secs(5))),
            waker,
        );
        let attempt = slot.load(f64::from(round)).started_attempt().expect("attempt");
        let barrier = Arc::new(Barrier::new(THREADS));
        let mut handles = Vec::with_capacity(THREADS);
        for idx in 0..THREADS {
            let completer = slot.completer(attempt);
            let gate = Arc::clone(&barrier);
            handles.push(std::thread::spawn(move || {
                gate.wait();
                (idx, completer.resolve(idx))
            }));
        }

        let mut winners = Vec::new();
        for handle in handles {
            let (idx, accepted) = handle.join().expect("completer thread panicked");
            if accepted {
                winners.push(idx);
            }
        }
        assert_eq!(winners.len(), 1, "exactly one concurrent completer may succeed");
        assert_eq!(wakes.load(Ordering::SeqCst), 1, "concurrent race must wake strictly once");

        let step = slot.poll(f64::from(round) + 0.5);
        assert!(step.changed);
        assert_eq!(slot.value(), Some(&winners[0]));
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
    }
}

#[test]
fn attempt_zero_sentinel_is_rejected_on_idle_inflight_and_dropped_slots() {
    let (waker, wakes) = counting_waker();
    let mut slot: LazySlot<u32, &'static str> = LazySlot::with_waker(
        LazyOptions::default().with_deadline(Some(Duration::from_secs(5))),
        waker,
    );

    // Idle slot has active_attempt == 0; Attempt(0) must never match it, and a completer
    // minted before an attempt starts stays permanently disarmed even once Attempt(1) launches.
    let c0_idle = slot.completer(Attempt(0));
    let c_future = slot.completer(Attempt(1));
    assert_eq!(c0_idle.attempt(), Attempt(0));
    assert!(!c0_idle.is_current());
    assert!(!c0_idle.resolve(1));
    assert!(!c_future.is_current());
    assert!(!slot.complete(Attempt(0), Ok(2), 0.0).changed);
    assert!(!slot.resolve(Attempt(0), 3).changed);
    assert!(!slot.fail(Attempt(0), "boom", 0.0).changed);
    assert!(!slot.poll(0.0).changed);
    assert!(slot.is_idle());
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // In-flight slot rejects Attempt(0) and pre-minted completers without disturbing the real attempt.
    let a1 = slot.load(0.0).started_attempt().expect("attempt 1");
    assert_eq!(a1, Attempt(1));
    assert_ne!(a1, Attempt(0));
    assert!(!c_future.is_current());
    assert!(!c_future.resolve(9));
    let c0_inflight = slot.completer(Attempt(0));
    assert!(!c0_inflight.is_current());
    assert!(!c0_inflight.resolve(4));
    assert!(slot.is_loading());
    assert_eq!(slot.active_attempt(), Some(a1));
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // Dropped slot sets active_attempt == 0; Attempt(0) must still be rejected.
    let c0_before_drop = slot.completer(Attempt(0));
    drop(slot);
    assert!(!c0_before_drop.is_current());
    assert!(!c0_before_drop.resolve(5));
    assert_eq!(wakes.load(Ordering::SeqCst), 0);
}

#[test]
fn monotonic_u64_attempts_skip_zero_and_never_alias_past_u32_wrap() {
    let mut counter = 0u64;
    assert_eq!(next_attempt(&mut counter), Attempt(1));

    let mut u32_edge = u64::from(u32::MAX);
    assert_eq!(next_attempt(&mut u32_edge), Attempt(1u64 << 32));
    assert_eq!(next_attempt(&mut u32_edge), Attempt((1u64 << 32) + 1));

    let mut u64_edge = u64::MAX;
    assert_eq!(next_attempt(&mut u64_edge), Attempt(1));

    // Past the 32-bit boundary, public Attempt IDs remain strictly monotonic 64-bit values, so
    // an older Attempt(1) never aliases Attempt((1 << 32) + 1) in completer/resolve/complete/fail.
    let (waker, wakes) = counting_waker();
    let mut slot: LazySlot<u32, &'static str> = LazySlot::with_waker(LazyOptions::default(), waker);
    let a1 = slot.load(0.0).started_attempt().expect("attempt 1");
    assert_eq!(a1, Attempt(1));
    let stale_c1 = slot.completer(a1);

    slot.next_gen = u64::from(u32::MAX);
    let a2 = slot.reload(1.0).started_attempt().expect("post-u32 attempt");
    assert_eq!(a2, Attempt(1u64 << 32));
    let a3 = slot.reload(1.0).started_attempt().expect("low-32-bits-one attempt");
    assert_eq!(a3, Attempt((1u64 << 32) + 1));
    assert_ne!(a3, a1);

    assert!(!stale_c1.is_current());
    assert!(!stale_c1.resolve(111));
    let late_c1 = slot.completer(a1);
    assert!(!late_c1.is_current());
    assert!(!late_c1.resolve(112));
    assert!(!slot.resolve(a1, 113).changed);
    assert!(!slot.complete(a1, Ok(114), 1.0).changed);
    assert!(!slot.fail(a1, "stale", 1.0).changed);
    assert!(slot.is_loading());
    assert_eq!(slot.active_attempt(), Some(a3));
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    let fresh_c3 = slot.completer(a3);
    assert!(fresh_c3.is_current());
    assert!(fresh_c3.resolve(222));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    let step = slot.poll(1.1);
    assert!(step.changed);
    assert_eq!(slot.value(), Some(&222));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
}

#[test]
fn backoff_reaches_max_past_shift_30_without_stalling_or_overflow() {
    let opts = LazyOptions::default()
        .with_backoff(Duration::from_nanos(1), Duration::from_secs(10));
    assert_eq!(opts.backoff_for(0), Duration::ZERO);
    assert_eq!(opts.backoff_for(1), Duration::from_nanos(1));
    assert_eq!(opts.backoff_for(31), Duration::from_nanos(1u64 << 30));
    assert_eq!(opts.backoff_for(32), Duration::from_nanos(1u64 << 31));
    assert_eq!(opts.backoff_for(34), Duration::from_nanos(1u64 << 33));
    assert_eq!(opts.backoff_for(35), Duration::from_secs(10));
    assert_eq!(opts.backoff_for(100), Duration::from_secs(10));
    assert_eq!(opts.backoff_for(u32::MAX), Duration::from_secs(10));

    let max_opts = LazyOptions::default()
        .with_backoff(Duration::from_nanos(1), Duration::MAX);
    assert_eq!(max_opts.backoff_for(u32::MAX), Duration::MAX);

    let clamped = LazyOptions::default()
        .with_backoff(Duration::from_secs(5), Duration::from_secs(1));
    assert_eq!(clamped.backoff_for(1), Duration::from_secs(1));
}

#[test]
fn lazy_slot_with_retry_if_stays_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<LazySlot<String, &'static str>>();
    assert_send_sync::<LazyCompleter<String, &'static str>>();
}

#[test]
fn retry_if_false_skips_backoff_for_sync_fail_and_wakes_once() {
    fn is_retryable(err: &&'static str) -> bool {
        *err != "stale"
    }

    let (waker, wakes) = counting_waker();
    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(10)))
        .with_max_retries(3)
        .with_backoff(Duration::from_millis(250), Duration::from_secs(2));
    let mut slot: LazySlot<u32, &'static str> =
        LazySlot::with_waker(opts, waker).with_retry_if(is_retryable);

    let a1 = slot.load(1.0).started_attempt().expect("attempt 1");
    assert_eq!(slot.next_wake_at(), Some(11.0));

    // Non-retryable error skips backoff, cancels deadline timer, and wakes once.
    let step = slot.fail(a1, "stale", 1.5);
    assert!(step.changed);
    assert!(step.cancels_wake());
    assert_eq!(step.wake_at(), None);
    assert_eq!(step.started_attempt(), None);
    assert!(!slot.is_waiting_retry());
    assert_eq!(slot.retries_used(), 0);
    assert_eq!(slot.error(), Some(&LazyError::Load("stale")));
    assert_eq!(slot.next_wake_at(), None);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Retryable error still enters exponential backoff while retries remain.
    let a2 = slot.retry(2.0).started_attempt().expect("attempt 2");
    let step2 = slot.fail(a2, "503", 2.5);
    assert!(!step2.changed);
    assert!(slot.is_loading());
    assert!(slot.is_waiting_retry());
    assert_eq!(slot.retries_used(), 1);
    assert_eq!(step2.wake_at(), Some(2.75));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // Clearing retry_if restores default retry behavior for previously rejected errors.
    slot.set_retry_if(None);
    let a3 = slot.poll(2.75).started_attempt().expect("attempt 3");
    let step3 = slot.fail(a3, "stale", 3.0);
    assert!(!step3.changed);
    assert!(slot.is_waiting_retry());
    assert_eq!(slot.retries_used(), 2);
    assert_eq!(step3.wake_at(), Some(3.5));
}

#[test]
fn retry_if_false_skips_backoff_for_off_thread_completer_reject_and_keeps_timeout_retryable() {
    fn is_retryable(err: &&'static str) -> bool {
        *err != "stale"
    }

    let (waker, wakes) = counting_waker();
    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(2)))
        .with_max_retries(2)
        .with_backoff(Duration::from_millis(500), Duration::from_secs(2));
    let mut slot: LazySlot<u32, &'static str> =
        LazySlot::with_waker(opts, waker).with_retry_if(is_retryable);

    // 1) Off-thread completer reject with predicate == false wakes once on deposit and settles
    //    immediately on poll without waking a second time or entering backoff.
    let a1 = slot.load(0.0).started_attempt().expect("attempt 1");
    let c1 = slot.completer(a1);
    assert!(c1.reject("stale"));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    let poll1 = slot.poll(0.5);
    assert!(poll1.changed);
    assert!(poll1.cancels_wake());
    assert!(!slot.is_waiting_retry());
    assert_eq!(slot.error(), Some(&LazyError::Load("stale")));
    assert_eq!(wakes.load(Ordering::SeqCst), 1);

    // 2) Off-thread completer reject with predicate == true enters backoff instead of failing.
    let a2 = slot.retry(1.0).started_attempt().expect("attempt 2");
    let c2 = slot.completer(a2);
    assert!(c2.reject("network"));
    assert_eq!(wakes.load(Ordering::SeqCst), 2);

    let poll2 = slot.poll(1.2);
    assert!(!poll2.changed);
    assert!(slot.is_loading());
    assert!(slot.is_waiting_retry());
    assert_eq!(slot.retries_used(), 1);
    assert_eq!(poll2.wake_at(), Some(1.7));

    // 3) Deadline timeout on the retried attempt remains retryable even with retry_if installed.
    let a3 = slot.poll(1.7).started_attempt().expect("attempt 3");
    assert_eq!(slot.active_attempt(), Some(a3));
    assert_eq!(slot.next_wake_at(), Some(3.7));
    let poll3 = slot.poll(3.7);
    assert!(!poll3.changed);
    assert!(slot.is_loading());
    assert!(slot.is_waiting_retry());
    assert_eq!(slot.retries_used(), 2);
    assert_eq!(poll3.wake_at(), Some(4.7));
}

#[test]
fn settled_attempt_tracks_terminal_settlement_across_backoff_retry_timeout_and_reset() {
    let opts = LazyOptions::default()
        .with_deadline(Some(Duration::from_secs(1)))
        .with_max_retries(1)
        .with_backoff(Duration::from_millis(250), Duration::from_secs(1));
    let mut slot: LazySlot<u32, &'static str> = LazySlot::new(opts);

    // Idle -> None.
    assert_eq!(slot.settled_attempt(), None);

    // Loading -> None.
    let a1 = slot.load(0.0).started_attempt().expect("attempt 1");
    assert_eq!(a1, Attempt(1));
    assert_eq!(slot.settled_attempt(), None);

    // Non-terminal failure entering backoff -> None.
    let backoff = slot.fail(a1, "transient", 0.2);
    assert!(!backoff.changed);
    assert!(slot.is_waiting_retry());
    assert_eq!(slot.settled_attempt(), None);

    // Automatic retry launches Attempt(2) -> still None while loading.
    let a2 = slot.poll(0.45).started_attempt().expect("attempt 2");
    assert_eq!(a2, Attempt(2));
    assert_eq!(slot.settled_attempt(), None);

    // Exhausted retries via deadline timeout -> terminal Failed records Some(Attempt(2)).
    let timed_out = slot.poll(1.45);
    assert!(timed_out.changed);
    assert_eq!(slot.error(), Some(&LazyError::TimedOut));
    assert_eq!(slot.settled_attempt(), Some(a2));

    // Manual retry clears settled_attempt back to None while Attempt(3) is in flight.
    let a3 = slot.retry(2.0).started_attempt().expect("attempt 3");
    assert_eq!(a3, Attempt(3));
    assert_eq!(slot.settled_attempt(), None);

    // Resolving Attempt(3) records Some(Attempt(3)).
    let resolved = slot.resolve(a3, 42);
    assert!(resolved.changed);
    assert_eq!(slot.value(), Some(&42));
    assert_eq!(slot.settled_attempt(), Some(a3));

    // Resetting clears settled_attempt back to None.
    let reset = slot.reset();
    assert!(reset.changed);
    assert!(slot.is_idle());
    assert_eq!(slot.settled_attempt(), None);

    // Direct 0-retry lifecycle: None -> Some(Attempt(4)) (Failed) -> None (retry) -> Some(Attempt(5)) (Ready).
    slot.set_options(LazyOptions::default().with_deadline(None).with_max_retries(0));
    let a4 = slot.load(3.0).started_attempt().expect("attempt 4");
    assert_eq!(slot.settled_attempt(), None);
    assert!(slot.fail(a4, "offline", 3.1).changed);
    assert_eq!(slot.settled_attempt(), Some(a4));

    let a5 = slot.retry(3.2).started_attempt().expect("attempt 5");
    assert_eq!(slot.settled_attempt(), None);
    assert!(slot.resolve(a5, 99).changed);
    assert_eq!(slot.settled_attempt(), Some(a5));
}
