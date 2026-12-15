use crate::machine::Attempt;

use super::machine::{
    self, Effect, Event, LinkState, MIN_BACKGROUND_WAKE_SECS, State, Surface,
};

fn collect(state: &mut State, event: Event) -> Vec<Effect> {
    machine::step(state, event).into_iter().collect()
}

fn attach(state: &mut State) {
    let _ = collect(
        state,
        Event::WindowAttached {
            viewport: (393.0, 852.0),
            scale: 3.0,
            dark: true,
            safe_area: [59.0, 0.0, 34.0, 0.0],
        },
    );
}

#[test]
fn background_runs_poll_tick_clamps_to_10hz_and_keeps_display_link_stopped() {
    let mut s = State::for_ios_view(false);
    attach(&mut s);

    let bg = collect(&mut s, Event::Backgrounded);
    assert!(bg.contains(&Effect::StopDisplayLink));
    assert_eq!(bg.last(), Some(&Effect::BackgroundTick));
    assert_eq!(s.link, LinkState::Stopped);
    assert!(!s.can_draw());

    // Sub-100ms (60/120 Hz) poll wakes clamp up to MIN_BACKGROUND_WAKE_SECS (10 Hz).
    for fast in [-1.0, 0.0, 0.008, 0.016, 0.05] {
        let fx = collect(
            &mut s,
            Event::BackgroundTickDone {
                dirty: false,
                wake_after_secs: Some(fast),
            },
        );
        let attempt = match fx.as_slice() {
            [Effect::ScheduleWakeAfter { attempt, secs }] => {
                assert_eq!(*secs, MIN_BACKGROUND_WAKE_SECS, "fast delay {fast} must clamp to 10 Hz");
                *attempt
            }
            other => panic!("expected ScheduleWakeAfter for {fast}, got {other:?}"),
        };
        assert_eq!(s.link, LinkState::Stopped);
        assert_eq!(s.wake_timer, Some(attempt));

        // Stale timer attempts are ignored; matching timer runs another BackgroundTick (never DrawFrame).
        assert!(collect(&mut s, Event::WakeTimer(Attempt(9999))).is_empty());
        assert_eq!(collect(&mut s, Event::WakeTimer(attempt)), vec![Effect::BackgroundTick]);
        assert_eq!(s.link, LinkState::Stopped);
    }

    // Longer delays pass through unchanged.
    let slow = collect(
        &mut s,
        Event::BackgroundTickDone {
            dirty: false,
            wake_after_secs: Some(2.5),
        },
    );
    match slow.as_slice() {
        [Effect::ScheduleWakeAfter { secs, .. }] => assert_eq!(*secs, 2.5),
        other => panic!("expected 2.5s ScheduleWakeAfter, got {other:?}"),
    }
    assert_eq!(s.link, LinkState::Stopped);
}

#[test]
fn background_idle_and_non_finite_wakes_disarm_timer_and_latch_dirty_for_foreground() {
    let mut s = State::for_ios_view(false);
    attach(&mut s);
    let _ = collect(&mut s, Event::FrameDone { animating: false, wake_after_secs: None });
    assert!(!s.pending_wake);

    let _ = collect(&mut s, Event::Backgrounded);
    let armed = collect(
        &mut s,
        Event::BackgroundTickDone {
            dirty: false,
            wake_after_secs: Some(0.5),
        },
    );
    let attempt = match armed.as_slice() {
        [Effect::ScheduleWakeAfter { attempt, .. }] => *attempt,
        other => panic!("unexpected effects: {other:?}"),
    };
    assert_eq!(s.wake_timer, Some(attempt));

    // Non-finite wake deadlines clear the timer instead of arming a bogus schedule.
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let _ = collect(
            &mut s,
            Event::BackgroundTickDone {
                dirty: false,
                wake_after_secs: Some(0.5),
            },
        );
        assert!(s.wake_timer.is_some());
        assert!(
            collect(
                &mut s,
                Event::BackgroundTickDone {
                    dirty: false,
                    wake_after_secs: Some(bad),
                },
            )
            .is_empty()
        );
        assert_eq!(s.wake_timer, None);
    }

    // A dirty idle background tick clears the timer and latches `pending_wake` so foreground draws.
    assert!(
        collect(
            &mut s,
            Event::BackgroundTickDone {
                dirty: true,
                wake_after_secs: None,
            },
        )
        .is_empty()
    );
    assert_eq!(s.wake_timer, None);
    assert!(s.pending_wake);
    assert_eq!(s.link, LinkState::Stopped);

    // Older timer attempt is ignored after being cleared.
    assert!(collect(&mut s, Event::WakeTimer(attempt)).is_empty());

    assert_eq!(
        collect(&mut s, Event::Foregrounded),
        vec![Effect::SetVisible(true), Effect::StartDisplayLink]
    );
    assert!(!s.pending_wake);
    assert_eq!(s.link, LinkState::Running);
}

