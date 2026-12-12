use super::*;
use crate::machine::Effects;

#[test]
fn continuous_raf_suppresses_wait_until_and_arms_once_on_idle_settle() {
    let mut state = WebRafState::default();
    assert_eq!(state, WebRafState::Idle);

    // Requesting a redraw transitions Idle -> Armed and emits RequestRedraw.
    let effects = step_web_raf(&mut state, WebRafEvent::RequestRedraw);
    assert_eq!(effects, Effects::one(WebRafEffect::RequestRedraw));
    assert_eq!(state, WebRafState::Armed);

    // Across 120 continuous rAF frames with sliding scroll-hold / presenter deadlines (now + 8ms
    // or now + 100ms), `about_to_wait` stays on WaitOnly -> ControlFlow::Wait (zero WaitUntil churn).
    for frame in 0..120u32 {
        let elapsed = f64::from(frame) * (1.0 / 120.0);
        // rAF arrives -> Idle; frame settles and requests next rAF -> Armed.
        assert!(step_web_raf(&mut state, WebRafEvent::RedrawDelivered).is_empty());
        assert_eq!(state, WebRafState::Idle);
        let req = step_web_raf(&mut state, WebRafEvent::RequestRedraw);
        assert_eq!(req, Effects::one(WebRafEffect::RequestRedraw));
        assert_eq!(state, WebRafState::Armed);

        assert_eq!(
            plan_canvas_wake(state, false, false, Some(elapsed + 0.008), elapsed, elapsed),
            CanvasWakeAction::WaitOnly,
            "frame {frame}: armed visible rAF must suppress WaitUntil"
        );
        assert_eq!(
            plan_canvas_wake(state, false, false, Some(elapsed + 0.100), elapsed, elapsed),
            CanvasWakeAction::WaitOnly,
            "frame {frame}: armed visible rAF must suppress sliding scroll-hold deadline"
        );
    }

    // Frame 120 settles to idle: RedrawDelivered without a follow-up RequestRedraw leaves Idle.
    assert!(step_web_raf(&mut state, WebRafEvent::RedrawDelivered).is_empty());
    assert_eq!(state, WebRafState::Idle);
    assert_eq!(
        plan_canvas_wake(state, false, false, Some(1.100), 1.000, 1.000),
        CanvasWakeAction::WaitUntil(1.100),
        "idle settle must arm ControlFlow::WaitUntil once for the next deadline"
    );

    // Already-due deadline while idle and visible requests a redraw instead of a 0ms WaitUntil.
    assert_eq!(
        plan_canvas_wake(state, false, false, Some(0.950), 1.000, 1.000),
        CanvasWakeAction::RequestRedraw
    );
    // No deadline at all always stays on ControlFlow::Wait.
    assert_eq!(
        plan_canvas_wake(state, false, false, None, 1.000, 1.000),
        CanvasWakeAction::WaitOnly
    );
}

