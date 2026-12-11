use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::{LazyError, LazyOptions, LazySlot, LazyState};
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