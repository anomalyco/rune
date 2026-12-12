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
    assert_eq!(state, WebRafState::Occluded { dirty: false });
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
    assert_eq!(state, WebRafState::Occluded { dirty: false });

    // Un-occluding a clean canvas returns conservatively to Idle without a spurious redraw.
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
    assert_eq!(
        initial_web_raf_state(true, false),
        WebRafState::Occluded { dirty: false }
    );
    assert_eq!(
        initial_web_raf_state(false, true),
        WebRafState::Occluded { dirty: false }
    );
    assert_eq!(
        initial_web_raf_state(true, true),
        WebRafState::Occluded { dirty: false }
    );

    // A canvas started while hidden or pre-occluded stays Occluded even after start_app()'s
    // initial RequestRedraw, so ControlFlow::WaitUntil still arms for background timers.
    let mut hidden_start = initial_web_raf_state(false, true);
    assert_eq!(
        step_web_raf(&mut hidden_start, WebRafEvent::RequestRedraw),
        Effects::one(WebRafEffect::RequestRedraw)
    );
    assert_eq!(hidden_start, WebRafState::Occluded { dirty: false });
    assert!(web_timer_wake_covered(hidden_start, true, false));
    assert_eq!(
        plan_canvas_wake(hidden_start, true, false, Some(2.0), 0.1, 0.0),
        CanvasWakeAction::WaitUntil(2.0)
    );

    let mut offscreen_start = initial_web_raf_state(true, false);
    let _ = step_web_raf(&mut offscreen_start, WebRafEvent::RequestRedraw);
    assert_eq!(offscreen_start, WebRafState::Occluded { dirty: false });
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
fn occluded_canvas_app_wake_runs_covered_while_visible_and_triggers_catch_up_redraw_on_dirty_reveal()
 {
    let mut state = WebRafState::Idle;
    assert!(
        !web_canvas_wake_covered(state, false, false),
        "visible, unoccluded, non-suspended idle canvas should request rAF redraw"
    );

    let _ = step_web_raf(&mut state, WebRafEvent::RequestRedraw);
    assert_eq!(state, WebRafState::Armed);
    assert!(!web_canvas_wake_covered(state, false, false));

    // Offscreen / occluded canvas while document is still visible (!hidden) and non-suspended:
    // browsers may pause rAF, so Wake::App and shared-state syncs must run covered_wake()
    // immediately instead of stalling on request_redraw().
    assert!(step_web_raf(&mut state, WebRafEvent::Occluded(true)).is_empty());
    assert_eq!(state, WebRafState::Occluded { dirty: false });
    assert!(
        web_canvas_wake_covered(state, false, false),
        "WebRafState::Occluded must treat canvas wake as covered even when visible and not suspended"
    );

    // Clean reveal (no dirty covered wake) restores Idle with no catch-up redraw effect.
    assert!(step_web_raf(&mut state, WebRafEvent::Occluded(false)).is_empty());
    assert_eq!(state, WebRafState::Idle);
    assert!(
        !web_canvas_wake_covered(state, false, false),
        "unoccluding canvas restores Idle and resumes normal rAF redraws"
    );

    // Dirty update while occluded: CoveredDirty marks Occluded { dirty: true }, duplicate
    // Occluded(true) preserves dirty, and Occluded(false) emits NeedsRedraw for catch-up paint.
    assert!(step_web_raf(&mut state, WebRafEvent::Occluded(true)).is_empty());
    assert!(step_web_raf(&mut state, WebRafEvent::CoveredDirty).is_empty());
    assert_eq!(state, WebRafState::Occluded { dirty: true });
    assert!(step_web_raf(&mut state, WebRafEvent::Occluded(true)).is_empty());
    assert_eq!(state, WebRafState::Occluded { dirty: true });
    assert_eq!(
        step_web_raf(&mut state, WebRafEvent::Occluded(false)),
        Effects::one(WebRafEffect::NeedsRedraw),
        "uncovering a dirty occluded canvas must emit NeedsRedraw so changes paint on reveal"
    );
    assert_eq!(state, WebRafState::Idle);

    // If a redraw actually delivered while occluded, dirty clears so later reveal does not double-draw.
    assert!(step_web_raf(&mut state, WebRafEvent::Occluded(true)).is_empty());
    assert!(step_web_raf(&mut state, WebRafEvent::CoveredDirty).is_empty());
    assert!(step_web_raf(&mut state, WebRafEvent::RedrawDelivered).is_empty());
    assert_eq!(state, WebRafState::Occluded { dirty: false });
    assert!(step_web_raf(&mut state, WebRafEvent::Occluded(false)).is_empty());
    assert_eq!(state, WebRafState::Idle);

    // Hidden or suspended canvases always deliver wakes via covered_wake().
    assert!(web_canvas_wake_covered(WebRafState::Idle, true, false));
    assert!(web_canvas_wake_covered(WebRafState::Idle, false, true));
    assert!(web_canvas_wake_covered(WebRafState::Armed, true, false));
    assert!(web_canvas_wake_covered(WebRafState::Armed, false, true));
}
#[test]
fn frame_cap_defers_unsteered_web_redraws_and_lifts_on_input_or_focus() {
    use std::time::Duration;
    use crate::app::ambient_period_from_fps;

    let t0 = crate::time::now();
    let p60 = ambient_period_from_fps(60.0);
    let p30 = ambient_period_from_fps(30.0);
    let mut cap = FrameCap::new(p60, p30, true);
    let mut raf = WebRafState::Idle;

    // First frame is allowed immediately.
    assert_eq!(
        request_web_redraw_capped(&mut raf, &mut cap, t0),
        Effects::one(WebRafEffect::RequestRedraw),
    );
    assert_eq!(raf, WebRafState::Armed);

    // Frame presents at t0 + 4 ms; 8 ms later (120 Hz) another unsteered frame is deferred under 60 Hz cap.
    let _ = step_web_raf(&mut raf, WebRafEvent::RedrawDelivered);
    cap.note_presented(t0, t0 + Duration::from_millis(4));
    let t_early = t0 + Duration::from_millis(8);
    assert!(request_web_redraw_capped(&mut raf, &mut cap, t_early).is_empty());
    assert_eq!(raf, WebRafState::Idle);
    assert!(cap.deferred());

    // `plan_canvas_wake_with_cap` schedules `WaitUntil` at the cap deadline instead of spinning.
    let cap_due_s = cap
        .deadline(t_early)
        .expect("deferred cap deadline")
        .saturating_duration_since(t0)
        .as_secs_f64();
    let action = plan_canvas_wake_with_cap(
        raf,
        false,
        false,
        None,
        Some(cap_due_s),
        Some(10.0),
        Some(cap_due_s),
        0.008,
        0.008,
    );
    assert_eq!(action, CanvasWakeAction::WaitUntil(cap_due_s));

    // When unfocused, the 30 Hz unfocused cap supersedes 60 Hz ambient cap.
    assert!(!cap.set_focused(false));
    let unfocused_due = cap.next_allowed_at(t_early).expect("unfocused 30 Hz deferral");
    assert!(unfocused_due.saturating_duration_since(t0) >= Duration::from_millis(32));

    // Live user input lifts the cap immediately and releases the deferred redraw.
    assert!(cap.note_input(t_early));
    assert_eq!(
        request_web_redraw_capped(&mut raf, &mut cap, t_early),
        Effects::one(WebRafEffect::RequestRedraw),
    );
    assert_eq!(raf, WebRafState::Armed);
}

