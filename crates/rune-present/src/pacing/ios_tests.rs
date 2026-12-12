use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_core::diagnostic::{Diagnostic, DiagnosticCode, DiagnosticSeverity, DiagnosticSubsystem, tap_diagnostics};
use rune_core::machine::Attempt;
use rune_core::time::{Instant, now};

use super::{
    Effect, Event, FALLBACK_PERIOD, MAX_TARGET_LEAD_SECS, MAX_TOUCH_AGE_SECS, Pacer, State,
    TargetPacer, TargetPhase, WATCHDOG_TIMEOUT, WatchdogReason, WatchdogReport,
    resolve_display_link_target, touch_instant, touch_to_frame_latency,
};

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
        [
            Effect::ScheduleTimer { attempt, delay },
            Effect::DeliverTick,
        ] => (*attempt, *delay),
        other => panic!("expected [ScheduleTimer, DeliverTick], got {other:?}"),
    }
}

fn expect_watchdog_trip(effects: &[Effect]) -> (Attempt, Duration, WatchdogReport) {
    match effects {
        [
            Effect::ScheduleTimer { attempt, delay },
            Effect::WatchdogTripped(report),
            Effect::DeliverTick,
        ] => (*attempt, *delay, *report),
        other => panic!("expected [ScheduleTimer, WatchdogTripped, DeliverTick], got {other:?}"),
    }
}

fn t(base: Instant, dur: Duration) -> Instant {
    base + dur
}

fn micros(d: Duration) -> i64 {
    d.as_micros() as i64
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
            armed_at: t0,
            due: t(t0, WATCHDOG_TIMEOUT),
            reason: WatchdogReason::InitialStart,
        }
    );

    // Watchdog expires after 250 ms with zero CADisplayLink callbacks: enter 60 Hz fallback,
    // arm the next timer first, report the watchdog trip, and deliver the tick.
    let t1 = t(t0, WATCHDOG_TIMEOUT);
    let fx = collect(
        &mut p,
        Event::TimerFired {
            attempt: a1,
            now: t1,
        },
    );
    let (a2, d2, report) = expect_watchdog_trip(&fx);
    assert_eq!(report.reason, WatchdogReason::InitialStart);
    assert_eq!(report.attempt, a1);
    assert_eq!(report.timeout, WATCHDOG_TIMEOUT);
    assert_eq!(report.elapsed, WATCHDOG_TIMEOUT);
    assert!(!report.had_native_tick);
    assert_eq!(report.trip_count, 1);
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
    let fx = collect(
        &mut p,
        Event::TimerFired {
            attempt: a2,
            now: t2,
        },
    );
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
    let (a2, _, _) = expect_watchdog_trip(&collect(
        &mut p,
        Event::TimerFired {
            attempt: a1,
            now: t1,
        },
    ));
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
    let (a2, _, _) = expect_watchdog_trip(&collect(
        &mut p,
        Event::TimerFired {
            attempt: a1,
            now: t1,
        },
    ));
    let expected_due = t(t1, FALLBACK_PERIOD);

    // Frame settled idle 2 ms later and paused the link.
    assert!(collect(&mut p, Event::Pause).is_empty());
    assert_eq!(
        p.state,
        State::FallbackPaused {
            next_due: expected_due
        }
    );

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
    let (a2, _, _) = expect_watchdog_trip(&collect(
        &mut p,
        Event::TimerFired {
            attempt: a1,
            now: t1,
        },
    ));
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
            armed_at: t_resume,
            due: t(t_resume, WATCHDOG_TIMEOUT),
            reason: WatchdogReason::InitialStart,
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
    let fx = collect(
        &mut p,
        Event::TimerFired {
            attempt: a1,
            now: t1,
        },
    );
    let (a2, _, _) = expect_watchdog_trip(&fx);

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
    let (a2, rem) = expect_timer(&collect(
        &mut p,
        Event::TimerFired {
            attempt: a1,
            now: early,
        },
    ));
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
    let (a3, d3, report) = expect_watchdog_trip(&collect(
        &mut p,
        Event::TimerFired {
            attempt: a2,
            now: slightly_late,
        },
    ));
    assert_eq!(report.elapsed, WATCHDOG_TIMEOUT + Duration::from_millis(5));
    assert_eq!(d3, FALLBACK_PERIOD - Duration::from_millis(5));

    // Early wake during Fallback re-arms without delivering a tick early.
    let fallback_due = t(t0, WATCHDOG_TIMEOUT + FALLBACK_PERIOD);
    let early_fb = fallback_due - Duration::from_millis(2);
    let (a4, rem_fb) = expect_timer(&collect(
        &mut p,
        Event::TimerFired {
            attempt: a3,
            now: early_fb,
        },
    ));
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
            armed_at: t0,
            due: t(t0, WATCHDOG_TIMEOUT),
            reason: WatchdogReason::InitialStart,
        }
    );

    // Entering Fallback and calling Resume again is also a no-op.
    let t1 = t(t0, WATCHDOG_TIMEOUT);
    let (a2, _, _) = expect_watchdog_trip(&collect(
        &mut p,
        Event::TimerFired {
            attempt: a1,
            now: t1,
        },
    ));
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
    assert!(
        collect(
            &mut p,
            Event::TimerFired {
                attempt: a2,
                now: t1
            }
        )
        .is_empty()
    );
    assert!(collect(&mut p, Event::Invalidate).is_empty());
}

