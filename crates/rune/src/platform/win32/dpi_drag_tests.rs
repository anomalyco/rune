use std::time::Duration;

use super::{
    MODAL_TICK_INTERVAL_MS, MODAL_TICK_MAX_MS, ModalDemand, ModalTickEffect, ModalTickEvent,
    ModalTickState, TimerMode, step_modal_tick,
};
use crate::machine::Effects;

fn collect(effects: Effects<ModalTickEffect>) -> Vec<ModalTickEffect> {
    effects.into_iter().collect()
}

#[test]
fn idle_window_arms_no_timer_across_move_or_resize() {
    let t0 = crate::time::now();
    let mut state = ModalTickState::default();
    assert!(!state.in_size_move());

    assert!(collect(step_modal_tick(&mut state, ModalTickEvent::EnterSizeMove { now: t0 })).is_empty());
    assert_eq!(state, ModalTickState::InLoopIdle);
    assert!(state.in_size_move());

    // Repeated idle updates while holding still never arm a timer.
    assert!(collect(step_modal_tick(&mut state, ModalTickEvent::SetDemand {
        demand: ModalDemand::Idle,
        now: t0 + Duration::from_millis(50),
    })).is_empty());
    assert_eq!(state, ModalTickState::InLoopIdle);

    // Exiting while idle emits no KillTimer.
    assert!(collect(step_modal_tick(&mut state, ModalTickEvent::ExitSizeMove)).is_empty());
    assert_eq!(state, ModalTickState::Outside { demand: ModalDemand::Idle });
    assert!(!state.in_size_move());
}

#[test]
fn animating_window_arms_on_enter_ticks_without_reset_and_disarms_on_exit() {
    let t0 = crate::time::now();
    let mut state = ModalTickState::default();

    // Demand recorded outside the modal loop does zero Win32 work.
    assert!(collect(step_modal_tick(&mut state, ModalTickEvent::SetDemand {
        demand: ModalDemand::Continuous,
        now: t0,
    })).is_empty());
    assert_eq!(state, ModalTickState::Outside { demand: ModalDemand::Continuous });

    // Pressing and holding the title bar or border arms immediately at WM_ENTERSIZEMOVE.
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::EnterSizeMove { now: t0 + Duration::from_millis(4) })),
        vec![ModalTickEffect::ArmTimer { interval_ms: MODAL_TICK_INTERVAL_MS }],
    );
    assert_eq!(state, ModalTickState::InLoopArmed { mode: TimerMode::Continuous });

    // Duplicate EnterSizeMove is a no-op.
    assert!(collect(step_modal_tick(&mut state, ModalTickEvent::EnterSizeMove { now: t0 + Duration::from_millis(5) })).is_empty());

    // WM_TIMER invalidates so winit delivers RedrawRequested.
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::TimerTick { now: t0 + Duration::from_millis(12) })),
        vec![ModalTickEffect::Invalidate],
    );

    // Rapid frames or resize steps while still Continuous never reset the running timer.
    assert!(collect(step_modal_tick(&mut state, ModalTickEvent::SetDemand {
        demand: ModalDemand::Continuous,
        now: t0 + Duration::from_millis(13),
    })).is_empty());

    // Releasing kills the timer and remembers Continuous for an immediate second grab.
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::ExitSizeMove)),
        vec![ModalTickEffect::DisarmTimer],
    );
    assert_eq!(state, ModalTickState::Outside { demand: ModalDemand::Continuous });
    assert!(!state.in_size_move());

    // Stale queued WM_TIMER after ExitSizeMove does not invalidate; disarms defensively.
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::TimerTick { now: t0 + Duration::from_millis(20) })),
        vec![ModalTickEffect::DisarmTimer],
    );
}