#[test]
fn background_wake_runs_tick_and_supersedes_pending_timer_while_detached_wake_stays_latched() {
    let mut s = State::for_ios_view(false);

    // Before surface attach, Wake only latches `pending_wake` (never emits BackgroundTick).
    assert!(collect(&mut s, Event::Wake).is_empty());
    assert!(s.pending_wake);

    attach(&mut s);
    let _ = collect(&mut s, Event::Backgrounded);
    let armed = collect(
        &mut s,
        Event::BackgroundTickDone {
            dirty: false,
            wake_after_secs: Some(5.0),
        },
    );
    let old_attempt = match armed.as_slice() {
        [Effect::ScheduleWakeAfter { attempt, .. }] => *attempt,
        other => panic!("unexpected effects: {other:?}"),
    };

    // An async Wake (e.g. audio event or AppHandle::update) runs BackgroundTick immediately and
    // invalidates the older wake timer.
    assert_eq!(collect(&mut s, Event::Wake), vec![Effect::BackgroundTick]);
    assert_eq!(s.wake_timer, None);
    assert!(collect(&mut s, Event::WakeTimer(old_attempt)).is_empty());
    assert_eq!(s.link, LinkState::Stopped);

    // After WindowDetached, Surface is Detached so Wake latches without BackgroundTick.
    let _ = collect(&mut s, Event::WindowDetached);
    assert_eq!(s.surface, Surface::Detached);
    s.pending_wake = false;
    assert!(collect(&mut s, Event::Wake).is_empty());
    assert!(s.pending_wake);
}

#[test]
fn background_task_never_activates_without_audio_background_mode() {
    let mut s = State::for_ios_view(false);
    assert!(!s.audio_background_mode);
    attach(&mut s);

    let _ = collect(&mut s, Event::Backgrounded);
    let fx = collect(
        &mut s,
        Event::BackgroundTickDone {
            dirty: false,
            wake_after_secs: Some(0.5),
        },
    );
    assert!(!fx.iter().any(|e| matches!(e, Effect::SetBackgroundTask(_))));
    assert!(!s.background_task_active);
}