#[test]
fn hidden_suspended_and_occluded_tabs_never_suppress_wait_until_timers() {
    let mut state = WebRafState::Idle;
    let _ = step_web_raf(&mut state, WebRafEvent::RequestRedraw);
    assert_eq!(state, WebRafState::Armed);

    let frame_floor = crate::window::TIMER_FRAME.as_secs_f64();

    // Hidden tab (visibilitychange -> hidden) MUST arm WaitUntil even while raf_state is Armed!
    assert!(web_timer_wake_covered(state, true, false));
    assert_eq!(
        plan_canvas_wake(state, true, false, Some(5.0), 1.0, 1.0),
        CanvasWakeAction::WaitUntil(5.0),
        "hidden tab must arm WaitUntil for future background timer"
    );
    assert_eq!(
        plan_canvas_wake(state, true, false, Some(0.5), 1.0, 1.0),
        CanvasWakeAction::WaitUntil(1.0 + frame_floor),
        "hidden tab must floor overdue timer by TIMER_FRAME instead of spinning"
    );

    // Suspended 0x0 canvas MUST arm WaitUntil even while raf_state is Armed!
    assert!(web_timer_wake_covered(state, false, true));
    assert_eq!(
        plan_canvas_wake(state, false, true, Some(2.5), 1.0, 1.0),
        CanvasWakeAction::WaitUntil(2.5),
        "suspended canvas must arm WaitUntil"
    );

    // WindowEvent::Occluded(true) transitions Armed -> Occluded so timers are never suppressed
    // and timer expiry runs covered_wake() instead of requesting another paused rAF.
    assert!(step_web_raf(&mut state, WebRafEvent::Occluded(true)).is_empty());
    assert_eq!(state, WebRafState::Occluded);
    assert!(
        web_timer_wake_covered(state, false, false),
        "Occluded canvas must step expired timers via covered_wake() instead of paused rAF"
    );
    assert_eq!(
        plan_canvas_wake(state, false, false, Some(3.0), 1.0, 1.0),
        CanvasWakeAction::WaitUntil(3.0),
        "occluded canvas must arm WaitUntil for future timer"
    );
    assert_eq!(
        plan_canvas_wake(state, false, false, Some(0.5), 1.0, 1.0),
        CanvasWakeAction::WaitUntil(1.0 + frame_floor),
        "occluded canvas with overdue timer must arm floored WaitUntil rather than stalling on paused rAF"
    );

    // RequestRedraw while Occluded forwards the redraw request without leaving Occluded.
    let req = step_web_raf(&mut state, WebRafEvent::RequestRedraw);
    assert_eq!(req, Effects::one(WebRafEffect::RequestRedraw));
    assert_eq!(state, WebRafState::Occluded);

    // Un-occluding returns conservatively to Idle (never Armed), so a missed rAF never stalls timers.
    assert!(step_web_raf(&mut state, WebRafEvent::Occluded(false)).is_empty());
    assert_eq!(state, WebRafState::Idle);
    assert!(!web_timer_wake_covered(state, false, false));
    assert_eq!(
        plan_canvas_wake(state, false, false, Some(3.0), 1.0, 1.0),
        CanvasWakeAction::WaitUntil(3.0)
    );

    // Reset returns any state cleanly to Idle.
    let _ = step_web_raf(&mut state, WebRafEvent::RequestRedraw);
    assert_eq!(state, WebRafState::Armed);
    assert!(step_web_raf(&mut state, WebRafEvent::Reset).is_empty());
    assert_eq!(state, WebRafState::Idle);
}

#[test]
fn hidden_or_occluded_startup_initializes_occluded_and_never_deadlocks_wait() {
    assert_eq!(initial_web_raf_state(false, false), WebRafState::Idle);
    assert_eq!(initial_web_raf_state(true, false), WebRafState::Occluded);
    assert_eq!(initial_web_raf_state(false, true), WebRafState::Occluded);
    assert_eq!(initial_web_raf_state(true, true), WebRafState::Occluded);

    // A canvas started while hidden or pre-occluded stays Occluded even after start_app()'s
    // initial RequestRedraw, so ControlFlow::WaitUntil still arms for background timers.
    let mut hidden_start = initial_web_raf_state(false, true);
    assert_eq!(
        step_web_raf(&mut hidden_start, WebRafEvent::RequestRedraw),
        Effects::one(WebRafEffect::RequestRedraw)
    );
    assert_eq!(hidden_start, WebRafState::Occluded);
    assert!(web_timer_wake_covered(hidden_start, true, false));
    assert_eq!(
        plan_canvas_wake(hidden_start, true, false, Some(2.0), 0.1, 0.0),
        CanvasWakeAction::WaitUntil(2.0)
    );

    let mut offscreen_start = initial_web_raf_state(true, false);
    let _ = step_web_raf(&mut offscreen_start, WebRafEvent::RequestRedraw);
    assert_eq!(offscreen_start, WebRafState::Occluded);
    assert!(web_timer_wake_covered(offscreen_start, false, false));
    assert_eq!(
        plan_canvas_wake(offscreen_start, false, false, Some(2.0), 0.1, 0.0),
        CanvasWakeAction::WaitUntil(2.0)
    );
}