#[test]
fn stops_timer_immediately_when_animation_settles_mid_hold_and_rearms_on_background_wake() {
    let t0 = crate::time::now();
    let mut state = ModalTickState::default();
    let _ = step_modal_tick(&mut state, ModalTickEvent::SetDemand { demand: ModalDemand::Continuous, now: t0 });
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::EnterSizeMove { now: t0 })),
        vec![ModalTickEffect::ArmTimer { interval_ms: MODAL_TICK_INTERVAL_MS }],
    );

    // Animation finishes while the pointer stays held still -> KillTimer immediately.
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::SetDemand {
            demand: ModalDemand::Idle,
            now: t0 + Duration::from_millis(100),
        })),
        vec![ModalTickEffect::DisarmTimer],
    );
    assert_eq!(state, ModalTickState::InLoopIdle);

    // Stale queued WM_TIMER arriving after settling does not invalidate.
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::TimerTick { now: t0 + Duration::from_millis(102) })),
        vec![ModalTickEffect::DisarmTimer],
    );

    // Background wake starts a new animation while still held -> arms timer again.
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::SetDemand {
            demand: ModalDemand::Continuous,
            now: t0 + Duration::from_millis(200),
        })),
        vec![ModalTickEffect::ArmTimer { interval_ms: MODAL_TICK_INTERVAL_MS }],
    );
    assert_eq!(state, ModalTickState::InLoopArmed { mode: TimerMode::Continuous });
}

#[test]
fn scheduled_spinner_and_caret_timers_pace_accurately_and_recover_from_early_fire() {
    let t0 = crate::time::now();
    let mut state = ModalTickState::default();

    // 60 Hz Spinner (`Cycle { fps: 60.0 }`): next tick 16.67 ms after t0.
    let spinner_due = t0 + Duration::from_micros(16_667);
    let _ = step_modal_tick(&mut state, ModalTickEvent::SetDemand {
        demand: ModalDemand::At(spinner_due),
        now: t0,
    });

    // Press title bar at t0 + 5 ms -> ~11.67 ms remaining -> rounds up to 12 ms.
    let enter = t0 + Duration::from_millis(5);
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::EnterSizeMove { now: enter })),
        vec![ModalTickEffect::ArmTimer { interval_ms: 12 }],
    );

    // Tick arrives at t0 + 17 ms -> invalidates; spinner schedules next frame at t0 + 33.33 ms.
    let tick1 = t0 + Duration::from_millis(17);
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::TimerTick { now: tick1 })),
        vec![ModalTickEffect::Invalidate],
    );
    let spinner_due2 = t0 + Duration::from_micros(33_334);
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::SetDemand {
            demand: ModalDemand::At(spinner_due2),
            now: tick1,
        })),
        vec![ModalTickEffect::ArmTimer { interval_ms: 17 }],
    );

    // Next steady tick arrives at t0 + 34 ms; paint finishes 2 ms later scheduling t0 + 50 ms:
    // existing 17 ms repeating timer will fire at t0 + 51 ms -> kept without resetting SetTimer.
    let tick2 = t0 + Duration::from_millis(34);
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::TimerTick { now: tick2 })),
        vec![ModalTickEffect::Invalidate],
    );
    let spinner_due3 = t0 + Duration::from_micros(50_000);
    assert!(collect(step_modal_tick(&mut state, ModalTickEvent::SetDemand {
        demand: ModalDemand::At(spinner_due3),
        now: tick2 + Duration::from_millis(2),
    })).is_empty());

    // Spinner unmounts, leaving only a 500 ms caret blink -> slows timer from 17 ms to 500 ms.
    let caret_start = tick2 + Duration::from_millis(20);
    let caret_due = caret_start + Duration::from_millis(500);
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::SetDemand {
            demand: ModalDemand::At(caret_due),
            now: caret_start,
        })),
        vec![ModalTickEffect::ArmTimer { interval_ms: 500 }],
    );

    // Rapid resize steps while waiting for the same caret deadline do not reset the timer.
    assert!(collect(step_modal_tick(&mut state, ModalTickEvent::SetDemand {
        demand: ModalDemand::At(caret_due),
        now: caret_start + Duration::from_millis(120),
    })).is_empty());

    // If Windows delivers WM_TIMER 5 ms early, the repeating timer's next fire is 500 ms away,
    // so re-evaluating the still-pending deadline immediately re-arms a short 8 ms tick.
    let early = caret_due - Duration::from_millis(5);
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::TimerTick { now: early })),
        vec![ModalTickEffect::Invalidate],
    );
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::SetDemand {
            demand: ModalDemand::At(caret_due),
            now: early,
        })),
        vec![ModalTickEffect::ArmTimer { interval_ms: MODAL_TICK_INTERVAL_MS }],
    );

    // Escalating from Scheduled to Continuous immediately arms the 8 ms cadence (or keeps if already 8 ms).
    let far_due = early + Duration::from_secs(10);
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::SetDemand {
            demand: ModalDemand::At(far_due),
            now: early,
        })),
        vec![ModalTickEffect::ArmTimer { interval_ms: 10_000 }],
    );
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::SetDemand {
            demand: ModalDemand::Continuous,
            now: early + Duration::from_millis(10),
        })),
        vec![ModalTickEffect::ArmTimer { interval_ms: MODAL_TICK_INTERVAL_MS }],
    );

    // De-escalating from Continuous down to Scheduled slows the timer back down.
    let back_due = early + Duration::from_millis(610);
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::SetDemand {
            demand: ModalDemand::At(back_due),
            now: early + Duration::from_millis(110),
        })),
        vec![ModalTickEffect::ArmTimer { interval_ms: 500 }],
    );
}

