use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::*;
use crate::machine::Effects;

fn armed_at(t0: Instant) -> WebRafState {
    let mut state = WebRafState::default();
    assert_eq!(
        step_web_raf(&mut state, WebRafEvent::RequestRedraw { now: t0 }),
        Effects::one(WebRafEffect::RequestRedraw),
    );
    state
}

#[test]
fn armed_does_not_stall_early_and_duplicate_request_preserves_since() {
    let t0 = crate::time::now();
    let mut state = armed_at(t0);
    assert_eq!(state.phase, WebRafPhase::Armed { since: t0 });

    // Repeat redraw requests while armed must not push back `since`.
    let t_dup = t0 + Duration::from_millis(120);
    assert_eq!(
        step_web_raf(&mut state, WebRafEvent::RequestRedraw { now: t_dup }),
        Effects::one(WebRafEffect::RequestRedraw),
    );
    assert_eq!(state.phase, WebRafPhase::Armed { since: t0 });

    let before = t0 + WEB_RAF_STALL - Duration::from_millis(1);
    assert!(!check_web_raf_stall(&mut state, false, false, before));
    assert_eq!(state.phase, WebRafPhase::Armed { since: t0 });
    assert!(!web_canvas_wake_covered(state, false, false));
    assert!(!web_timer_wake_covered(state, false, false));

    // At exactly `t0 + WEB_RAF_STALL` (even though `t_dup` was only 130 ms earlier), stall fires once.
    let at_stall = t0 + WEB_RAF_STALL;
    assert!(check_web_raf_stall(&mut state, false, false, at_stall));
    assert_eq!(state.phase, WebRafPhase::Stalled { dirty: true });
    assert!(!check_web_raf_stall(&mut state, false, false, at_stall + Duration::from_secs(1)));
}

#[test]
fn stalled_requires_visible_unsuspended_and_routes_covered_wakes_and_timers() {
    let t0 = crate::time::now();
    let overdue = t0 + WEB_RAF_STALL + Duration::from_millis(50);

    // Hidden or suspended canvases are already covered; do not promote them into Stalled.
    let mut hidden_state = armed_at(t0);
    assert!(!check_web_raf_stall(&mut hidden_state, true, false, overdue));
    assert_eq!(hidden_state.phase, WebRafPhase::Armed { since: t0 });

    let mut suspended_state = armed_at(t0);
    assert!(!check_web_raf_stall(&mut suspended_state, false, true, overdue));
    assert_eq!(suspended_state.phase, WebRafPhase::Armed { since: t0 });

    // Visible, unoccluded, non-suspended canvas promotes to Stalled without visibilitychange/Occluded.
    let mut state = armed_at(t0);
    assert!(check_web_raf_stall(&mut state, false, false, overdue));
    assert!(web_canvas_wake_covered(state, false, false));
    assert!(web_timer_wake_covered(state, false, false));

    // While stalled, CoveredDirty and RequestRedraw keep Stalled { dirty: true } (never back to Armed).
    assert!(step_web_raf(&mut state, WebRafEvent::CoveredDirty).is_empty());
    assert_eq!(state.phase, WebRafPhase::Stalled { dirty: true });
    assert_eq!(
        step_web_raf(&mut state, WebRafEvent::RequestRedraw { now: overdue + Duration::from_millis(10) }),
        Effects::one(WebRafEffect::RequestRedraw),
    );
    assert_eq!(state.phase, WebRafPhase::Stalled { dirty: true });
    assert!(!state.is_armed());

    // `about_to_wait` schedules WaitUntil for due hidden timers and CoveredTrim instead of WaitOnly.
    let frame_floor = crate::window::TIMER_FRAME.as_secs_f64();
    assert_eq!(
        plan_canvas_wake(state, false, false, Some(2.5), 1.0, 1.0),
        CanvasWakeAction::WaitUntil(2.5),
    );
    assert_eq!(
        plan_canvas_wake(state, false, false, Some(0.5), 1.0, 1.0),
        CanvasWakeAction::WaitUntil(1.0 + frame_floor),
    );
    assert_eq!(
        plan_canvas_wake_with_cap(state, false, false, Some(10.0), None, Some(1.5), Some(31.0), None, 1.0, 1.0),
        CanvasWakeAction::WaitUntil(10.0),
    );
    assert_eq!(
        plan_canvas_wake_with_cap(state, false, false, None, None, Some(1.5), Some(31.0), None, 1.0, 1.0),
        CanvasWakeAction::WaitUntil(31.0),
    );
    assert_eq!(
        plan_canvas_wake_with_cap(state, false, false, None, None, Some(1.5), None, None, 1.0, 1.0),
        CanvasWakeAction::WaitOnly,
    );
}

