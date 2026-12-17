use std::time::Duration;

use crate::machine::Attempt;

use super::machine::{
    self, Effect, Event, LinkState, State, keep_link_wake_threshold_secs,
};
use super::pacing::{DEFAULT_REFRESH_PERIOD_SECS, TargetPacer, TargetPhase};
use super::wake_timer::{
    MAX_WAKE_TIMER_SECS, remaining_wake_secs, wake_deadline_from, wake_delay_ns,
};

fn collect(state: &mut State, event: Event) -> Vec<Effect> {
    machine::step(state, event).into_iter().collect()
}

fn attached_state() -> State {
    let mut s = State::default();
    let _ = collect(
        &mut s,
        Event::WindowAttached {
            viewport: (393.0, 852.0),
            scale: 3.0,
            dark: true,
            safe_area: [0.0; 4],
        },
    );
    s
}

#[test]
fn wake_delay_ns_ceils_sub_ns_remainder_clamps_and_rejects_non_finite() {
    assert_eq!(wake_delay_ns(f64::NAN), None);
    assert_eq!(wake_delay_ns(f64::INFINITY), None);
    assert_eq!(wake_delay_ns(f64::NEG_INFINITY), None);

    assert_eq!(wake_delay_ns(-1.0), Some(0));
    assert_eq!(wake_delay_ns(-0.0), Some(0));
    assert_eq!(wake_delay_ns(0.0), Some(0));

    // Any positive sub-nanosecond or fractional-nanosecond remainder rounds up so floating-point
    // subtraction never wakes 1 ns before the requested deadline.
    assert_eq!(wake_delay_ns(1e-12), Some(1));
    assert_eq!(wake_delay_ns(0.050_000_000_1), Some(50_000_001));
    assert_eq!(wake_delay_ns(0.050), Some(50_000_000));
    assert_eq!(wake_delay_ns(0.1), Some(100_000_000));

    // Delays above MAX_WAKE_TIMER_SECS clamp to 1 hour.
    let max_ns = (MAX_WAKE_TIMER_SECS * 1_000_000_000.0) as i64;
    assert_eq!(wake_delay_ns(MAX_WAKE_TIMER_SECS), Some(max_ns));
    assert_eq!(wake_delay_ns(MAX_WAKE_TIMER_SECS + 1234.5), Some(max_ns));
    assert_eq!(wake_delay_ns(f64::MAX), Some(max_ns));
}

#[test]
fn wake_deadline_subtracts_post_frame_work_without_drift() {
    let t0 = crate::time::now();
    assert_eq!(wake_deadline_from(t0, f64::NAN), None);
    assert_eq!(wake_deadline_from(t0, f64::INFINITY), None);

    let deadline = wake_deadline_from(t0, 0.050).expect("finite delay should yield deadline");
    let after_post_frame = t0 + Duration::from_millis(6);
    let remaining = remaining_wake_secs(deadline, after_post_frame);
    assert!((remaining - 0.044).abs() < 1e-9);
    assert_eq!(wake_delay_ns(remaining), Some(44_000_000));

    // If post-frame work overruns the wake deadline, remaining time saturates cleanly at 0.
    let overrun = t0 + Duration::from_millis(60);
    assert_eq!(remaining_wake_secs(deadline, overrun), 0.0);
    assert_eq!(wake_delay_ns(remaining_wake_secs(deadline, overrun)), Some(0));
}

