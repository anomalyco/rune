use std::time::Duration;

use crate::machine::Attempt;
use crate::time::{Instant, now};

use super::pacing::{Effect, Event, FALLBACK_PERIOD, Pacer, State, WATCHDOG_TIMEOUT};

fn collect(pacer: &mut Pacer, event: Event) -> Vec<Effect> {
    pacer.step(event).into_iter().collect()
}

fn expect_timer(effects: &[Effect]) -> (Attempt, Duration) {
    match effects {
        [Effect::ScheduleTimer { attempt, delay }] => (*attempt, *delay),
        other => panic!("expected single ScheduleTimer effect, got {other:?}"),
    }
}

fn expect_timer_then_tick(effects: &[Effect]) -> (Attempt, Duration) {
    match effects {
        [Effect::ScheduleTimer { attempt, delay }, Effect::DeliverTick] => (*attempt, *delay),
        other => panic!("expected [ScheduleTimer, DeliverTick], got {other:?}"),
    }
}

fn t(base: Instant, dur: Duration) -> Instant {
    base + dur
}

#[test]
fn watchdog_arms_on_resume_and_falls_back_to_chained_60hz_after_timeout() {
    let t0 = now();
    let mut p = Pacer::default();
    assert_eq!(p.state, State::Paused);

    let fx = collect(&mut p, Event::Resume { now: t0 });
    let (a1, d1) = expect_timer(&fx);
    assert_eq!(d1, WATCHDOG_TIMEOUT);
    assert_eq!(
        p.state,
        State::Watching {
            attempt: a1,
            due: t(t0, WATCHDOG_TIMEOUT),
        }
    );

    // Watchdog expires after 250 ms with zero CADisplayLink callbacks: enter 60 Hz fallback and
    // arm the next timer before delivering the tick.
    let t1 = t(t0, WATCHDOG_TIMEOUT);
    let fx = collect(&mut p, Event::TimerFired { attempt: a1, now: t1 });
    let (a2, d2) = expect_timer_then_tick(&fx);
    assert_ne!(a1, a2);
    assert_eq!(d2, FALLBACK_PERIOD);
    assert_eq!(
        p.state,
        State::Fallback {
            attempt: a2,
            due: t(t1, FALLBACK_PERIOD),
        }
    );

    // Subsequent on-time ticks chain cleanly at 60 Hz.
    let t2 = t(t1, FALLBACK_PERIOD);
    let fx = collect(&mut p, Event::TimerFired { attempt: a2, now: t2 });
    let (a3, d3) = expect_timer_then_tick(&fx);
    assert_ne!(a2, a3);
    assert_eq!(d3, FALLBACK_PERIOD);
    assert_eq!(
        p.state,
        State::Fallback {
            attempt: a3,
            due: t(t2, FALLBACK_PERIOD),
        }
    );
}

#[test]
fn native_tick_during_watchdog_yields_to_cadisplaylink_and_ignores_stale_watchdog() {
    let t0 = now();
    let mut p = Pacer::default();

    let (a1, _) = expect_timer(&collect(&mut p, Event::Resume { now: t0 }));
    assert!(collect(&mut p, Event::NativeTick).is_empty());
    assert_eq!(p.state, State::NativeRunning);

    // The already-scheduled watchdog timer firing later must do nothing.
    assert!(
        collect(
            &mut p,
            Event::TimerFired {
                attempt: a1,
                now: t(t0, WATCHDOG_TIMEOUT),
            },
        )
        .is_empty()
    );
    assert_eq!(p.state, State::NativeRunning);

    // Future pause/resume cycles stay on native CADisplayLink without arming watchdog timers.
    assert!(collect(&mut p, Event::Pause).is_empty());
    assert_eq!(p.state, State::NativePaused);
    assert!(
        collect(
            &mut p,
            Event::Resume {
                now: t(t0, Duration::from_secs(1)),
            },
        )
        .is_empty()
    );
    assert_eq!(p.state, State::NativeRunning);
}

#[test]
fn native_tick_during_fallback_yields_immediately_back_to_cadisplaylink() {
    let t0 = now();
    let mut p = Pacer::default();

    let (a1, _) = expect_timer(&collect(&mut p, Event::Resume { now: t0 }));
    let t1 = t(t0, WATCHDOG_TIMEOUT);
    let (a2, _) = expect_timer_then_tick(&collect(&mut p, Event::TimerFired { attempt: a1, now: t1 }));
    assert!(matches!(p.state, State::Fallback { .. }));

    // A real CADisplayLink callback arrives while fallback is active: switch back to native.
    assert!(collect(&mut p, Event::NativeTick).is_empty());
    assert_eq!(p.state, State::NativeRunning);

    // The in-flight fallback timer becomes a no-op.
    assert!(
        collect(
            &mut p,
            Event::TimerFired {
                attempt: a2,
                now: t(t1, FALLBACK_PERIOD),
            },
        )
        .is_empty()
    );
    assert_eq!(p.state, State::NativeRunning);
}