#[test]
fn stalled_interacts_cleanly_with_occlusion_and_recovers_on_redraw_delivered() {
    let t0 = crate::time::now();
    let t_stall = t0 + WEB_RAF_STALL;
    let mut cap = FrameCap::new(None, None, true);
    let mut rest_state = Rest::default();

    // Spurious Occluded(false) while Stalled preserves Stalled and does not clear CoveredTrim.
    let mut state = armed_at(t0);
    assert!(check_web_raf_stall(&mut state, false, false, t_stall));
    assert!(step_covered_trim(&mut state.covered_trim, CoveredTrimEvent::CoveredWake { now: t_stall }).is_empty());
    let occ_false = step_web_occluded(&mut state, &mut cap, &mut rest_state, false, false, false);
    assert!(!occ_false.reveal_redraw);
    assert_eq!(state.phase, WebRafPhase::Stalled { dirty: true });
    assert!(state.covered_trim.deadline().is_some());

    // RedrawDelivered recovers Stalled -> Idle and emits RecoveredFromStall once.
    assert_eq!(
        step_web_raf(&mut state, WebRafEvent::RedrawDelivered),
        Effects::one(WebRafEffect::RecoveredFromStall),
    );
    assert_eq!(state.phase, WebRafPhase::Idle);
    assert!(!web_canvas_wake_covered(state, false, false));
    assert!(step_web_raf(&mut state, WebRafEvent::RedrawDelivered).is_empty());

    // Occluded(true) from Stalled transitions to Occluded { dirty: true }.
    let mut occ_state = armed_at(t0);
    assert!(check_web_raf_stall(&mut occ_state, false, false, t_stall));
    assert!(step_web_raf(&mut occ_state, WebRafEvent::Occluded(true)).is_empty());
    assert_eq!(occ_state.phase, WebRafPhase::Occluded { dirty: true });
    assert_eq!(
        step_web_raf(&mut occ_state, WebRafEvent::Occluded(false)),
        Effects::one(WebRafEffect::NeedsRedraw),
    );
    assert_eq!(occ_state.phase, WebRafPhase::Idle);
}

#[test]
fn stall_remaining_helper_matches_phase_and_earliest_across_canvases() {
    let t0 = crate::time::now();
    let idle = WebRafState::default();
    let armed_a = armed_at(t0);
    let armed_b = armed_at(t0 + Duration::from_millis(100));
    let mut occluded = WebRafState::default();
    let _ = step_web_raf(&mut occluded, WebRafEvent::Occluded(true));
    let mut stalled = armed_at(t0);
    assert!(check_web_raf_stall(&mut stalled, false, false, t0 + WEB_RAF_STALL));

    let t1 = t0 + Duration::from_millis(160);
    assert_eq!(web_raf_stall_remaining(idle, false, false, t1), None);
    assert_eq!(web_raf_stall_remaining(occluded, false, false, t1), None);
    assert_eq!(web_raf_stall_remaining(stalled, false, false, t1), None);
    assert_eq!(web_raf_stall_remaining(armed_a, true, false, t1), None);
    assert_eq!(web_raf_stall_remaining(armed_a, false, true, t1), None);
    assert_eq!(web_raf_stall_remaining(armed_a, false, false, t1), Some(Duration::from_millis(90)));
    assert_eq!(web_raf_stall_remaining(armed_b, false, false, t1), Some(Duration::from_millis(190)));

    let earliest = [
        web_raf_stall_remaining(idle, false, false, t1),
        web_raf_stall_remaining(armed_b, false, false, t1),
        web_raf_stall_remaining(armed_a, false, false, t1),
        web_raf_stall_remaining(stalled, false, false, t1),
    ]
    .into_iter()
    .flatten()
    .min();
    assert_eq!(earliest, Some(Duration::from_millis(90)));

    // Overdue armed canvas reports Duration::ZERO until promoted.
    assert_eq!(
        web_raf_stall_remaining(armed_a, false, false, t0 + WEB_RAF_STALL + Duration::from_millis(40)),
        Some(Duration::ZERO),
    );
}