#[test]
fn wake_timer_draws_immediately_without_display_link_churn_when_settled() {
    let mut s = attached_state();

    // Settling with a wake more than two refreshes away stops the display link and arms a timer.
    assert_eq!(
        collect(
            &mut s,
            Event::frame_done(false, Some(0.5)),
        ),
        vec![
            Effect::StopDisplayLink,
            Effect::ScheduleWakeAfter {
                attempt: Attempt(1),
                secs: 0.5,
            },
        ]
    );
    assert_eq!(s.link, LinkState::Stopped);
    assert_eq!(s.wake_timer, Some(Attempt(1)));

    // Firing the timer draws immediately without restarting CADisplayLink.
    assert_eq!(
        collect(&mut s, Event::WakeTimer(Attempt(1))),
        vec![Effect::DrawFrame {
            target_timestamp: None,
        }]
    );
    assert_eq!(s.link, LinkState::Stopped);
    assert_eq!(s.wake_timer, None);
    assert!(!s.pending_wake);

    // Chaining another long wake re-arms the timer with zero display-link start/stop churn.
    assert_eq!(
        collect(
            &mut s,
            Event::frame_done(false, Some(0.5)),
        ),
        vec![Effect::ScheduleWakeAfter {
            attempt: Attempt(2),
            secs: 0.5,
        }]
    );
    assert_eq!(s.link, LinkState::Stopped);
    assert_eq!(s.wake_timer, Some(Attempt(2)));

    // Firing again and settling completely leaves the link stopped with no extra effects.
    assert_eq!(
        collect(&mut s, Event::WakeTimer(Attempt(2))),
        vec![Effect::DrawFrame {
            target_timestamp: None,
        }]
    );
    assert!(
        collect(
            &mut s,
            Event::frame_done(false, None),
        )
        .is_empty()
    );
    assert_eq!(s.link, LinkState::Stopped);
    assert_eq!(s.wake_timer, None);
}

#[test]
fn wake_timer_starts_display_link_on_frame_done_when_motion_or_short_wake_starts() {
    // Motion begins during the immediate wake-timer frame -> FrameDone starts CADisplayLink.
    let mut s = attached_state();
    let _ = collect(
        &mut s,
        Event::frame_done(false, Some(0.5)),
    );
    assert_eq!(
        collect(&mut s, Event::WakeTimer(Attempt(1))),
        vec![Effect::DrawFrame {
            target_timestamp: None,
        }]
    );
    assert_eq!(s.link, LinkState::Stopped);
    assert_eq!(
        collect(
            &mut s,
            Event::frame_done(true, None),
        ),
        vec![Effect::StartDisplayLink]
    );
    assert_eq!(s.link, LinkState::Running);
    assert_eq!(s.wake_timer, None);

    // An imminent wake (<= keep_link_wake_threshold_secs(DEFAULT_REFRESH_PERIOD_SECS)) also starts CADisplayLink on FrameDone.
    for delay in [0.008, keep_link_wake_threshold_secs(DEFAULT_REFRESH_PERIOD_SECS)] {
        let mut s = attached_state();
        let _ = collect(
            &mut s,
            Event::frame_done(false, Some(0.5)),
        );
        assert_eq!(
            collect(&mut s, Event::WakeTimer(Attempt(1))),
            vec![Effect::DrawFrame {
                target_timestamp: None,
            }]
        );
        assert_eq!(s.link, LinkState::Stopped);
        assert_eq!(
            collect(
                &mut s,
                Event::frame_done(false, Some(delay)),
            ),
            vec![Effect::StartDisplayLink],
            "short wake {delay}s must start CADisplayLink after immediate wake draw"
        );
        assert_eq!(s.link, LinkState::Running);
        assert_eq!(s.wake_timer, None);
    }
}