#[test]
fn resting_timer_and_quiet_app_wake_plans_skip_noop_raf_and_invalidation() {
    // Rest-only timer wake (no cap_due, no rest_needs_redraw, no runtime_due) never requests a redraw.
    assert_eq!(decide_web_timer_wake(false, false, false, None), WebTimerWakeAction::NoRedraw);
    // Deferred FrameCap due always requests uncapped redraw.
    assert_eq!(
        decide_web_timer_wake(true, false, false, None),
        WebTimerWakeAction::RequestRedrawUncapped,
    );
    // Rest hook mutation (`on_rest` / cache eviction) requests a redraw even when no runtime timer is due.
    assert_eq!(
        decide_web_timer_wake(false, true, false, None),
        WebTimerWakeAction::RequestRedrawCapped,
    );
    // Pre-rAF resting poll that reported no UI change skips rAF completely.
    assert_eq!(decide_web_timer_wake(false, false, true, Some(false)), WebTimerWakeAction::NoRedraw);
    // Pre-rAF resting poll that changed state requests a capped redraw.
    assert_eq!(
        decide_web_timer_wake(false, false, true, Some(true)),
        WebTimerWakeAction::RequestRedrawCapped,
    );
    // Non-resting runtime timer wake (motion/loop) requests a capped redraw.
    assert_eq!(
        decide_web_timer_wake(false, false, true, None),
        WebTimerWakeAction::RequestRedrawCapped,
    );

    // Plain visible Wake::App with no updates and no host change enters TryQuietAppPoll
    // (avoiding unconditional commit.dirty = true).
    assert_eq!(
        plan_web_app_wake(WebAppWakeInput {
            is_app_wake: true,
            covered: false,
            host_changed: false,
            had_updates: false,
            updates_changed: false,
            explicit_wake: true,
            compositor_animating: false,
        }),
        WebAppWakePlan::TryQuietAppPoll,
    );

    // No-op update_if batch WITHOUT an explicit wake stays completely quiet.
    assert_eq!(
        plan_web_app_wake(WebAppWakeInput {
            is_app_wake: true,
            covered: false,
            host_changed: false,
            had_updates: true,
            updates_changed: false,
            explicit_wake: false,
            compositor_animating: false,
        }),
        WebAppWakePlan::QuietNoOp,
    );

    // Coalesced no-op update_if + explicit AppHandle::wake() MUST still reach poll() (TryQuietAppPoll).
    assert_eq!(
        plan_web_app_wake(WebAppWakeInput {
            is_app_wake: true,
            covered: false,
            host_changed: false,
            had_updates: true,
            updates_changed: false,
            explicit_wake: true,
            compositor_animating: false,
        }),
        WebAppWakePlan::TryQuietAppPoll,
    );

    // Coalesced no-op update_if + explicit wake while covered runs covered_wake() without invalidate().
    assert_eq!(
        plan_web_app_wake(WebAppWakeInput {
            is_app_wake: true,
            covered: true,
            host_changed: false,
            had_updates: true,
            updates_changed: false,
            explicit_wake: true,
            compositor_animating: false,
        }),
        WebAppWakePlan::Redraw { invalidate: false },
    );

    // Real update_if change redraws without extra invalidate().
    assert_eq!(
        plan_web_app_wake(WebAppWakeInput {
            is_app_wake: true,
            covered: false,
            host_changed: false,
            had_updates: true,
            updates_changed: true,
            explicit_wake: false,
            compositor_animating: false,
        }),
        WebAppWakePlan::Redraw { invalidate: false },
    );

    // Host-side change (arrived font / color scheme) redraws with invalidate = true.
    assert_eq!(
        plan_web_app_wake(WebAppWakeInput {
            is_app_wake: true,
            covered: false,
            host_changed: true,
            had_updates: false,
            updates_changed: false,
            explicit_wake: false,
            compositor_animating: false,
        }),
        WebAppWakePlan::Redraw { invalidate: true },
    );

    // Covered Wake::App runs covered_wake without unconditional invalidate().
    assert_eq!(
        plan_web_app_wake(WebAppWakeInput {
            is_app_wake: true,
            covered: true,
            host_changed: false,
            had_updates: false,
            updates_changed: false,
            explicit_wake: true,
            compositor_animating: false,
        }),
        WebAppWakePlan::Redraw { invalidate: false },
    );
}