#[test]
fn background_task_tracks_active_wakes_and_expiration_stays_latched_until_foreground() {
    let mut s = State::for_ios_view(true);
    attach(&mut s);

    let _ = collect(&mut s, Event::Backgrounded);

    // First background tick with a finite wake acquires the UIKit background task once.
    let fx1 = collect(
        &mut s,
        Event::BackgroundTickDone {
            dirty: false,
            wake_after_secs: Some(0.25),
        },
    );
    let attempt1 = match fx1.as_slice() {
        [Effect::ScheduleWakeAfter { attempt, secs }, Effect::SetBackgroundTask(true)] => {
            assert_eq!(*secs, 0.25);
            *attempt
        }
        other => panic!("expected ScheduleWakeAfter + SetBackgroundTask(true), got {other:?}"),
    };
    assert!(s.background_task_active);

    // Subsequent timer tick does NOT redundantly re-emit SetBackgroundTask(true).
    assert_eq!(collect(&mut s, Event::WakeTimer(attempt1)), vec![Effect::BackgroundTick]);
    let fx2 = collect(
        &mut s,
        Event::BackgroundTickDone {
            dirty: false,
            wake_after_secs: Some(0.25),
        },
    );
    let attempt2 = match fx2.as_slice() {
        [Effect::ScheduleWakeAfter { attempt, .. }] => *attempt,
        other => panic!("expected only ScheduleWakeAfter while task stays active, got {other:?}"),
    };
    assert!(s.background_task_active);

    // When UIKit fires expiration, we release the task and NEVER re-request while still
    // backgrounded — neither on WakeTimer nor on fresh Event::Wake (preventing 0x8badf00d loops).
    assert_eq!(
        collect(&mut s, Event::BackgroundTaskExpired),
        vec![Effect::SetBackgroundTask(false)]
    );
    assert!(!s.background_task_active);
    // Duplicate expiration is a no-op.
    assert!(collect(&mut s, Event::BackgroundTaskExpired).is_empty());

    assert_eq!(collect(&mut s, Event::WakeTimer(attempt2)), vec![Effect::BackgroundTick]);
    let fx3 = collect(
        &mut s,
        Event::BackgroundTickDone {
            dirty: false,
            wake_after_secs: Some(0.25),
        },
    );
    assert!(matches!(fx3.as_slice(), [Effect::ScheduleWakeAfter { .. }]));
    assert!(!s.background_task_active);

    // Fresh async Wake while STILL backgrounded runs BackgroundTick, but does NOT renew
    // SetBackgroundTask(true) until the app returns to the foreground.
    assert_eq!(collect(&mut s, Event::Wake), vec![Effect::BackgroundTick]);
    let fx4 = collect(
        &mut s,
        Event::BackgroundTickDone {
            dirty: false,
            wake_after_secs: Some(0.5),
        },
    );
    assert!(matches!(fx4.as_slice(), [Effect::ScheduleWakeAfter { .. }]));
    assert!(!s.background_task_active);

    // Returning to foreground clears the expiration latch so the next background session can
    // acquire a fresh task again.
    let _ = collect(&mut s, Event::Foregrounded);
    let _ = collect(&mut s, Event::Backgrounded);
    let fx5 = collect(
        &mut s,
        Event::BackgroundTickDone {
            dirty: false,
            wake_after_secs: Some(0.5),
        },
    );
    assert!(matches!(
        fx5.as_slice(),
        [Effect::ScheduleWakeAfter { .. }, Effect::SetBackgroundTask(true)]
    ));
    assert!(s.background_task_active);

    // Going idle releases the background task immediately.
    assert_eq!(
        collect(
            &mut s,
            Event::BackgroundTickDone {
                dirty: false,
                wake_after_secs: None,
            },
        ),
        vec![Effect::SetBackgroundTask(false)]
    );
    assert!(!s.background_task_active);
}

#[test]
fn will_terminate_and_destroy_cancel_wake_timer_release_task_and_block_late_background_events() {
    // 1. WillTerminate cancels armed wake timer, releases background task, and blocks late wakes.
    {
        let mut s = State::for_ios_view(true);
        attach(&mut s);
        let _ = collect(&mut s, Event::Backgrounded);
        let fx = collect(
            &mut s,
            Event::BackgroundTickDone {
                dirty: false,
                wake_after_secs: Some(0.5),
            },
        );
        let attempt = match fx.as_slice() {
            [Effect::ScheduleWakeAfter { attempt, .. }, Effect::SetBackgroundTask(true)] => *attempt,
            other => panic!("unexpected effects: {other:?}"),
        };
        assert_eq!(s.wake_timer, Some(attempt));
        assert!(s.background_task_active);

        let term = collect(&mut s, Event::WillTerminate);
        assert_eq!(
            term,
            vec![
                Effect::CancelWakeTimer,
                Effect::SetBackgroundTask(false),
                Effect::WillTerminate,
            ]
        );
        assert_eq!(s.wake_timer, None);
        assert!(!s.background_task_active);
        assert!(s.terminated);

        // Late Wake, WakeTimer, BackgroundTickDone, or Backgrounded after WillTerminate MUST
        // never emit BackgroundTick, ScheduleWakeAfter, or SetBackgroundTask(true).
        assert!(collect(&mut s, Event::Wake).is_empty());
        assert!(collect(&mut s, Event::WakeTimer(attempt)).is_empty());
        assert!(
            collect(
                &mut s,
                Event::BackgroundTickDone {
                    dirty: true,
                    wake_after_secs: Some(0.5),
                },
            )
            .is_empty()
        );
        assert!(collect(&mut s, Event::Backgrounded).is_empty());
        assert_eq!(s.wake_timer, None);
        assert!(!s.background_task_active);
    }

    // 2. Direct Destroy cancels armed wake timer, releases task, and ignores all later events.
    {
        let mut s = State::for_ios_view(true);
        attach(&mut s);
        let _ = collect(&mut s, Event::Backgrounded);
        let fx = collect(
            &mut s,
            Event::BackgroundTickDone {
                dirty: false,
                wake_after_secs: Some(0.5),
            },
        );
        let attempt = match fx.as_slice() {
            [Effect::ScheduleWakeAfter { attempt, .. }, Effect::SetBackgroundTask(true)] => *attempt,
            other => panic!("unexpected effects: {other:?}"),
        };
        assert_eq!(s.wake_timer, Some(attempt));
        assert!(s.background_task_active);

        let destroyed = collect(&mut s, Event::Destroy);
        assert!(destroyed.contains(&Effect::CancelWakeTimer));
        assert!(destroyed.contains(&Effect::SetBackgroundTask(false)));
        assert_eq!(destroyed.last(), Some(&Effect::Shutdown));
        assert_eq!(s.wake_timer, None);
        assert!(!s.background_task_active);
        assert!(s.destroyed);

        assert!(collect(&mut s, Event::Wake).is_empty());
        assert!(collect(&mut s, Event::WakeTimer(attempt)).is_empty());
        assert!(
            collect(
                &mut s,
                Event::BackgroundTickDone {
                    dirty: true,
                    wake_after_secs: Some(0.5),
                },
            )
            .is_empty()
        );
    }
}