#[test]
fn wake_timer_to_display_link_target_pacer_handoff_is_monotonic() {
    let mut pacer = TargetPacer::default();
    let t0 = crate::time::now();

    // Active CADisplayLink frame with 16 ms forward lead, then settled rest pauses the pacer.
    let f1 = pacer.next_target(t0, 100.0, Some(100.016));
    assert!(f1.from_display_link);
    assert_eq!(f1.target, t0 + Duration::from_millis(16));
    pacer.pause();
    assert_eq!(pacer.phase(), TargetPhase::Paused { last_target: f1.target });

    // Rested WakeTimer draw (`target_timestamp = None`, `link == Stopped`) clamps monotonically
    // even if wall time is behind the prior display-link lead, then pauses the pacer again so
    // resting frames stay in `TargetPhase::Paused`.
    let t1 = t0 + Duration::from_millis(10);
    let f2 = pacer.next_target(t1, 100.010, None);
    assert!(!f2.from_display_link);
    assert_eq!(f2.target, f1.target);
    pacer.pause();
    assert_eq!(pacer.phase(), TargetPhase::Paused { last_target: f2.target });

    // A later rested WakeTimer draw advances the monotonic floor while staying paused at rest.
    let t2 = t0 + Duration::from_millis(500);
    let f3 = pacer.next_target(t2, 100.500, None);
    assert!(!f3.from_display_link);
    assert_eq!(f3.target, t2);
    assert!(f3.target > f2.target);
    pacer.pause();
    assert_eq!(pacer.phase(), TargetPhase::Paused { last_target: f3.target });

    // When that frame starts motion and CADisplayLink resumes, the first vsync tick hands off
    // monotonically from `Paused { last_target: f3.target }` into `Active`.
    let t3 = t2 + Duration::from_millis(4);
    let f4 = pacer.next_target(t3, 100.504, Some(100.512));
    assert!(f4.from_display_link);
    assert!(f4.target >= f3.target);
    assert_eq!(f4.target, t3 + Duration::from_millis(8));
    assert!(matches!(
        pacer.phase(),
        TargetPhase::Active { last_target, last_media: Some(m) }
            if last_target == f4.target && (m - 100.512).abs() < 1e-9
    ));
}

#[test]
fn zero_bounds_layout_disarms_wake_timer_and_latches_pending_wake() {
    let mut s = attached_state();
    let fx = collect(
        &mut s,
        Event::frame_done(false, Some(0.5)),
    );
    let attempt = match fx.as_slice() {
        [Effect::StopDisplayLink, Effect::ScheduleWakeAfter { attempt, .. }] => *attempt,
        other => panic!("unexpected effects: {other:?}"),
    };
    assert_eq!(s.link, LinkState::Stopped);
    assert_eq!(s.wake_timer, Some(attempt));
    assert!(!s.pending_wake);

    // Collapsing to 0x0 disarms the armed wake timer and latches pending_wake.
    assert!(
        collect(
            &mut s,
            Event::LayoutChanged {
                viewport: (0.0, 0.0),
                scale: 3.0,
            },
        )
        .is_empty()
    );
    assert!(!s.can_draw());
    assert_eq!(s.wake_timer, None);
    assert!(s.pending_wake);
    assert_eq!(s.link, LinkState::Stopped);

    // A stale timer firing after the 0x0 collapse is ignored.
    assert!(collect(&mut s, Event::WakeTimer(attempt)).is_empty());
    assert_eq!(s.link, LinkState::Stopped);
    assert!(s.pending_wake);

    // Restoring non-zero bounds (even identical to before) restarts the display link via the
    // latched pending_wake.
    assert_eq!(
        collect(
            &mut s,
            Event::LayoutChanged {
                viewport: (393.0, 852.0),
                scale: 3.0,
            },
        ),
        vec![Effect::StartDisplayLink]
    );
    assert!(s.can_draw());
    assert_eq!(s.link, LinkState::Running);
    assert!(!s.pending_wake);
    assert_eq!(s.wake_timer, None);
}