#[test]
fn occlusion_preserves_deferred_frame_cap_obligation_for_reveal() {
    use std::time::Duration;
    use crate::app::ambient_period_from_fps;

    let t0 = crate::time::now();
    let mut cap = FrameCap::new(ambient_period_from_fps(30.0), None, true);
    let mut raf = WebRafState::Idle;

    assert_eq!(request_web_redraw_capped(&mut raf, &mut cap, t0), Effects::one(WebRafEffect::RequestRedraw));
    let _ = step_web_raf(&mut raf, WebRafEvent::RedrawDelivered);
    cap.note_presented(t0, t0 + Duration::from_millis(2));

    // Defer an animation frame under 30 Hz cap.
    assert!(request_web_redraw_capped(&mut raf, &mut cap, t0 + Duration::from_millis(8)).is_empty());
    assert!(cap.deferred());

    // Canvas becomes occluded: capture had_deferred, clear cap deferral, and mark Occluded { dirty: true }.
    let had_deferred = cap.deferred();
    cap.clear_deferred();
    assert!(step_web_raf(&mut raf, WebRafEvent::Occluded(true)).is_empty());
    if had_deferred {
        assert!(step_web_raf(&mut raf, WebRafEvent::CoveredDirty).is_empty());
    }
    assert_eq!(raf, WebRafState::Occluded { dirty: true });

    // Reveal emits NeedsRedraw so the deferred animation is never stranded.
    cap.reset_timing();
    assert_eq!(
        step_web_raf(&mut raf, WebRafEvent::Occluded(false)),
        Effects::one(WebRafEffect::NeedsRedraw),
    );
    assert_eq!(raf, WebRafState::Idle);
}