#[test]
fn steady_120hz_pacing_cancels_callback_jitter_and_preserves_exact_cadence() {
    let base = now();
    let media_base = 1_000.0;
    let period = 1.0 / 120.0; // 8.333333 ms

    // Simulated main-thread callback jitter (early and late callbacks in seconds).
    let jitters = [0.0, 0.000_45, -0.000_30, 0.001_10, -0.000_20, 0.000_05];
    let mut pacer = TargetPacer::default();
    let mut targets = Vec::new();

    for (frame, &jitter) in jitters.iter().enumerate() {
        let elapsed = frame as f64 * period + jitter;
        let tick_now = base + Duration::from_secs_f64(elapsed.max(0.0));
        let media_now = media_base + elapsed.max(0.0);
        let target_ts = media_base + (frame as f64 + 1.0) * period;

        let paced = pacer.next_target(tick_now, media_now, Some(target_ts));
        assert!(paced.from_display_link);
        targets.push(paced.target);
    }

    for pair in targets.windows(2) {
        let dt_us = micros(pair[1].duration_since(pair[0]));
        let expected_us = (period * 1_000_000.0).round() as i64;
        assert!(
            (dt_us - expected_us).abs() <= 2,
            "120 Hz target delta should stay locked at ~{expected_us} us despite callback jitter, got {dt_us} us"
        );
    }
}