#[test]
fn short_pause_resume_preserves_next_60hz_deadline_and_rejects_stale_timer() {
    let t0 = now();
    let mut p = Pacer::default();

    let (a1, _) = expect_timer(&collect(&mut p, Event::Resume { now: t0 }));
    let t1 = t(t0, WATCHDOG_TIMEOUT);
    let (a2, _) = expect_timer_then_tick(&collect(&mut p, Event::TimerFired { attempt: a1, now: t1 }));
    let expected_due = t(t1, FALLBACK_PERIOD);

    // Frame settled idle 2 ms later and paused the link.
    assert!(collect(&mut p, Event::Pause).is_empty());
    assert_eq!(p.state, State::FallbackPaused { next_due: expected_due });

    // Resuming 5 ms after the previous tick (before expected_due) preserves the 60 Hz deadline
    // instead of bursting early or waiting another 250 ms.
    let resume_at = t(t1, Duration::from_millis(5));
    let (a3, delay) = expect_timer(&collect(&mut p, Event::Resume { now: resume_at }));
    assert_ne!(a2, a3);
    assert_eq!(delay, expected_due.saturating_duration_since(resume_at));
    assert_eq!(
        p.state,
        State::Fallback {
            attempt: a3,
            due: expected_due,
        }
    );

    // Stale timer from before the pause is ignored; only the fresh attempt fires.
    assert!(
        collect(
            &mut p,
            Event::TimerFired {
                attempt: a2,
                now: expected_due,
            },
        )
        .is_empty()
    );
    let (a4, d4) = expect_timer_then_tick(&collect(
        &mut p,
        Event::TimerFired {
            attempt: a3,
            now: expected_due,
        },
    ));
    assert_ne!(a3, a4);
    assert_eq!(d4, FALLBACK_PERIOD);
}

#[test]
fn long_pause_resume_schedules_immediate_turn_without_rewaiting_watchdog() {
    let t0 = now();
    let mut p = Pacer::default();

    let (a1, _) = expect_timer(&collect(&mut p, Event::Resume { now: t0 }));
    let t1 = t(t0, WATCHDOG_TIMEOUT);
    let (a2, _) = expect_timer_then_tick(&collect(&mut p, Event::TimerFired { attempt: a1, now: t1 }));
    assert!(collect(&mut p, Event::Pause).is_empty());

    // Stale fallback timer fires while paused and is ignored (0% CPU at rest).
    assert!(
        collect(
            &mut p,
            Event::TimerFired {
                attempt: a2,
                now: t(t1, FALLBACK_PERIOD),
            },
        )
        .is_empty()
    );

    // After a long idle, resuming schedules immediately (Duration::ZERO) rather than waiting
    // another 250 ms, then chains back to 60 Hz on delivery.
    let resume_at = t(t1, Duration::from_secs(2));
    let (a3, delay) = expect_timer(&collect(&mut p, Event::Resume { now: resume_at }));
    assert_eq!(delay, Duration::ZERO);
    let (a4, d4) = expect_timer_then_tick(&collect(
        &mut p,
        Event::TimerFired {
            attempt: a3,
            now: resume_at,
        },
    ));
    assert_ne!(a3, a4);
    assert_eq!(d4, FALLBACK_PERIOD);
}

#[test]
fn pause_during_watchdog_cancels_pending_timer_and_rearms_fresh_window() {
    let t0 = now();
    let mut p = Pacer::default();

    let (a1, _) = expect_timer(&collect(&mut p, Event::Resume { now: t0 }));
    assert!(collect(&mut p, Event::Pause).is_empty());
    assert_eq!(p.state, State::Paused);

    // Old watchdog timer firing after pause is ignored.
    assert!(
        collect(
            &mut p,
            Event::TimerFired {
                attempt: a1,
                now: t(t0, WATCHDOG_TIMEOUT),
            },
        )
        .is_empty()
    );

    // Resuming starts a fresh 250 ms watchdog window.
    let t_resume = t(t0, Duration::from_millis(100));
    let (a2, delay) = expect_timer(&collect(&mut p, Event::Resume { now: t_resume }));
    assert_ne!(a1, a2);
    assert_eq!(delay, WATCHDOG_TIMEOUT);
    assert_eq!(
        p.state,
        State::Watching {
            attempt: a2,
            due: t(t_resume, WATCHDOG_TIMEOUT),
        }
    );
}

