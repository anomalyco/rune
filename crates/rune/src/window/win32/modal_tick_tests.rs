use std::time::Duration;

use super::{ModalDemandInputs, compute_modal_demand};
use crate::machine::{Effects, Seq};
use crate::platform::win32::{
    MODAL_TICK_INTERVAL_MS, ModalDemand, ModalTickEffect, ModalTickEvent, ModalTickState,
    step_modal_tick,
};
use crate::window::win32::resize_sync::{
    DETACH_DWM_FRAMES, Effect as SyncEffect, Eligibility, Event as SyncEvent, State as SyncState,
    step as step_resize_sync,
};

fn collect_modal(effects: Effects<ModalTickEffect>) -> Vec<ModalTickEffect> {
    effects.into_iter().collect()
}

fn collect_sync(effects: Effects<SyncEffect>) -> Vec<SyncEffect> {
    effects.into_iter().collect()
}

fn eligible(opt_in: bool) -> Eligibility {
    Eligibility {
        opt_in,
        opaque: true,
        overlay: false,
        dxgi_from_visual: true,
        handed_over: true,
        d3d12_live: true,
        hardware_adapter: true,
        supported_format: true,
    }
}

#[test]
fn policy_never_arms_for_non_drawable_or_idle_windows() {
    let due = crate::time::now() + Duration::from_millis(16);
    assert_eq!(
        compute_modal_demand(ModalDemandInputs {
            drawable: false,
            resize_sync_priming: true,
            active_motion: true,
            redraw_pending: true,
            next_deadline: Some(due),
        }),
        ModalDemand::Idle,
    );
    assert_eq!(
        compute_modal_demand(ModalDemandInputs {
            drawable: true,
            resize_sync_priming: false,
            active_motion: false,
            redraw_pending: false,
            next_deadline: None,
        }),
        ModalDemand::Idle,
    );
}

#[test]
fn policy_prioritizes_continuous_over_scheduled_and_respects_deadlines() {
    let due = crate::time::now() + Duration::from_millis(500);
    assert_eq!(
        compute_modal_demand(ModalDemandInputs {
            drawable: true,
            resize_sync_priming: false,
            active_motion: true,
            redraw_pending: false,
            next_deadline: Some(due),
        }),
        ModalDemand::Continuous,
    );
    assert_eq!(
        compute_modal_demand(ModalDemandInputs {
            drawable: true,
            resize_sync_priming: true,
            active_motion: false,
            redraw_pending: false,
            next_deadline: None,
        }),
        ModalDemand::Continuous,
    );
    assert_eq!(
        compute_modal_demand(ModalDemandInputs {
            drawable: true,
            resize_sync_priming: false,
            active_motion: false,
            redraw_pending: true,
            next_deadline: None,
        }),
        ModalDemand::Continuous,
    );
    assert_eq!(
        compute_modal_demand(ModalDemandInputs {
            drawable: true,
            resize_sync_priming: false,
            active_motion: false,
            redraw_pending: false,
            next_deadline: Some(due),
        }),
        ModalDemand::At(due),
    );
}