#[test]
fn wrap_and_jump_clamping_keep_targets_bounded_and_monotonic() {
    let base = now();
    let mut pacer = TargetPacer::default();

    // Frame 1: normal 60 Hz frame.
    let f1 = pacer.next_target(base, 500.0, Some(500.0 + 1.0 / 60.0));
    assert!(f1.from_display_link);
    assert_eq!(f1.target, base + Duration::from_secs_f64(1.0 / 60.0));

    // Frame 2: bogus huge forward jump (+30 s) must clamp to MAX_TARGET_LEAD_SECS ahead of now.
    let t2 = base + Duration::from_millis(16);
    let f2 = pacer.next_target(t2, 500.016, Some(530.016));
    assert!(f2.from_display_link);
    assert_eq!(
        f2.target,
        t2 + Duration::from_secs_f64(MAX_TARGET_LEAD_SECS)
    );

    // Frame 3: clock wrap / backward targetTimestamp must never regress below f2.target.
    let t3 = base + Duration::from_millis(32);
    let f3 = pacer.next_target(t3, 500.032, Some(1.0));
    assert!(f3.from_display_link);
    assert_eq!(
        f3.target, f2.target,
        "backward wrap must clamp monotonically to previous target"
    );

    // Frame 4: non-finite / zero targetTimestamp falls back to now, still clamped monotonically.
    let t4 = base + Duration::from_millis(48);
    let f4_nan = pacer.next_target(t4, 500.048, Some(f64::NAN));
    assert!(!f4_nan.from_display_link);
    assert_eq!(f4_nan.target, f2.target);

    let f4_inf = pacer.next_target(t4, 500.048, Some(f64::INFINITY));
    assert!(!f4_inf.from_display_link);
    assert_eq!(f4_inf.target, f2.target);

    let f4_zero = pacer.next_target(t4, 500.048, Some(0.0));
    assert!(!f4_zero.from_display_link);
    assert_eq!(f4_zero.target, f2.target);

    // Frame 5: once wall time catches up past the clamped future target, pacing resumes cleanly.
    let t5 = base + Duration::from_millis(200);
    let f5 = pacer.next_target(t5, 500.200, Some(500.208));
    assert!(f5.from_display_link);
    assert_eq!(f5.target, t5 + Duration::from_millis(8));
    assert!(f5.target > f2.target);
}

#[test]
fn target_pacer_pause_resume_and_fallback_timer_ticks_stay_monotonic() {
    let base = now();
    let mut pacer = TargetPacer::default();
    assert_eq!(pacer.phase(), TargetPhase::Idle);
    assert_eq!(pacer.last_target(), None);

    // Pausing before any frame stays Idle.
    pacer.pause();
    assert_eq!(pacer.phase(), TargetPhase::Idle);

    // First paced frame targets base + 16.67 ms.
    let f1 = pacer.next_target(base, 10.0, Some(10.0 + 1.0 / 60.0));
    assert!(matches!(
        pacer.phase(),
        TargetPhase::Active {
            last_media: Some(_),
            ..
        }
    ));

    // Pause transitions to Paused while retaining last_target.
    pacer.pause();
    assert_eq!(
        pacer.phase(),
        TargetPhase::Paused {
            last_target: f1.target
        }
    );

    // Quick resume 4 ms later with a fallback timer tick (target_timestamp = None) must not step
    // backwards earlier than f1.target.
    let t_quick = base + Duration::from_millis(4);
    let f2 = pacer.next_target(t_quick, 10.004, None);
    assert!(!f2.from_display_link);
    assert_eq!(f2.target, f1.target);
    assert_eq!(
        pacer.phase(),
        TargetPhase::Active {
            last_target: f1.target,
            last_media: None
        }
    );

    // Next fallback tick 20 ms after base advances cleanly to now.
    let t_fb = base + Duration::from_millis(20);
    let f3 = pacer.next_target(t_fb, 10.020, None);
    assert!(!f3.from_display_link);
    assert_eq!(f3.target, t_fb);

    // Long pause (e.g. backgrounded for 10 seconds) then resume on CADisplayLink jumps cleanly
    // to the new display target.
    pacer.pause();
    let t_long = base + Duration::from_secs(10);
    let f4 = pacer.next_target(t_long, 20.0, Some(20.008));
    assert!(f4.from_display_link);
    assert_eq!(f4.target, t_long + Duration::from_millis(8));
    assert_eq!(pacer.last_target(), Some(f4.target));
}

