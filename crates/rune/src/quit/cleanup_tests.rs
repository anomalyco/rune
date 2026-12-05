use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use crate::machine::{Attempt, Effects, Seq};
use crate::quit::{After, QuitReason};

use super::*;

fn effects(e: Effects<CleanupEffect>) -> Vec<CleanupEffect> {
    e.into_iter().collect()
}

fn assert_send_sync<T: Send + Sync>() {}

#[test]
fn quit_cleanup_token_is_send_sync_and_debug() {
    assert_send_sync::<QuitCleanup>();
    let barrier = CleanupBarrier::new(1, None);
    let token = barrier.tokens(1).pop().unwrap();
    assert!(format!("{token:?}").contains("pending: true"));
    token.finish();
    assert_eq!(barrier.remaining(), 0);
}

#[test]
fn barrier_wakes_once_when_last_token_finishes_or_drops() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    let barrier = CleanupBarrier::new(2, Some(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    })));
    let mut tokens = barrier.tokens(2);
    let t1 = tokens.pop().unwrap();
    let t2 = tokens.pop().unwrap();

    assert_eq!(barrier.remaining(), 2);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // Explicit finish on first token: still 1 pending, no wake yet.
    t1.finish();
    assert_eq!(barrier.remaining(), 1);
    assert_eq!(wakes.load(Ordering::SeqCst), 0);

    // Drop on second token: wakes exactly once and closes barrier.
    drop(t2);
    assert_eq!(barrier.remaining(), 0);
    assert_eq!(wakes.load(Ordering::SeqCst), 1);
    assert!(barrier.is_closed());
}

#[test]
fn barrier_completes_cleanly_when_worker_thread_panics() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    let barrier = CleanupBarrier::new(1, Some(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    })));
    let token = barrier.tokens(1).pop().unwrap();

    let handle = std::thread::spawn(move || {
        let _held = token;
        panic!("simulated worker failure during quit cleanup");
    });
    assert!(handle.join().is_err());

    assert_eq!(barrier.remaining(), 0, "unwinding must drop QuitCleanup and decrement barrier");
    assert_eq!(wakes.load(Ordering::SeqCst), 1, "unwinding last token must wake event loop");
}

#[test]
fn late_finish_and_drop_after_barrier_close_are_no_ops() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    let barrier = CleanupBarrier::new(2, Some(Arc::new(move || {
        w.fetch_add(1, Ordering::SeqCst);
    })));
    let mut tokens = barrier.tokens(2);
    let t1 = tokens.pop().unwrap();
    let t2 = tokens.pop().unwrap();

    // Deadline expiry or SessionEnd closes the barrier before workers finish.
    barrier.close();
    t1.finish();
    drop(t2);

    assert_eq!(barrier.remaining(), 0);
    assert_eq!(wakes.load(Ordering::SeqCst), 0, "late completions after close must not wake");
}

#[test]
fn zero_hooks_and_session_end_exit_immediately_without_waiting() {
    let t0 = crate::time::now();
    let mut seq = Seq::default();

    let mut state = CleanupState::Idle;
    assert_eq!(
        effects(step(
            &mut state,
            &mut seq,
            CleanupEvent::Start {
                hook_count: 0,
                timeout: Duration::from_secs(5),
                reason: QuitReason::User,
                after: After::Exit,
                terminate_open: false,
                now: t0,
            },
        )),
        vec![CleanupEffect::ExitNow { after: After::Exit, terminate_open: false }],
    );
    assert_eq!(state, CleanupState::Idle);
    assert!(!state.is_active());
    assert_eq!(state.deadline(), None);

    // QuitReason::SessionEnd skips cleanup even when hooks are registered.
    assert_eq!(
        effects(step(
            &mut state,
            &mut seq,
            CleanupEvent::Start {
                hook_count: 3,
                timeout: Duration::from_secs(10),
                reason: QuitReason::SessionEnd,
                after: After::Exit,
                terminate_open: true,
                now: t0,
            },
        )),
        vec![CleanupEffect::ExitNow { after: After::Exit, terminate_open: true }],
    );
    assert_eq!(state, CleanupState::Idle);
}