#[test]
fn inline_stall_promotion_polls_queued_app_wake_immediately_without_hiding() {
    struct State {
        rx: std::sync::mpsc::Receiver<u32>,
        received: Vec<u32>,
        waker: Option<crate::Waker>,
    }

    let (tx, rx) = std::sync::mpsc::channel();
    let mut spec = crate::AppSpec::without_init("web-raf-stall", (160.0, 60.0), |s: &State, _| {
        crate::el().size(20.0 + s.received.len() as f32 * 4.0, 20.0).fill(crate::Color::WHITE)
    });
    spec.setup = Some(|s: &mut State, waker| s.waker = Some(waker));
    spec.poll = Some(|s: &mut State, _, _| {
        let mut changed = false;
        while let Ok(v) = s.rx.try_recv() {
            s.received.push(v);
            changed = true;
        }
        changed
    });
    let app = spec.with_state(State { rx, received: Vec::new(), waker: None });
    let wakes = Arc::new(AtomicUsize::new(0));
    let (mut rt, shared, _, _, _) = super::super::start_web_runtime(
        app,
        (160.0, 60.0),
        crate::Env::default(),
        Arc::new({
            let w = Arc::clone(&wakes);
            move || { w.fetch_add(1, Ordering::AcqRel); }
        }),
        Arc::new(|| {}),
    );
    let t0 = crate::time::now();
    rt.wall_start = Some(t0);
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.frame(0.0);
    let waker = rt.state.waker.clone().expect("setup waker");
    let _ = shared.core.take_window();

    let mut raf = WebRafState::default();
    let mut cap = FrameCap::new(None, None, true);

    // Wake 1 while visible and idle runs TryQuietAppPoll and arms rAF at t0.
    tx.send(1).unwrap();
    waker();
    let req1 = shared.core.take_window();
    let out1 = rt.with_scoped_driver(|core, drv| {
        apply_web_app_wake(core, drv, WebAppWakeInput {
            is_app_wake: true,
            covered: web_canvas_wake_covered(raf, false, false),
            host_changed: false,
            had_updates: false,
            updates_changed: false,
            explicit_wake: req1.woken,
            compositor_animating: false,
        })
    });
    assert!(out1.needs_redraw);
    assert_eq!(rt.state.received, vec![1]);
    let _ = request_web_redraw_capped(&mut raf, &mut cap, t0);
    assert_eq!(raf.phase, WebRafPhase::Armed { since: t0 });

    // Wake 2 arrives after WEB_RAF_STALL with rAF never delivered and hidden=false, suspended=false.
    let t_stall = t0 + WEB_RAF_STALL;
    assert!(check_web_raf_stall(&mut raf, false, false, t_stall));
    assert_eq!(raf.phase, WebRafPhase::Stalled { dirty: true });
    let covered = web_canvas_wake_covered(raf, false, false);
    assert!(covered);

    tx.send(2).unwrap();
    waker();
    let req2 = shared.core.take_window();
    let out2 = rt.with_scoped_driver(|core, drv| {
        apply_web_app_wake(core, drv, WebAppWakeInput {
            is_app_wake: true,
            covered,
            host_changed: false,
            had_updates: false,
            updates_changed: true,
            explicit_wake: req2.woken,
            compositor_animating: false,
        })
    });
    assert_eq!(out2.plan, WebAppWakePlan::Redraw { invalidate: false });
    assert!(!out2.needs_redraw);
    assert!(out2.covered_dirty);
    assert_eq!(rt.state.received, vec![1, 2]);
    assert_eq!(raf.phase, WebRafPhase::Stalled { dirty: true });
}