#[test]
fn resolve_display_link_target_prefers_target_timestamp_then_timestamp_plus_duration() {
    // Prefers targetTimestamp even when timestamp + duration differs (ProMotion).
    assert_eq!(
        resolve_display_link_target(100.008, 100.000, 0.016),
        Some(100.008)
    );

    // Falls back to timestamp + duration when targetTimestamp is zero/invalid.
    assert_eq!(
        resolve_display_link_target(0.0, 100.000, 0.016),
        Some(100.016)
    );
    assert_eq!(
        resolve_display_link_target(f64::NAN, 100.000, 0.016),
        Some(100.016)
    );

    // Returns None when simulator reports all zeros or non-finite values.
    assert_eq!(resolve_display_link_target(0.0, 0.0, 0.0), None);
    assert_eq!(resolve_display_link_target(0.0, 100.0, 0.0), None);
    assert_eq!(resolve_display_link_target(0.0, 0.0, 0.016), None);
    assert_eq!(resolve_display_link_target(-1.0, -2.0, 0.016), None);
    assert_eq!(
        resolve_display_link_target(f64::INFINITY, f64::INFINITY, 0.016),
        None
    );
}

#[test]
fn touch_instant_and_touch_to_frame_latency_match_media_clock_delta() {
    // Anchor at a safe offset from process start so checked_sub succeeds on every OS.
    let anchor = now() + Duration::from_secs(10);

    // Hardware touch occurred at media 200.000, delivered on main thread 3 ms later at 200.003.
    let touch_at = touch_instant(anchor, 200.003, 200.000);
    assert_eq!(touch_at, anchor - Duration::from_millis(3));

    // Display link fires 2 ms after touch delivery (media 200.005) targeting 200.013333 (120 Hz).
    let mut pacer = TargetPacer::default();
    let tick_now = anchor + Duration::from_millis(2);
    let paced = pacer.next_target(tick_now, 200.005, Some(200.013_333));

    // End-to-end touch-to-frame latency equals 200.013333 - 200.000 = 13.333 ms.
    let latency = touch_to_frame_latency(touch_at, paced.target);
    assert!(
        (micros(latency) - 13_333).abs() <= 2,
        "expected ~13333 us touch-to-frame latency, got {} us",
        micros(latency)
    );

    // Synthesized zero, negative, non-finite, or future touch timestamps fall back to now.
    assert_eq!(touch_instant(anchor, 200.0, 0.0), anchor);
    assert_eq!(touch_instant(anchor, 200.0, -5.0), anchor);
    assert_eq!(touch_instant(anchor, 200.0, f64::NAN), anchor);
    assert_eq!(touch_instant(anchor, 200.0, 200.5), anchor);
    assert_eq!(touch_instant(anchor, f64::NAN, 199.0), anchor);

    // Extremely stale touch timestamps clamp to MAX_TOUCH_AGE_SECS.
    assert_eq!(
        touch_instant(anchor, 200.0, 100.0),
        anchor - Duration::from_secs_f64(MAX_TOUCH_AGE_SECS)
    );

    // Touch-to-frame latency saturates at zero if target is not after touch_at.
    assert_eq!(
        touch_to_frame_latency(anchor + Duration::from_millis(5), anchor),
        Duration::ZERO
    );
}

#[test]
fn reentrant_pause_on_fallback_tick_stops_in_flight_timer_chain() {
    let t0 = now();
    let mut p = Pacer::default();

    // Active view with silent CADisplayLink crosses the 250 ms watchdog window.
    let (a1, d1) = expect_timer(&collect(&mut p, Event::Resume { now: t0 }));
    assert_eq!(d1, WATCHDOG_TIMEOUT);
    let t1 = t(t0, WATCHDOG_TIMEOUT);
    let (a2, _, _) = expect_watchdog_trip(&collect(
        &mut p,
        Event::TimerFired {
            attempt: a1,
            now: t1,
        },
    ));

    // Frame settles idle or app enters background during DeliverTick (after ScheduleTimer queued a2).
    assert!(collect(&mut p, Event::Pause).is_empty());
    let expected_due = t(t1, FALLBACK_PERIOD);
    assert_eq!(
        p.state,
        State::FallbackPaused {
            next_due: expected_due
        }
    );

    // Firing the already-queued timer while paused/backgrounded delivers no frame and arms no timer.
    assert!(
        collect(
            &mut p,
            Event::TimerFired {
                attempt: a2,
                now: expected_due
            }
        )
        .is_empty()
    );
    assert_eq!(
        p.state,
        State::FallbackPaused {
            next_due: expected_due
        }
    );

    // Backgrounding during a freshly resumed fallback tick also stops the chain cleanly.
    let fg_at = t(t1, Duration::from_secs(30));
    let (a3, delay) = expect_timer(&collect(&mut p, Event::Resume { now: fg_at }));
    assert_eq!(delay, Duration::ZERO);
    assert!(collect(&mut p, Event::Pause).is_empty());
    assert!(
        collect(
            &mut p,
            Event::TimerFired {
                attempt: a3,
                now: fg_at
            }
        )
        .is_empty()
    );
    assert_eq!(p.state, State::FallbackPaused { next_due: fg_at });
}