#[test]
fn zero_bounds_layout_blocks_wake_and_pref_reactivation_until_nonzero_layout() {
    let mut s = attached_state();
    assert_eq!(
        collect(
            &mut s,
            Event::frame_done(false, None),
        ),
        vec![Effect::StopDisplayLink]
    );
    assert!(s.can_draw());
    assert_eq!(s.link, LinkState::Stopped);

    // Collapsing to 0x0 marks the view undrawable so subsequent wakes or preference updates
    // cannot restart CADisplayLink while bounds remain zero.
    assert!(
        collect(
            &mut s,
            Event::LayoutChanged {
                viewport: (0.0, 0.0),
                scale: 3.0,
            },
        )
        .is_empty()
    );
    assert!(!s.can_draw());
    assert_eq!(s.link, LinkState::Stopped);

    assert!(collect(&mut s, Event::Wake).is_empty());
    assert_eq!(s.link, LinkState::Stopped);
    assert!(s.pending_wake);

    assert_eq!(
        collect(&mut s, Event::SafeAreaChanged([59.0, 0.0, 34.0, 0.0])),
        vec![Effect::SetSafeArea([59.0, 0.0, 34.0, 0.0])]
    );
    assert_eq!(s.link, LinkState::Stopped);
    assert!(s.pending_wake);

    // A stray display-link tick while collapsed must not draw.
    assert!(
        collect(&mut s, Event::display_link_tick(Some(1.0))).is_empty()
    );

    // Restoring positive bounds makes the view drawable again and flushes pending_wake.
    assert_eq!(
        collect(
            &mut s,
            Event::LayoutChanged {
                viewport: (393.0, 852.0),
                scale: 3.0,
            },
        ),
        vec![Effect::StartDisplayLink]
    );
    assert!(s.can_draw());
    assert_eq!(s.link, LinkState::Running);
    assert!(!s.pending_wake);
}

#[cfg(target_os = "macos")]
#[test]
fn dispatch_wake_timer_fires_promptly_cancels_on_drop_and_survives_reentrant_replace() {
    use std::sync::{Arc, Mutex, mpsc};

    use super::wake_timer::{DispatchWakeTimer, TestSerialQueue};

    struct DropSignal(Option<mpsc::Sender<()>>);
    impl Drop for DropSignal {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                tx.send(()).ok();
            }
        }
    }

    let queue = Arc::new(TestSerialQueue::new(c"dev.rune.ios.wake-timer-test"));

    // Non-finite delays schedule nothing on either entry point.
    assert!(DispatchWakeTimer::arm_main(f64::NAN, || {}).is_none());
    assert!(DispatchWakeTimer::arm_on_queue(&queue, f64::INFINITY, || {}).is_none());

    // 1. Prompt firing on a dedicated serial GCD queue.
    let (tx, rx) = mpsc::channel();
    let started = crate::time::now();
    let _timer = DispatchWakeTimer::arm_on_queue(&queue, 0.020, move || {
        tx.send(crate::time::now()).ok();
    })
    .expect("strict GCD timer should arm");
    let fired_at = rx
        .recv_timeout(Duration::from_secs(2))
        .expect("strict GCD timer should fire promptly");
    assert!(
        fired_at.saturating_duration_since(started) >= Duration::from_millis(15),
        "strict GCD timer fired unexpectedly early"
    );

    // 2. Dropping before the deadline cancels the timer and reclaims its context via on_cancel.
    let (fire_tx, fire_rx) = mpsc::channel();
    let _keep_fire_tx = fire_tx.clone();
    let (drop_tx, drop_rx) = mpsc::channel();
    let drop_guard = DropSignal(Some(drop_tx));
    let cancel_timer = DispatchWakeTimer::arm_on_queue(&queue, 0.060, move || {
        let _guard = drop_guard;
        fire_tx.send(()).ok();
    })
    .expect("cancellable GCD timer should arm");
    drop(cancel_timer);
    drop_rx
        .recv_timeout(Duration::from_secs(2))
        .expect("on_cancel should reclaim TimerContext and drop the uninvoked closure");
    assert_eq!(
        fire_rx.recv_timeout(Duration::from_millis(120)),
        Err(mpsc::RecvTimeoutError::Timeout),
        "cancelled GCD timer must not fire after Drop"
    );

    // 3. Reentrantly replacing the owning Option<DispatchWakeTimer> from inside its own callback
    // drops the old timer cleanly and arms the replacement timer without deadlocking or UAF.
    let slot: Arc<Mutex<Option<DispatchWakeTimer>>> = Arc::new(Mutex::new(None));
    let (seq_tx, seq_rx) = mpsc::channel();
    {
        let mut guard = slot.lock().unwrap_or_else(|e| e.into_inner());
        let slot_cb = Arc::clone(&slot);
        let queue_cb = Arc::clone(&queue);
        let seq_tx1 = seq_tx.clone();
        let first = DispatchWakeTimer::arm_on_queue(&queue, 0.010, move || {
            let mut cb_guard = slot_cb.lock().unwrap_or_else(|e| e.into_inner());
            let slot_cb2 = Arc::clone(&slot_cb);
            let seq_tx2 = seq_tx1.clone();
            let replacement = DispatchWakeTimer::arm_on_queue(&queue_cb, 0.010, move || {
                *slot_cb2.lock().unwrap_or_else(|e| e.into_inner()) = None;
                seq_tx2.send(2u8).ok();
            })
            .expect("replacement GCD timer should arm");
            // Overwriting the slot drops `first` while still inside `first`'s `on_fire`.
            *cb_guard = Some(replacement);
            drop(cb_guard);
            seq_tx1.send(1u8).ok();
        })
        .expect("first GCD timer should arm");
        *guard = Some(first);
    }

    assert_eq!(seq_rx.recv_timeout(Duration::from_secs(2)), Ok(1));
    assert_eq!(seq_rx.recv_timeout(Duration::from_secs(2)), Ok(2));
    assert!(slot.lock().unwrap_or_else(|e| e.into_inner()).is_none());
}