#[test]
fn synchronous_completion_inside_hook_exits_without_arming_deadline() {
    let t0 = crate::time::now();
    let mut seq = Seq::default();
    let mut state = CleanupState::Idle;

    let start_fx = effects(step(
        &mut state,
        &mut seq,
        CleanupEvent::Start {
            hook_count: 1,
            timeout: Duration::from_secs(5),
            reason: QuitReason::User,
            after: After::Exit,
            terminate_open: false,
            now: t0,
        },
    ));
    let attempt = match start_fx.as_slice() {
        [CleanupEffect::DispatchHooks { attempt }] => *attempt,
        other => panic!("expected DispatchHooks, got {other:?}"),
    };
    assert!(state.is_active());

    // Hook dropped/finished its token before returning: remaining == 0.
    let done_fx = effects(step(
        &mut state,
        &mut seq,
        CleanupEvent::HooksDispatched { attempt, remaining: 0, now: t0 },
    ));
    assert_eq!(
        done_fx,
        vec![
            CleanupEffect::CloseBarrier,
            CleanupEffect::ExitNow { after: After::Exit, terminate_open: false },
        ],
    );
    assert_eq!(state.outcome(), Some(CleanupOutcome::Completed));
    assert!(!state.is_active());
    assert_eq!(state.deadline(), None);
}

#[test]
fn zero_timeout_with_pending_token_times_out_immediately() {
    let t0 = crate::time::now();
    let mut seq = Seq::default();
    let mut state = CleanupState::Idle;

    let _ = step(
        &mut state,
        &mut seq,
        CleanupEvent::Start {
            hook_count: 1,
            timeout: Duration::ZERO,
            reason: QuitReason::User,
            after: After::Exit,
            terminate_open: true,
            now: t0,
        },
    );
    let attempt = seq.current();
    let done_fx = effects(step(
        &mut state,
        &mut seq,
        CleanupEvent::HooksDispatched { attempt, remaining: 1, now: t0 },
    ));
    assert_eq!(
        done_fx,
        vec![
            CleanupEffect::CloseBarrier,
            CleanupEffect::ExitNow { after: After::Exit, terminate_open: true },
        ],
    );
    assert_eq!(state.outcome(), Some(CleanupOutcome::TimedOut));
}

#[test]
fn waiting_exits_when_last_token_completes_before_deadline() {
    let t0 = crate::time::now();
    let timeout = Duration::from_secs(5);
    let mut seq = Seq::default();
    let mut state = CleanupState::Idle;

    let _ = step(
        &mut state,
        &mut seq,
        CleanupEvent::Start {
            hook_count: 2,
            timeout,
            reason: QuitReason::User,
            after: After::Exit,
            terminate_open: false,
            now: t0,
        },
    );
    let attempt = seq.current();
    let arm_fx = effects(step(
        &mut state,
        &mut seq,
        CleanupEvent::HooksDispatched { attempt, remaining: 2, now: t0 },
    ));
    assert_eq!(arm_fx, vec![CleanupEffect::ArmDeadline { deadline: t0 + timeout }]);
    assert_eq!(state.deadline(), Some(t0 + timeout));

    // Stale attempt answer is ignored.
    assert!(effects(step(
        &mut state,
        &mut seq,
        CleanupEvent::HooksDispatched { attempt: Attempt(999), remaining: 0, now: t0 },
    )).is_empty());

    // Early tick before deadline and partial completion keep waiting.
    assert!(effects(step(&mut state, &mut seq, CleanupEvent::Tick { now: t0 + Duration::from_secs(2) })).is_empty());
    assert!(effects(step(&mut state, &mut seq, CleanupEvent::CheckTokens { remaining: 1 })).is_empty());
    assert!(state.is_active());

    // Last token finishes before deadline -> immediate exit.
    assert_eq!(
        effects(step(&mut state, &mut seq, CleanupEvent::CheckTokens { remaining: 0 })),
        vec![
            CleanupEffect::CloseBarrier,
            CleanupEffect::ExitNow { after: After::Exit, terminate_open: false },
        ],
    );
    assert_eq!(state.outcome(), Some(CleanupOutcome::Completed));

    // Subsequent tick or duplicate CheckTokens are no-ops.
    assert!(effects(step(&mut state, &mut seq, CleanupEvent::Tick { now: t0 + Duration::from_secs(10) })).is_empty());
    assert!(effects(step(&mut state, &mut seq, CleanupEvent::CheckTokens { remaining: 0 })).is_empty());
}