#[test]
fn frame_one_native_tick_locks_pacer_to_native_cadence_without_fallback_timers() {
    let t0 = now();
    let mut p = Pacer::default();
    let mut target = TargetPacer::default();
    let frame_120hz = Duration::from_secs_f64(1.0 / 120.0);

    // Initial resume arms only the one-shot 250 ms watchdog safety net.
    let (watchdog, delay) = expect_timer(&collect(&mut p, Event::Resume { now: t0 }));
    assert_eq!(delay, WATCHDOG_TIMEOUT);

    // First CADisplayLink callback arrives one 120 Hz frame later: switch straight to native.
    assert!(collect(&mut p, Event::NativeTick).is_empty());
    assert_eq!(p.state, State::NativeRunning);
    let f1 = target.next_target(t(t0, frame_120hz), 10.0, Some(10.0 + 1.0 / 120.0));
    assert!(f1.from_display_link);

    // Stale watchdog firing at 250 ms delivers no fallback tick and schedules no timer.
    assert!(
        collect(
            &mut p,
            Event::TimerFired {
                attempt: watchdog,
                now: t(t0, WATCHDOG_TIMEOUT)
            }
        )
        .is_empty()
    );
    assert_eq!(p.state, State::NativeRunning);

    // Subsequent native frames and pause/resume cycles stay zero-timer on native vsync.
    for i in 1..=3 {
        assert!(collect(&mut p, Event::Pause).is_empty());
        assert_eq!(p.state, State::NativePaused);
        let resume_at = t(t0, Duration::from_secs(i));
        assert!(collect(&mut p, Event::Resume { now: resume_at }).is_empty());
        assert_eq!(p.state, State::NativeRunning);
    }
}