#[test]
fn foreground_become_active_and_detach_release_background_task() {
    // 1. Foregrounded releases the task.
    {
        let mut s = State::for_ios_view(true);
        attach(&mut s);
        let _ = collect(&mut s, Event::Backgrounded);
        let _ = collect(
            &mut s,
            Event::BackgroundTickDone {
                dirty: false,
                wake_after_secs: Some(0.5),
            },
        );
        assert!(s.background_task_active);

        let fg = collect(&mut s, Event::Foregrounded);
        assert!(fg.contains(&Effect::SetBackgroundTask(false)));
        assert!(!s.background_task_active);
    }

    // 2. BecomeActive releases the task and resets expiration.
    {
        let mut s = State::for_ios_view(true);
        attach(&mut s);
        let _ = collect(&mut s, Event::Backgrounded);
        let _ = collect(
            &mut s,
            Event::BackgroundTickDone {
                dirty: false,
                wake_after_secs: Some(0.5),
            },
        );
        let _ = collect(&mut s, Event::BackgroundTaskExpired);
        assert!(!s.background_task_active);

        let _ = collect(&mut s, Event::BecomeActive);
        let _ = collect(&mut s, Event::Backgrounded);
        let fx = collect(
            &mut s,
            Event::BackgroundTickDone {
                dirty: false,
                wake_after_secs: Some(0.5),
            },
        );
        assert!(fx.contains(&Effect::SetBackgroundTask(true)));
        assert!(s.background_task_active);

        let active = collect(&mut s, Event::BecomeActive);
        assert!(active.contains(&Effect::SetBackgroundTask(false)));
        assert!(!s.background_task_active);
    }

    // 3. WindowDetached releases the task.
    {
        let mut s = State::for_ios_view(true);
        attach(&mut s);
        let _ = collect(&mut s, Event::Backgrounded);
        let _ = collect(
            &mut s,
            Event::BackgroundTickDone {
                dirty: false,
                wake_after_secs: Some(0.5),
            },
        );
        assert!(s.background_task_active);
        let detached = collect(&mut s, Event::WindowDetached);
        assert!(detached.contains(&Effect::SetBackgroundTask(false)));
        assert!(!s.background_task_active);
    }
}

#[test]
fn zero_bounds_foreground_latches_pending_wake_without_background_task() {
    let mut s = State::for_ios_view(true);
    attach(&mut s);

    // Collapsing bounds to zero keeps Surface::Attached while preventing drawing in foreground.
    let _ = collect(
        &mut s,
        Event::LayoutChanged {
            viewport: (0.0, 0.0),
            scale: 3.0,
        },
    );
    assert!(s.foreground);
    assert!(!s.can_draw());
    assert!(matches!(s.surface, Surface::Attached { .. }));

    assert!(collect(&mut s, Event::Wake).is_empty());
    assert!(!s.background_task_active);
    assert!(s.pending_wake);
}