#[test]
fn promotion_120hz_pauses_display_link_for_30hz_and_60hz_wakes_even_after_slow_frames() {
    let p120: f64 = 1.0 / 120.0;
    let p60: f64 = 1.0 / 60.0;
    let p30: f64 = 1.0 / 30.0;

    // 30 Hz wakes across 10 ms, 26 ms, and 40 ms slow frames (even when remaining post-frame delay
    // shrinks below the 120 Hz threshold or saturates at 0.0) must pause the 120 Hz display link
    // and schedule the wake timer with the post-frame `wake_after_secs`.
    for (cadence, render_secs) in [
        (p30, 0.010),
        (p30, 0.026),
        (p30, 0.040),
        (p60, 0.010),
        (p60, 0.026),
        (p60, 0.040),
    ] {
        let mut s = attached_state();
        assert_eq!(
            collect(
                &mut s,
                Event::DisplayLinkTick {
                    target_timestamp: Some(10.0 + p120),
                    refresh_period_secs: Some(p120),
                },
            ),
            vec![Effect::DrawFrame { target_timestamp: Some(10.0 + p120) }]
        );
        assert!((s.refresh_period_secs - p120).abs() < 1e-12);

        let remaining = f64::max(cadence - render_secs, 0.0);
        let fx = collect(
            &mut s,
            Event::FrameDone {
                animating: false,
                wake_after_secs: Some(remaining),
                wake_from_clock_secs: Some(cadence),
            },
        );
        assert_eq!(
            fx,
            vec![
                Effect::StopDisplayLink,
                Effect::ScheduleWakeAfter {
                    attempt: Attempt(1),
                    secs: remaining,
                },
            ],
            "cadence={cadence:.6}s with render={render_secs:.3}s must stop 120 Hz link and arm timer for {remaining:.6}s"
        );
        assert_eq!(s.link, LinkState::Stopped);
        assert_eq!(s.wake_timer, Some(Attempt(1)));
    }
}