#[test]
fn held_move_and_held_resize_with_resize_sync_off_keep_animations_and_spinners_running() {
    let t0 = crate::time::now();
    let mut modal = ModalTickState::default();
    let mut sync_seq = Seq::default();
    let mut sync_state = SyncState::Idle;
    let elig = eligible(false);

    // Continuous animation (e.g. Loader) running before pressing the title bar.
    let demand = compute_modal_demand(ModalDemandInputs {
        drawable: true,
        resize_sync_priming: sync_state.is_priming(),
        active_motion: true,
        redraw_pending: true,
        next_deadline: None,
    });
    assert!(collect_modal(step_modal_tick(&mut modal, ModalTickEvent::SetDemand { demand, now: t0 })).is_empty());

    // WM_ENTERSIZEMOVE with ResizeSync::Off: resize_sync stays Idle, modal timer arms immediately.
    assert!(collect_sync(step_resize_sync(&mut sync_seq, &mut sync_state, SyncEvent::EnterSizeMove { eligibility: elig })).is_empty());
    assert_eq!(sync_state, SyncState::Idle);
    assert_eq!(
        collect_modal(step_modal_tick(&mut modal, ModalTickEvent::EnterSizeMove { now: t0 })),
        vec![ModalTickEffect::ArmTimer { interval_ms: MODAL_TICK_INTERVAL_MS }],
    );

    // Held move (zero WM_SIZE messages): WM_TIMER drives frames continuously.
    assert_eq!(
        collect_modal(step_modal_tick(&mut modal, ModalTickEvent::TimerTick { now: t0 + Duration::from_millis(10) })),
        vec![ModalTickEffect::Invalidate],
    );

    // Loader stops, leaving only a 60 Hz Spinner (`next_deadline` at +17 ms): timer paces to 17 ms.
    let t1 = t0 + Duration::from_millis(10);
    let spinner_due = t1 + Duration::from_millis(17);
    let spinner_demand = compute_modal_demand(ModalDemandInputs {
        drawable: true,
        resize_sync_priming: false,
        active_motion: false,
        redraw_pending: false,
        next_deadline: Some(spinner_due),
    });
    assert_eq!(
        collect_modal(step_modal_tick(&mut modal, ModalTickEvent::SetDemand { demand: spinner_demand, now: t1 })),
        vec![ModalTickEffect::ArmTimer { interval_ms: 17 }],
    );
    assert_eq!(
        collect_modal(step_modal_tick(&mut modal, ModalTickEvent::TimerTick { now: spinner_due })),
        vec![ModalTickEffect::Invalidate],
    );

    // WM_EXITSIZEMOVE kills the timer cleanly.
    assert_eq!(
        collect_modal(step_modal_tick(&mut modal, ModalTickEvent::ExitSizeMove)),
        vec![ModalTickEffect::DisarmTimer],
    );
}

#[test]
fn resize_sync_on_animates_before_first_size_step_during_move_and_during_priming() {
    let t0 = crate::time::now();
    let mut modal = ModalTickState::default();
    let mut sync_seq = Seq::default();
    let mut sync_state = SyncState::Idle;
    let elig = eligible(true);

    // 1. Animating window pressed and held BEFORE any resize step (or during a pure move).
    let anim = compute_modal_demand(ModalDemandInputs {
        drawable: true,
        resize_sync_priming: false,
        active_motion: true,
        redraw_pending: true,
        next_deadline: None,
    });
    let _ = step_modal_tick(&mut modal, ModalTickEvent::SetDemand { demand: anim, now: t0 });
    assert!(collect_sync(step_resize_sync(&mut sync_seq, &mut sync_state, SyncEvent::EnterSizeMove { eligibility: elig })).is_empty());
    assert_eq!(sync_state, SyncState::Entering);
    assert_eq!(
        collect_modal(step_modal_tick(&mut modal, ModalTickEvent::EnterSizeMove { now: t0 })),
        vec![ModalTickEffect::ArmTimer { interval_ms: MODAL_TICK_INTERVAL_MS }],
    );
    // Ticks fire immediately while still in SyncState::Entering (zero D3D11 drag started yet).
    assert_eq!(
        collect_modal(step_modal_tick(&mut modal, ModalTickEvent::TimerTick { now: t0 + Duration::from_millis(8) })),
        vec![ModalTickEffect::Invalidate],
    );
    assert_eq!(sync_state, SyncState::Entering);

    // First resize step starts Dragging(Priming): timer stays armed without resetting.
    let t1 = t0 + Duration::from_millis(20);
    assert_eq!(
        collect_sync(step_resize_sync(&mut sync_seq, &mut sync_state, SyncEvent::Resize {
            size: (820, 600),
            eligibility: elig,
        })),
        vec![SyncEffect::BeginDrag { size: (820, 600) }],
    );
    assert!(collect_sync(step_resize_sync(&mut sync_seq, &mut sync_state, SyncEvent::DragStarted {
        size: (820, 600),
        dwm_frame: 100,
    })).is_empty());
    assert!(sync_state.is_priming());

    // Even if the UI animation stops during Priming, priming keeps the timer armed until detach.
    let priming_only = compute_modal_demand(ModalDemandInputs {
        drawable: true,
        resize_sync_priming: sync_state.is_priming(),
        active_motion: false,
        redraw_pending: false,
        next_deadline: None,
    });
    assert_eq!(priming_only, ModalDemand::Continuous);
    assert!(collect_modal(step_modal_tick(&mut modal, ModalTickEvent::SetDemand { demand: priming_only, now: t1 })).is_empty());

    // Once DWM advances by DETACH_DWM_FRAMES and detaches, idle window immediately disarms timer.
    assert_eq!(
        collect_sync(step_resize_sync(&mut sync_seq, &mut sync_state, SyncEvent::DragFramePresented {
            dwm_frame: Some(100 + DETACH_DWM_FRAMES),
        })),
        vec![SyncEffect::DetachDcomp],
    );
    assert!(!sync_state.is_priming());
    assert!(sync_state.is_dragging());
    let settled = compute_modal_demand(ModalDemandInputs {
        drawable: true,
        resize_sync_priming: sync_state.is_priming(),
        active_motion: false,
        redraw_pending: false,
        next_deadline: None,
    });
    assert_eq!(settled, ModalDemand::Idle);
    assert_eq!(
        collect_modal(step_modal_tick(&mut modal, ModalTickEvent::SetDemand {
            demand: settled,
            now: t1 + Duration::from_millis(16),
        })),
        vec![ModalTickEffect::DisarmTimer],
    );

    // WM_EXITSIZEMOVE leaves cleanly with no extra DisarmTimer (already disarmed).
    assert!(collect_modal(step_modal_tick(&mut modal, ModalTickEvent::ExitSizeMove)).is_empty());
    let exit_effects = collect_sync(step_resize_sync(&mut sync_seq, &mut sync_state, SyncEvent::ExitSizeMove {
        now: t1 + Duration::from_millis(30),
    }));
    assert_eq!(exit_effects.len(), 2);
    assert!(sync_state.is_leaving());
}