#[test]
fn panicking_frame_keeps_next_60hz_tick_armed_like_cadisplaylink() {
    let t0 = now();
    let mut p = Pacer::default();

    let (a1, _) = expect_timer(&collect(&mut p, Event::Resume { now: t0 }));
    let t1 = t(t0, WATCHDOG_TIMEOUT);
    // ScheduleTimer precedes DeliverTick, so even if the frame panics during DeliverTick (and
    // never reports FrameDone / Pause), a2 is already queued and remains armed.
    let fx = collect(&mut p, Event::TimerFired { attempt: a1, now: t1 });
    let (a2, _) = expect_timer_then_tick(&fx);

    // Next 60 Hz tick arrives after the unwound frame and drives the following frame cleanly.
    let t2 = t(t1, FALLBACK_PERIOD);
    let (a3, delay) = expect_timer_then_tick(&collect(
        &mut p,
        Event::TimerFired {
            attempt: a2,
            now: t2,
        },
    ));
    assert_ne!(a2, a3);
    assert_eq!(delay, FALLBACK_PERIOD);
}

#[test]
fn chained_deadlines_absorb_small_jitter_avoid_catchup_bursts_and_guard_early_wakes() {
    let t0 = now();
    let mut p = Pacer::default();

    let (a1, _) = expect_timer(&collect(&mut p, Event::Resume { now: t0 }));

    // Early wake during Watching re-arms for the remaining time without delivering a tick.
    let early = t(t0, Duration::from_millis(200));
    let (a2, rem) = expect_timer(&collect(&mut p, Event::TimerFired { attempt: a1, now: early }));
    assert_eq!(rem, Duration::from_millis(50));
    // Stale a1 ignored.
    assert!(
        collect(
            &mut p,
            Event::TimerFired {
                attempt: a1,
                now: t(t0, WATCHDOG_TIMEOUT),
            },
        )
        .is_empty()
    );

    // Slightly late by 5 ms (< FALLBACK_PERIOD): next deadline stays phase-locked to due + period.
    let slightly_late = t(t0, WATCHDOG_TIMEOUT + Duration::from_millis(5));
    let (a3, d3) = expect_timer_then_tick(&collect(
        &mut p,
        Event::TimerFired {
            attempt: a2,
            now: slightly_late,
        },
    ));
    assert_eq!(d3, FALLBACK_PERIOD - Duration::from_millis(5));

    // Early wake during Fallback re-arms without delivering a tick early.
    let fallback_due = t(t0, WATCHDOG_TIMEOUT + FALLBACK_PERIOD);
    let early_fb = fallback_due - Duration::from_millis(2);
    let (a4, rem_fb) = expect_timer(&collect(&mut p, Event::TimerFired { attempt: a3, now: early_fb }));
    assert_eq!(rem_fb, Duration::from_millis(2));

    // Heavy main-thread stall (100 ms past due): advances from `now + FALLBACK_PERIOD` instead of
    // bursting catch-up frames at Duration::ZERO.
    let stalled = fallback_due + Duration::from_millis(100);
    let (_a5, d5) = expect_timer_then_tick(&collect(
        &mut p,
        Event::TimerFired {
            attempt: a4,
            now: stalled,
        },
    ));
    assert_eq!(d5, FALLBACK_PERIOD);
}

#[test]
fn idempotent_calls_paused_native_tick_and_terminal_invalidation() {
    let t0 = now();
    let mut p = Pacer::default();

    // Redundant Pause while already Paused is a no-op.
    assert!(collect(&mut p, Event::Pause).is_empty());

    // Redundant Resume while Watching keeps the original watchdog without rescheduling.
    let (a1, _) = expect_timer(&collect(&mut p, Event::Resume { now: t0 }));
    assert!(
        collect(
            &mut p,
            Event::Resume {
                now: t(t0, Duration::from_millis(100)),
            },
        )
        .is_empty()
    );
    assert_eq!(
        p.state,
        State::Watching {
            attempt: a1,
            due: t(t0, WATCHDOG_TIMEOUT),
        }
    );

    // Entering Fallback and calling Resume again is also a no-op.
    let t1 = t(t0, WATCHDOG_TIMEOUT);
    let (a2, _) = expect_timer_then_tick(&collect(&mut p, Event::TimerFired { attempt: a1, now: t1 }));
    assert!(collect(&mut p, Event::Resume { now: t1 }).is_empty());

    // NativeTick arriving while FallbackPaused transitions to NativePaused without starting timers.
    assert!(collect(&mut p, Event::Pause).is_empty());
    assert!(collect(&mut p, Event::NativeTick).is_empty());
    assert_eq!(p.state, State::NativePaused);

    // Invalidate is terminal and suppresses all subsequent events.
    assert!(collect(&mut p, Event::Invalidate).is_empty());
    assert_eq!(p.state, State::Invalidated);
    assert!(collect(&mut p, Event::Resume { now: t1 }).is_empty());
    assert!(collect(&mut p, Event::Pause).is_empty());
    assert!(collect(&mut p, Event::NativeTick).is_empty());
    assert!(collect(&mut p, Event::TimerFired { attempt: a2, now: t1 }).is_empty());
    assert!(collect(&mut p, Event::Invalidate).is_empty());
}