#[test]
fn display_link_stays_running_for_native_rate_wakes_jitter_and_imminent_deadlines() {
    let p120 = 1.0 / 120.0;
    let p60 = DEFAULT_REFRESH_PERIOD_SECS;

    // 60 Hz wake on a 60 Hz display stays running (both default and after LPM drop from 120 Hz).
    let mut s60 = attached_state();
    let _ = collect(
        &mut s60,
        Event::DisplayLinkTick {
            target_timestamp: Some(20.0 + p120),
            refresh_period_secs: Some(p120),
        },
    );
    let _ = collect(
        &mut s60,
        Event::DisplayLinkTick {
            target_timestamp: Some(20.0 + p120 + p60),
            refresh_period_secs: Some(p60),
        },
    );
    assert!((s60.refresh_period_secs - p60).abs() < 1e-12);
    assert!(
        collect(
            &mut s60,
            Event::FrameDone {
                animating: false,
                wake_after_secs: Some(p60 - 0.003),
                wake_from_clock_secs: Some(p60),
            },
        )
        .is_empty()
    );
    assert_eq!(s60.link, LinkState::Running);
    assert_eq!(s60.wake_timer, None);

    // 120 Hz wake + slight jitter up to 1.25x refresh stays running on 120 Hz ProMotion.
    let mut s120 = attached_state();
    let _ = collect(
        &mut s120,
        Event::DisplayLinkTick {
            target_timestamp: Some(30.0 + p120),
            refresh_period_secs: Some(p120),
        },
    );
    let thresh_120 = keep_link_wake_threshold_secs(p120);
    for span in [p120, p120 + 0.001, thresh_120] {
        assert!(
            collect(
                &mut s120,
                Event::FrameDone {
                    animating: false,
                    wake_after_secs: Some((span - 0.002).max(0.0)),
                    wake_from_clock_secs: Some(span),
                },
            )
            .is_empty(),
            "120 Hz span {span:.6}s (<= {thresh_120:.6}s) must keep display link running"
        );
        assert_eq!(s120.link, LinkState::Running);
        assert_eq!(s120.wake_timer, None);
    }

    // Late touch arriving near an earlier 500 ms deadline (only 6 ms left at the frame clock)
    // keeps the 120 Hz display link running so the imminent deadline hits the next vsync.
    assert!(
        collect(
            &mut s120,
            Event::FrameDone {
                animating: false,
                wake_after_secs: Some(0.004),
                wake_from_clock_secs: Some(0.006),
            },
        )
        .is_empty()
    );
    assert_eq!(s120.link, LinkState::Running);
    assert_eq!(s120.wake_timer, None);
}

#[test]
fn detach_and_fallback_ticks_reset_refresh_period_to_60hz_default() {
    let p120 = 1.0 / 120.0;
    let p60 = DEFAULT_REFRESH_PERIOD_SECS;

    // Window detach resets learned 120 Hz refresh period back to 60 Hz default.
    let mut s = attached_state();
    let _ = collect(
        &mut s,
        Event::DisplayLinkTick {
            target_timestamp: Some(40.0 + p120),
            refresh_period_secs: Some(p120),
        },
    );
    assert!((s.refresh_period_secs - p120).abs() < 1e-12);
    let _ = collect(&mut s, Event::WindowDetached);
    assert!((s.refresh_period_secs - p60).abs() < 1e-12);

    // Backgrounding also resets learned 120 Hz refresh period back to 60 Hz default.
    let mut s_bg = attached_state();
    let _ = collect(
        &mut s_bg,
        Event::DisplayLinkTick {
            target_timestamp: Some(50.0 + p120),
            refresh_period_secs: Some(p120),
        },
    );
    assert!((s_bg.refresh_period_secs - p120).abs() < 1e-12);
    let _ = collect(&mut s_bg, Event::Backgrounded);
    assert!((s_bg.refresh_period_secs - p60).abs() < 1e-12);

    // Fallback tick (`target_timestamp: None`) resets refresh period back to 60 Hz default.
    let mut s_fb = attached_state();
    let _ = collect(
        &mut s_fb,
        Event::DisplayLinkTick {
            target_timestamp: Some(60.0 + p120),
            refresh_period_secs: Some(p120),
        },
    );
    assert!((s_fb.refresh_period_secs - p120).abs() < 1e-12);
    let _ = collect(
        &mut s_fb,
        Event::DisplayLinkTick {
            target_timestamp: None,
            refresh_period_secs: None,
        },
    );
    assert!((s_fb.refresh_period_secs - p60).abs() < 1e-12);
}