#[test]
fn resize_sync_on_idle_window_arms_zero_timers_during_move_and_before_first_resize() {
    let t0 = crate::time::now();
    let mut modal = ModalTickState::default();
    let mut sync_seq = Seq::default();
    let mut sync_state = SyncState::Idle;
    let elig = eligible(true);

    let idle = compute_modal_demand(ModalDemandInputs {
        drawable: true,
        resize_sync_priming: false,
        active_motion: false,
        redraw_pending: false,
        next_deadline: None,
    });
    assert_eq!(idle, ModalDemand::Idle);
    let _ = step_modal_tick(&mut modal, ModalTickEvent::SetDemand { demand: idle, now: t0 });

    // Pure move on an idle ResizeSync::On window: zero timers, zero GPU work.
    let _ = step_resize_sync(&mut sync_seq, &mut sync_state, SyncEvent::EnterSizeMove { eligibility: elig });
    assert!(collect_modal(step_modal_tick(&mut modal, ModalTickEvent::EnterSizeMove { now: t0 })).is_empty());
    assert!(collect_modal(step_modal_tick(&mut modal, ModalTickEvent::ExitSizeMove)).is_empty());
    let _ = step_resize_sync(&mut sync_seq, &mut sync_state, SyncEvent::ExitSizeMove { now: t0 + Duration::from_millis(100) });
    assert_eq!(sync_state, SyncState::Idle);
}