#[test]
fn multi_island_deadlines_are_never_starved_by_primary_armed_raf() {
    let mut primary = WebRafState::Idle;
    let _ = step_web_raf(&mut primary, WebRafEvent::RequestRedraw);
    let island_idle = WebRafState::Idle;
    let mut island_active = WebRafState::Idle;
    let _ = step_web_raf(&mut island_active, WebRafEvent::RequestRedraw);

    // Primary is in continuous 120 Hz rAF (WaitOnly), while sibling island is idle with a timer
    // at t = 1.25s: merging actions still preserves the island's WaitUntil deadline!
    let primary_action = plan_canvas_wake(primary, false, false, Some(1.10), 1.00, 1.00);
    let island_idle_action = plan_canvas_wake(island_idle, false, false, Some(1.25), 1.00, 1.00);
    let island_active_action =
        plan_canvas_wake(island_active, false, false, Some(1.05), 1.00, 1.00);

    assert_eq!(primary_action, CanvasWakeAction::WaitOnly);
    assert_eq!(island_idle_action, CanvasWakeAction::WaitUntil(1.25));
    assert_eq!(island_active_action, CanvasWakeAction::WaitOnly);

    let merged_deadline = [primary_action, island_idle_action, island_active_action]
        .into_iter()
        .filter_map(|a| match a {
            CanvasWakeAction::WaitUntil(t) => Some(t),
            CanvasWakeAction::WaitOnly | CanvasWakeAction::RequestRedraw => None,
        })
        .min_by(f64::total_cmp);
    assert_eq!(
        merged_deadline,
        Some(1.25),
        "idle island timer must still arm ControlFlow::WaitUntil while primary is rAF-armed"
    );
}

#[test]
fn expired_rest_deadline_reclaims_idle_without_arming_raf_when_no_frame_wake_due() {
    use std::time::Duration;
    use crate::window::rest::{REST_AFTER, step as step_rest};
    use crate::window::{Rest, RestEffect, RestEvent};

    let t0 = crate::time::now();
    let mut rest = Rest::default();
    let mut raf = WebRafState::Idle;

    // Draw while rAF is armed: rest deadline is suppressed while pacing to avoid 120 Hz WaitUntil churn.
    assert!(step_rest(&mut rest, RestEvent::Drew { now: t0, low: false }).is_empty());
    let _ = step_web_raf(&mut raf, WebRafEvent::RequestRedraw);
    assert_eq!(raf, WebRafState::Armed);
    assert_eq!(rest.wake_deadline(raf == WebRafState::Armed, t0), None);

    // Frame settles and rAF returns to Idle: 10 s rest deadline arms cleanly.
    let _ = step_web_raf(&mut raf, WebRafEvent::RedrawDelivered);
    assert_eq!(raf, WebRafState::Idle);
    let rest_due = rest
        .wake_deadline(raf == WebRafState::Armed, t0)
        .expect("idle canvas must arm Rest wake deadline");
    assert_eq!(merge_earliest_instant(None, Some(rest_due)), Some(rest_due));

    // ResumeTimeReached fires at rest_due with no app/frame deadline and clean on_rest (false):
    // GiveBackUnused runs, Rest transitions to Idle, and WebTimerResumeAction::Idle leaves rAF unarmed.
    let effects: Vec<_> = step_rest(&mut rest, RestEvent::Woke { now: rest_due })
        .into_iter()
        .collect();
    assert_eq!(effects, vec![RestEffect::GiveBackUnused]);
    assert_eq!(rest, Rest::Idle);
    assert_eq!(rest.wake_deadline(false, rest_due), None);
    assert_eq!(
        plan_timer_resume(raf, false, false, None, REST_AFTER.as_secs_f64(), 0.0, false),
        WebTimerResumeAction::Idle,
        "expired Rest deadline with no due frame timer must NOT arm rAF"
    );
    assert_eq!(raf, WebRafState::Idle);

    // If on_rest returned true (dirtied state), visible canvas requests a redraw while covered stays Idle.
    assert_eq!(
        plan_timer_resume(raf, false, false, None, REST_AFTER.as_secs_f64(), 0.0, true),
        WebTimerResumeAction::RequestRedraw
    );
    assert_eq!(
        plan_timer_resume(WebRafState::Occluded, false, false, None, REST_AFTER.as_secs_f64(), 0.0, true),
        WebTimerResumeAction::Idle
    );

    // A later frame timer (t = 25 s) is preserved untouched when the 10 s Rest timer expires.
    let frame_at = t0 + Duration::from_secs(25);
    assert_eq!(merge_earliest_instant(Some(frame_at), Some(rest_due)), Some(rest_due));
    assert_eq!(
        plan_timer_resume(raf, false, false, Some(25.0), 10.0, 0.0, false),
        WebTimerResumeAction::Idle
    );
    assert_eq!(
        plan_timer_resume(raf, false, false, Some(25.0), 25.0, 0.0, false),
        WebTimerResumeAction::RequestRedraw
    );
    assert_eq!(
        plan_timer_resume(WebRafState::Occluded, false, false, Some(25.0), 25.0, 0.0, false),
        WebTimerResumeAction::CoveredWake
    );
}