#[test]
fn scheduled_interval_clamps_past_and_huge_deadlines_and_destroy_disarms() {
    let t0 = crate::time::now();
    let mut state = ModalTickState::default();

    // Already-overdue deadline clamps to MODAL_TICK_INTERVAL_MS.
    let _ = step_modal_tick(&mut state, ModalTickEvent::SetDemand {
        demand: ModalDemand::At(t0),
        now: t0,
    });
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::EnterSizeMove {
            now: t0 + Duration::from_millis(50),
        })),
        vec![ModalTickEffect::ArmTimer { interval_ms: MODAL_TICK_INTERVAL_MS }],
    );

    // Extremely far deadline clamps to Windows USER_TIMER_MAXIMUM.
    let huge_due = t0 + Duration::from_secs(u64::from(MODAL_TICK_MAX_MS));
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::SetDemand {
            demand: ModalDemand::At(huge_due),
            now: t0 + Duration::from_millis(50),
        })),
        vec![ModalTickEffect::ArmTimer { interval_ms: MODAL_TICK_MAX_MS }],
    );

    // WM_NCDESTROY while armed immediately disarms and resets to Outside(Idle).
    assert_eq!(
        collect(step_modal_tick(&mut state, ModalTickEvent::Destroy)),
        vec![ModalTickEffect::DisarmTimer],
    );
    assert_eq!(state, ModalTickState::Outside { demand: ModalDemand::Idle });
    assert!(collect(step_modal_tick(&mut state, ModalTickEvent::Destroy)).is_empty());
}

#[test]
fn pending_surface_resize_flag_tracks_and_consumes_once_per_hwnd() {
    use super::{set_pending_surface_resize, take_pending_surface_resize};

    let hwnd_a = std::ptr::without_provenance_mut(0x1_0001);
    let hwnd_b = std::ptr::without_provenance_mut(0x1_0002);

    assert!(!take_pending_surface_resize(hwnd_a));
    set_pending_surface_resize(hwnd_a, true);
    assert!(!take_pending_surface_resize(hwnd_b));
    assert!(take_pending_surface_resize(hwnd_a));
    assert!(!take_pending_surface_resize(hwnd_a));

    set_pending_surface_resize(hwnd_a, true);
    set_pending_surface_resize(hwnd_a, false);
    assert!(!take_pending_surface_resize(hwnd_a));
}