#[test]
fn deadline_expiry_exits_and_repeated_quits_do_not_extend_deadline_or_rerun_hooks() {
    let t0 = crate::time::now();
    let initial_timeout = Duration::from_secs(4);
    let expected_deadline = t0 + initial_timeout;
    let mut seq = Seq::default();
    let mut state = CleanupState::Idle;

    let _ = step(
        &mut state,
        &mut seq,
        CleanupEvent::Start {
            hook_count: 1,
            timeout: initial_timeout,
            reason: QuitReason::User,
            after: After::Exit,
            terminate_open: false,
            now: t0,
        },
    );
    // Re-entrant Start during Starting must not re-dispatch hooks or change deadline.
    assert!(effects(step(
        &mut state,
        &mut seq,
        CleanupEvent::Start {
            hook_count: 1,
            timeout: Duration::from_secs(30),
            reason: QuitReason::User,
            after: After::Exit,
            terminate_open: false,
            now: t0 + Duration::from_secs(1),
        },
    )).is_empty());

    let attempt = seq.current();
    let _ = step(
        &mut state,
        &mut seq,
        CleanupEvent::HooksDispatched { attempt, remaining: 1, now: t0 },
    );
    assert_eq!(state.deadline(), Some(expected_deadline));

    // Repeated quit during Waiting with longer timeout & Relaunch upgrades `after` only.
    assert!(effects(step(
        &mut state,
        &mut seq,
        CleanupEvent::Start {
            hook_count: 1,
            timeout: Duration::from_secs(60),
            reason: QuitReason::User,
            after: After::Relaunch,
            terminate_open: false,
            now: t0 + Duration::from_secs(3),
        },
    )).is_empty());
    assert_eq!(state.deadline(), Some(expected_deadline), "deadline must never be extended");

    // Still before original deadline -> keep waiting.
    assert!(effects(step(&mut state, &mut seq, CleanupEvent::Tick { now: expected_deadline - Duration::from_millis(1) })).is_empty());

    // Exact deadline -> TimedOut with upgraded Relaunch.
    assert_eq!(
        effects(step(&mut state, &mut seq, CleanupEvent::Tick { now: expected_deadline })),
        vec![
            CleanupEffect::CloseBarrier,
            CleanupEffect::ExitNow { after: After::Relaunch, terminate_open: false },
        ],
    );
    assert_eq!(state.outcome(), Some(CleanupOutcome::TimedOut));
}

#[test]
fn session_end_cuts_active_cleanup_short_immediately() {
    let t0 = crate::time::now();
    let mut seq = Seq::default();
    let mut state = CleanupState::Idle;

    let _ = step(
        &mut state,
        &mut seq,
        CleanupEvent::Start {
            hook_count: 2,
            timeout: Duration::from_secs(30),
            reason: QuitReason::User,
            after: After::Exit,
            terminate_open: false,
            now: t0,
        },
    );
    let attempt = seq.current();
    let _ = step(
        &mut state,
        &mut seq,
        CleanupEvent::HooksDispatched { attempt, remaining: 2, now: t0 },
    );
    assert!(state.is_active());

    // Explicit SessionEnd event aborts immediately.
    assert_eq!(
        effects(step(&mut state, &mut seq, CleanupEvent::SessionEnd)),
        vec![
            CleanupEffect::CloseBarrier,
            CleanupEffect::ExitNow { after: After::Exit, terminate_open: true },
        ],
    );
    assert_eq!(state.outcome(), Some(CleanupOutcome::SessionEnd));
    assert!(!state.is_active());

    // Also via Start { reason: SessionEnd } while Waiting.
    let mut state2 = CleanupState::Idle;
    let _ = step(
        &mut state2,
        &mut seq,
        CleanupEvent::Start {
            hook_count: 1,
            timeout: Duration::from_secs(30),
            reason: QuitReason::User,
            after: After::Exit,
            terminate_open: false,
            now: t0,
        },
    );
    let attempt2 = seq.current();
    let _ = step(
        &mut state2,
        &mut seq,
        CleanupEvent::HooksDispatched { attempt: attempt2, remaining: 1, now: t0 },
    );
    assert_eq!(
        effects(step(
            &mut state2,
            &mut seq,
            CleanupEvent::Start {
                hook_count: 1,
                timeout: Duration::from_secs(30),
                reason: QuitReason::SessionEnd,
                after: After::Exit,
                terminate_open: false,
                now: t0 + Duration::from_secs(1),
            },
        )),
        vec![
            CleanupEffect::CloseBarrier,
            CleanupEffect::ExitNow { after: After::Exit, terminate_open: true },
        ],
    );
    assert_eq!(state2.outcome(), Some(CleanupOutcome::SessionEnd));
}

#[test]
fn compute_deadline_handles_duration_max_without_panicking_or_expiring_now() {
    let t0 = crate::time::now();
    let deadline = compute_deadline(t0, Duration::MAX);
    assert!(deadline > t0, "extreme timeout must clamp to a future instant instead of panicking or expiring immediately");
}