#[test]
fn post_foreground_stall_trips_watchdog_effect_and_emits_diagnostic_while_idle_stays_zero_timer() {
    let tid = std::thread::current().id();
    let diags: Arc<Mutex<Vec<Diagnostic>>> = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&diags);
    let _tap = tap_diagnostics(move |d| {
        if std::thread::current().id() == tid {
            sink.lock().unwrap_or_else(|e| e.into_inner()).push(d.clone());
        }
    });

    let t0 = now();
    let mut p = Pacer::new();

    // Cold start -> frame 1 native tick locks pacer onto zero-timer native cadence.
    let (_init_wd, _) = expect_timer(&collect(&mut p, Event::Resume { now: t0 }));
    assert!(collect(&mut p, Event::NativeTick).is_empty());
    assert!(p.had_native_tick());
    assert_eq!(p.trip_count(), 0);
    assert_eq!(p.state(), State::NativeRunning);

    // Ordinary idle pause/resume stays strictly zero-timer.
    assert!(collect(&mut p, Event::Pause).is_empty());
    assert_eq!(p.state(), State::NativePaused);
    assert!(collect(&mut p, Event::Resume { now: t(t0, Duration::from_secs(1)) }).is_empty());
    assert_eq!(p.state(), State::NativeRunning);

    // Background pause, then return to foreground (scene foreground + redundant layer reattach).
    assert!(collect(&mut p, Event::Pause).is_empty());
    let fg_at = t(t0, Duration::from_secs(60));
    assert!(collect(&mut p, Event::Foreground { now: fg_at }).is_empty());
    assert_eq!(p.state(), State::PausedPostForeground);
    assert!(collect(&mut p, Event::Foreground { now: fg_at }).is_empty());
    assert_eq!(p.state(), State::PausedPostForeground);

    // Unpausing after foreground arms a fresh 250 ms PostForeground watchdog.
    let resume_at = t(fg_at, Duration::from_millis(2));
    let (wd, delay) = expect_timer(&collect(&mut p, Event::Resume { now: resume_at }));
    assert_eq!(delay, WATCHDOG_TIMEOUT);
    assert_eq!(
        p.state(),
        State::Watching {
            attempt: wd,
            armed_at: resume_at,
            due: t(resume_at, WATCHDOG_TIMEOUT),
            reason: WatchdogReason::PostForeground,
        }
    );

    // Back-to-back Foreground while already Watching must not reset or starve the deadline.
    assert!(collect(&mut p, Event::Foreground { now: t(resume_at, Duration::from_millis(100)) }).is_empty());
    assert_eq!(
        p.state(),
        State::Watching {
            attempt: wd,
            armed_at: resume_at,
            due: t(resume_at, WATCHDOG_TIMEOUT),
            reason: WatchdogReason::PostForeground,
        }
    );

    // Native CADisplayLink stalls past 250 ms (timer fires at 262 ms): watchdog trips once with
    // structured context AND emits DiagnosticCode::DisplayLinkWatchdogTripped via on_diagnostic.
    let fired_at = t(resume_at, Duration::from_millis(262));
    let fx: Vec<Effect> = p
        .step_with_window(Event::TimerFired { attempt: wd, now: fired_at }, Some("embed-main"))
        .into_iter()
        .collect();
    let (fb_attempt, fb_delay, report) = expect_watchdog_trip(&fx);
    assert_eq!(fb_delay, FALLBACK_PERIOD - Duration::from_millis(12));
    assert_eq!(report.reason, WatchdogReason::PostForeground);
    assert_eq!(report.attempt, wd);
    assert_eq!(report.timeout, WATCHDOG_TIMEOUT);
    assert_eq!(report.elapsed, Duration::from_millis(262));
    assert!(report.had_native_tick);
    assert_eq!(report.trip_count, 1);
    assert_eq!(p.trip_count(), 1);

    // Subsequent 60 Hz fallback tick emits [ScheduleTimer, DeliverTick] without re-tripping.
    let next_at = t(fired_at, fb_delay);
    let (_fb2, _) = expect_timer_then_tick(&collect(&mut p, Event::TimerFired { attempt: fb_attempt, now: next_at }));
    assert_eq!(p.trip_count(), 1);

    let recorded = diags.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].subsystem(), DiagnosticSubsystem::Surface);
    assert_eq!(recorded[0].severity(), DiagnosticSeverity::Degraded);
    assert_eq!(recorded[0].code(), DiagnosticCode::DisplayLinkWatchdogTripped);
    assert_eq!(recorded[0].window(), Some("embed-main"));
    assert!(recorded[0].message().contains("post_foreground"));
    assert!(recorded[0].message().contains("had_native_tick=true"));
    assert!(recorded[0].message().contains("elapsed=262ms"));
    drop(recorded);

    // Native tick eventually resumes -> returns to zero-timer NativeRunning.
    assert!(collect(&mut p, Event::NativeTick).is_empty());
    assert_eq!(p.state(), State::NativeRunning);
    assert!(collect(&mut p, Event::Pause).is_empty());
    assert!(collect(&mut p, Event::Resume { now: t(next_at, Duration::from_secs(1)) }).is_empty());
    assert_eq!(p.state(), State::NativeRunning);

    // Foreground while ALREADY running arms immediately; step_pure emits no global diagnostic.
    let fg2 = t(next_at, Duration::from_secs(10));
    let (wd2, d2) = expect_timer(&collect(&mut p, Event::Foreground { now: fg2 }));
    assert_eq!(d2, WATCHDOG_TIMEOUT);
    let fx_pure: Vec<Effect> = p
        .step_pure(Event::TimerFired { attempt: wd2, now: t(fg2, WATCHDOG_TIMEOUT) })
        .into_iter()
        .collect();
    let (_, _, report2) = expect_watchdog_trip(&fx_pure);
    assert_eq!(report2.reason, WatchdogReason::PostForeground);
    assert_eq!(report2.trip_count, 2);
    assert_eq!(diags.lock().unwrap_or_else(|e| e.into_inner()).len(), 1, "step_pure must not emit global diagnostics");
}
#[test]
fn late_native_tick_while_paused_after_foreground_preserves_watchdog_rearm_until_resumed_tick() {
    let t0 = now();
    let mut p = Pacer::new();

    // Establish live native cadence first.
    let _ = collect(&mut p, Event::Resume { now: t0 });
    assert!(collect(&mut p, Event::NativeTick).is_empty());
    assert_eq!(p.state(), State::NativeRunning);

    // Pause for background, then receive Foreground while still paused.
    assert!(collect(&mut p, Event::Pause).is_empty());
    let fg_at = t(t0, Duration::from_secs(30));
    assert!(collect(&mut p, Event::Foreground { now: fg_at }).is_empty());
    assert_eq!(p.state(), State::PausedPostForeground);

    // A late in-flight NativeTick arriving while still paused must NOT clear the pending
    // post-foreground watchdog re-arm.
    assert!(collect(&mut p, Event::NativeTick).is_empty());
    assert_eq!(p.state(), State::PausedPostForeground);

    // Subsequent Resume must still arm the 250 ms PostForeground watchdog timer.
    let resume_at = t(fg_at, Duration::from_millis(4));
    let (wd, delay) = expect_timer(&collect(&mut p, Event::Resume { now: resume_at }));
    assert_eq!(delay, WATCHDOG_TIMEOUT);
    assert_eq!(
        p.state(),
        State::Watching {
            attempt: wd,
            armed_at: resume_at,
            due: t(resume_at, WATCHDOG_TIMEOUT),
            reason: WatchdogReason::PostForeground,
        }
    );

    // Pausing before a live resumed tick arrives, receiving another late NativeTick while paused,
    // and resuming again still arms the watchdog and trips if native ticks stall.
    assert!(collect(&mut p, Event::Pause).is_empty());
    assert_eq!(p.state(), State::PausedPostForeground);
    assert!(collect(&mut p, Event::NativeTick).is_empty());
    assert_eq!(p.state(), State::PausedPostForeground);

    let resume2 = t(resume_at, Duration::from_millis(10));
    let (wd2, delay2) = expect_timer(&collect(&mut p, Event::Resume { now: resume2 }));
    assert_eq!(delay2, WATCHDOG_TIMEOUT);
    let (_fb, _, report) = expect_watchdog_trip(&collect(
        &mut p,
        Event::TimerFired {
            attempt: wd2,
            now: t(resume2, WATCHDOG_TIMEOUT),
        },
    ));
    assert_eq!(report.reason, WatchdogReason::PostForeground);
    assert!(report.had_native_tick);

    // Once a live resumed tick arrives, ordinary idle pause/resume returns to zero-timer.
    assert!(collect(&mut p, Event::NativeTick).is_empty());
    assert_eq!(p.state(), State::NativeRunning);
    assert!(collect(&mut p, Event::Pause).is_empty());
    assert_eq!(p.state(), State::NativePaused);
    assert!(collect(&mut p, Event::Resume { now: t(resume2, Duration::from_secs(1)) }).is_empty());
    assert_eq!(p.state(), State::NativeRunning);
}