#[test]
fn resize_sync_fallback_mid_drag_keeps_timer_when_animating_and_disarms_when_idle() {
    let t0 = crate::time::now();
    let mut modal = ModalTickState::default();
    let mut sync_seq = Seq::default();
    let mut sync_state = SyncState::Idle;
    let elig = eligible(true);

    // Enter idle, start resize drag (Priming arms timer), then fallback while still idle.
    let _ = step_resize_sync(&mut sync_seq, &mut sync_state, SyncEvent::EnterSizeMove { eligibility: elig });
    assert!(collect_modal(step_modal_tick(&mut modal, ModalTickEvent::EnterSizeMove { now: t0 })).is_empty());
    let _ = step_resize_sync(&mut sync_seq, &mut sync_state, SyncEvent::Resize { size: (640, 480), eligibility: elig });
    let _ = step_resize_sync(&mut sync_seq, &mut sync_state, SyncEvent::DragStarted { size: (640, 480), dwm_frame: 10 });
    assert_eq!(
        collect_modal(step_modal_tick(&mut modal, ModalTickEvent::SetDemand {
            demand: compute_modal_demand(ModalDemandInputs {
                drawable: true,
                resize_sync_priming: sync_state.is_priming(),
                active_motion: false,
                redraw_pending: false,
                next_deadline: None,
            }),
            now: t0 + Duration::from_millis(5),
        })),
        vec![ModalTickEffect::ArmTimer { interval_ms: MODAL_TICK_INTERVAL_MS }],
    );
    // Mid-drag failure while idle -> sync_state returns to Idle, modal timer immediately disarms.
    assert_eq!(
        collect_sync(step_resize_sync(&mut sync_seq, &mut sync_state, SyncEvent::DragFailed)),
        vec![SyncEffect::AttachDcomp, SyncEffect::ReleaseDragResources],
    );
    assert_eq!(
        collect_modal(step_modal_tick(&mut modal, ModalTickEvent::SetDemand {
            demand: compute_modal_demand(ModalDemandInputs {
                drawable: true,
                resize_sync_priming: sync_state.is_priming(),
                active_motion: false,
                redraw_pending: false,
                next_deadline: None,
            }),
            now: t0 + Duration::from_millis(10),
        })),
        vec![ModalTickEffect::DisarmTimer],
    );

    // If an animation starts while still held after fallback, timer arms and drives normal flip-model frames.
    assert_eq!(
        collect_modal(step_modal_tick(&mut modal, ModalTickEvent::SetDemand {
            demand: compute_modal_demand(ModalDemandInputs {
                drawable: true,
                resize_sync_priming: false,
                active_motion: true,
                redraw_pending: false,
                next_deadline: None,
            }),
            now: t0 + Duration::from_millis(15),
        })),
        vec![ModalTickEffect::ArmTimer { interval_ms: MODAL_TICK_INTERVAL_MS }],
    );
    assert_eq!(
        collect_modal(step_modal_tick(&mut modal, ModalTickEvent::TimerTick { now: t0 + Duration::from_millis(23) })),
        vec![ModalTickEffect::Invalidate],
    );
    assert_eq!(
        collect_modal(step_modal_tick(&mut modal, ModalTickEvent::Destroy)),
        vec![ModalTickEffect::DisarmTimer],
    );
}

#[test]
fn pending_resize_suppresses_stale_modal_timer_when_clock_or_slot_owns_wake() {
    use super::needs_modal_resize_or_stale_tick;

    // Staged resize sets rt.stale() via set_viewport; suppress the 8 ms modal timer while the
    // compositor clock or DXGI waitable Slot already owns the wake.
    assert!(!needs_modal_resize_or_stale_tick(false, false, false));
    assert!(!needs_modal_resize_or_stale_tick(false, false, true));
    assert!(!needs_modal_resize_or_stale_tick(false, true, true));
    assert!(!needs_modal_resize_or_stale_tick(true, true, true));
    assert_eq!(
        compute_modal_demand(ModalDemandInputs {
            drawable: true,
            resize_sync_priming: false,
            active_motion: needs_modal_resize_or_stale_tick(true, true, true),
            redraw_pending: false,
            next_deadline: None,
        }),
        ModalDemand::Idle,
    );

    // Unpaced/fallback pending resizes and non-resize stale layouts keep continuous demand.
    assert!(needs_modal_resize_or_stale_tick(false, true, false));
    assert!(needs_modal_resize_or_stale_tick(true, true, false));
    assert!(needs_modal_resize_or_stale_tick(true, false, false));
    assert!(needs_modal_resize_or_stale_tick(true, false, true));
    assert_eq!(
        compute_modal_demand(ModalDemandInputs {
            drawable: true,
            resize_sync_priming: false,
            active_motion: needs_modal_resize_or_stale_tick(true, true, false),
            redraw_pending: false,
            next_deadline: None,
        }),
        ModalDemand::Continuous,
    );
}
