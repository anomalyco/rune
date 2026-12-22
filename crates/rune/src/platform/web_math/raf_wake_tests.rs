use super::*;
use crate::machine::Effects;

fn idle_state() -> WebRafState {
    WebRafState::default()
}

#[test]
fn continuous_raf_suppresses_wait_until_and_arms_once_on_idle_settle() {
    let mut state = WebRafState::default();
    assert_eq!(state.phase, WebRafPhase::Idle);
    assert!(state.is_idle());
    assert!(!state.is_armed());

    // Requesting a redraw transitions Idle -> Armed and emits RequestRedraw.
    let effects = step_web_raf(&mut state, WebRafEvent::RequestRedraw { now: crate::time::now() });
    assert_eq!(effects, Effects::one(WebRafEffect::RequestRedraw));
    assert!(matches!(state.phase, WebRafPhase::Armed { .. }));
    assert!(state.is_armed());
    assert!(!state.is_idle());

    // Across 120 continuous rAF frames with sliding scroll-hold / presenter deadlines (now + 8ms
    // or now + 100ms), `about_to_wait` stays on WaitOnly -> ControlFlow::Wait (zero WaitUntil churn).
    for frame in 0..120u32 {
        let elapsed = f64::from(frame) * (1.0 / 120.0);
        // rAF arrives -> Idle; frame settles and requests next rAF -> Armed.
        assert!(step_web_raf(&mut state, WebRafEvent::RedrawDelivered).is_empty());
        assert_eq!(state.phase, WebRafPhase::Idle);
        let req = step_web_raf(&mut state, WebRafEvent::RequestRedraw { now: crate::time::now() });
        assert_eq!(req, Effects::one(WebRafEffect::RequestRedraw));
        assert!(matches!(state.phase, WebRafPhase::Armed { .. }));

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
    assert_eq!(state.phase, WebRafPhase::Idle);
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
    let mut state = idle_state();
    let _ = step_web_raf(&mut state, WebRafEvent::RequestRedraw { now: crate::time::now() });
    assert!(matches!(state.phase, WebRafPhase::Armed { .. }));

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
    assert_eq!(state.phase, WebRafPhase::Occluded { dirty: false });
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
    let req = step_web_raf(&mut state, WebRafEvent::RequestRedraw { now: crate::time::now() });
    assert_eq!(req, Effects::one(WebRafEffect::RequestRedraw));
    assert_eq!(state.phase, WebRafPhase::Occluded { dirty: false });

    // Un-occluding a clean canvas returns conservatively to Idle without a spurious redraw.
    assert!(step_web_raf(&mut state, WebRafEvent::Occluded(false)).is_empty());
    assert_eq!(state.phase, WebRafPhase::Idle);
    assert!(!web_timer_wake_covered(state, false, false));
    assert_eq!(
        plan_canvas_wake(state, false, false, Some(3.0), 1.0, 1.0),
        CanvasWakeAction::WaitUntil(3.0)
    );

    // Reset returns any state cleanly to Idle.
    let _ = step_web_raf(&mut state, WebRafEvent::RequestRedraw { now: crate::time::now() });
    assert!(matches!(state.phase, WebRafPhase::Armed { .. }));
    assert!(step_web_raf(&mut state, WebRafEvent::Reset).is_empty());
    assert_eq!(state, WebRafState::default());
}

#[test]
fn hidden_or_occluded_startup_initializes_occluded_and_never_deadlocks_wait() {
    assert_eq!(initial_web_raf_state(false, false).phase, WebRafPhase::Idle);
    assert_eq!(
        initial_web_raf_state(true, false).phase,
        WebRafPhase::Occluded { dirty: false }
    );
    assert_eq!(
        initial_web_raf_state(false, true).phase,
        WebRafPhase::Occluded { dirty: false }
    );
    assert_eq!(
        initial_web_raf_state(true, true).phase,
        WebRafPhase::Occluded { dirty: false }
    );

    // A canvas started while hidden or pre-occluded stays Occluded even after start_app()'s
    // initial RequestRedraw, so ControlFlow::WaitUntil still arms for background timers.
    let mut hidden_start = initial_web_raf_state(false, true);
    assert_eq!(
        step_web_raf(&mut hidden_start, WebRafEvent::RequestRedraw { now: crate::time::now() }),
        Effects::one(WebRafEffect::RequestRedraw)
    );
    assert_eq!(hidden_start.phase, WebRafPhase::Occluded { dirty: false });
    assert!(web_timer_wake_covered(hidden_start, true, false));
    assert_eq!(
        plan_canvas_wake(hidden_start, true, false, Some(2.0), 0.1, 0.0),
        CanvasWakeAction::WaitUntil(2.0)
    );

    let mut offscreen_start = initial_web_raf_state(true, false);
    let _ = step_web_raf(&mut offscreen_start, WebRafEvent::RequestRedraw { now: crate::time::now() });
    assert_eq!(offscreen_start.phase, WebRafPhase::Occluded { dirty: false });
    assert!(web_timer_wake_covered(offscreen_start, false, false));
    assert_eq!(
        plan_canvas_wake(offscreen_start, false, false, Some(2.0), 0.1, 0.0),
        CanvasWakeAction::WaitUntil(2.0)
    );
}

#[test]
fn multi_island_deadlines_are_never_starved_by_primary_armed_raf() {
    let mut primary = idle_state();
    let _ = step_web_raf(&mut primary, WebRafEvent::RequestRedraw { now: crate::time::now() });
    let island_idle = idle_state();
    let mut island_active = idle_state();
    let _ = step_web_raf(&mut island_active, WebRafEvent::RequestRedraw { now: crate::time::now() });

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
    let mut state = idle_state();
    assert!(
        !web_canvas_wake_covered(state, false, false),
        "visible, unoccluded, non-suspended idle canvas should request rAF redraw"
    );

    let _ = step_web_raf(&mut state, WebRafEvent::RequestRedraw { now: crate::time::now() });
    assert!(matches!(state.phase, WebRafPhase::Armed { .. }));
    assert!(!web_canvas_wake_covered(state, false, false));

    // Offscreen / occluded canvas while document is still visible (!hidden) and non-suspended:
    // browsers may pause rAF, so Wake::App and shared-state syncs must run covered_wake()
    // immediately instead of stalling on request_redraw().
    assert!(step_web_raf(&mut state, WebRafEvent::Occluded(true)).is_empty());
    assert_eq!(state.phase, WebRafPhase::Occluded { dirty: false });
    assert!(
        web_canvas_wake_covered(state, false, false),
        "WebRafPhase::Occluded must treat canvas wake as covered even when visible and not suspended"
    );

    // Clean reveal (no dirty covered wake) restores Idle with no catch-up redraw effect.
    assert!(step_web_raf(&mut state, WebRafEvent::Occluded(false)).is_empty());
    assert_eq!(state.phase, WebRafPhase::Idle);
    assert!(
        !web_canvas_wake_covered(state, false, false),
        "unoccluding canvas restores Idle and resumes normal rAF redraws"
    );

    // Dirty update while occluded: CoveredDirty marks Occluded { dirty: true }, duplicate
    // Occluded(true) preserves dirty, and Occluded(false) emits NeedsRedraw for catch-up paint.
    assert!(step_web_raf(&mut state, WebRafEvent::Occluded(true)).is_empty());
    assert!(step_web_raf(&mut state, WebRafEvent::CoveredDirty).is_empty());
    assert_eq!(state.phase, WebRafPhase::Occluded { dirty: true });
    assert!(step_web_raf(&mut state, WebRafEvent::Occluded(true)).is_empty());
    assert_eq!(state.phase, WebRafPhase::Occluded { dirty: true });
    assert_eq!(
        step_web_raf(&mut state, WebRafEvent::Occluded(false)),
        Effects::one(WebRafEffect::NeedsRedraw),
        "uncovering a dirty occluded canvas must emit NeedsRedraw so changes paint on reveal"
    );
    assert_eq!(state.phase, WebRafPhase::Idle);

    // If a redraw actually delivered while occluded, dirty clears so later reveal does not double-draw.
    assert!(step_web_raf(&mut state, WebRafEvent::Occluded(true)).is_empty());
    assert!(step_web_raf(&mut state, WebRafEvent::CoveredDirty).is_empty());
    assert!(step_web_raf(&mut state, WebRafEvent::RedrawDelivered).is_empty());
    assert_eq!(state.phase, WebRafPhase::Occluded { dirty: false });
    assert!(step_web_raf(&mut state, WebRafEvent::Occluded(false)).is_empty());
    assert_eq!(state.phase, WebRafPhase::Idle);

    // Hidden or suspended canvases always deliver wakes via covered_wake().
    let armed = WebRafState {
        phase: WebRafPhase::Armed { since: crate::time::now() },
        ..WebRafState::default()
    };
    assert!(web_canvas_wake_covered(idle_state(), true, false));
    assert!(web_canvas_wake_covered(idle_state(), false, true));
    assert!(web_canvas_wake_covered(armed, true, false));
    assert!(web_canvas_wake_covered(armed, false, true));
}

#[test]
fn frame_cap_defers_unsteered_web_redraws_and_lifts_on_input_or_focus() {
    use std::time::Duration;
    use crate::app::ambient_period_from_fps;

    let t0 = crate::time::now();
    let p60 = ambient_period_from_fps(60.0);
    let p30 = ambient_period_from_fps(30.0);
    let mut cap = FrameCap::new(p60, p30, true);
    let mut raf = idle_state();

    // First frame is allowed immediately.
    assert_eq!(
        request_web_redraw_capped(&mut raf, &mut cap, t0),
        Effects::one(WebRafEffect::RequestRedraw),
    );
    assert!(matches!(raf.phase, WebRafPhase::Armed { .. }));

    // Frame presents at t0 + 4 ms; 8 ms later (120 Hz) another unsteered frame is deferred under 60 Hz cap.
    let _ = step_web_raf(&mut raf, WebRafEvent::RedrawDelivered);
    cap.note_presented(t0, t0 + Duration::from_millis(4));
    let t_early = t0 + Duration::from_millis(8);
    assert!(request_web_redraw_capped(&mut raf, &mut cap, t_early).is_empty());
    assert_eq!(raf.phase, WebRafPhase::Idle);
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
        None,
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
    assert!(matches!(raf.phase, WebRafPhase::Armed { .. }));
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
    let mut raf = idle_state();
    let mut rest_state = Rest::default();

    assert_eq!(
        request_web_redraw_capped(&mut raf, &mut cap, t0),
        Effects::one(WebRafEffect::RequestRedraw)
    );
    let _ = step_web_raf(&mut raf, WebRafEvent::RedrawDelivered);
    cap.note_presented(t0, t0 + Duration::from_millis(2));
    assert!(rest::step(&mut rest_state, RestEvent::Drew { now: t0, low: false }).is_empty());

    // Defer an animation frame under 30 Hz cap.
    assert!(request_web_redraw_capped(&mut raf, &mut cap, t0 + Duration::from_millis(8)).is_empty());
    assert!(cap.deferred());

    // Canvas becomes occluded: clears cap deferral, marks Occluded { dirty: true }, and steps
    // RestEvent::Unseen emitting GiveBackAll so Rest::Drawing never freezes while occluded.
    let occ = step_web_occluded(&mut raf, &mut cap, &mut rest_state, true, false, false);
    assert!(occ.had_deferred);
    assert!(!occ.reveal_redraw);
    assert_eq!(occ.rest_effects, Effects::one(RestEffect::GiveBackAll));
    assert_eq!(rest_state, Rest::Rested);
    assert_eq!(raf.phase, WebRafPhase::Occluded { dirty: true });

    // Reveal emits NeedsRedraw so the deferred animation is never stranded.
    let reveal = step_web_occluded(&mut raf, &mut cap, &mut rest_state, false, false, false);
    assert!(reveal.reveal_redraw);
    assert!(reveal.rest_effects.is_empty());
    assert_eq!(raf.phase, WebRafPhase::Idle);
}

#[test]
fn occluded_true_emits_give_back_all_once_and_clean_reveal_resumes_visible_rest() {
    use std::time::Duration;

    let t0 = crate::time::now();
    let mut raf = idle_state();
    let mut cap = FrameCap::new(None, None, true);
    let mut rest_state = Rest::default();

    // Visible frame draws -> Rest::Drawing.
    assert!(rest::step(&mut rest_state, RestEvent::Drew { now: t0, low: false }).is_empty());
    assert!(matches!(rest_state, Rest::Drawing { .. }));

    // Occluded(true) steps RestEvent::Unseen -> Rest::Rested + GiveBackAll.
    let occ = step_web_occluded(&mut raf, &mut cap, &mut rest_state, true, false, false);
    assert_eq!(occ.rest_effects, Effects::one(RestEffect::GiveBackAll));
    assert_eq!(rest_state, Rest::Rested);
    assert_eq!(raf.phase, WebRafPhase::Occluded { dirty: false });

    // Duplicate Occluded(true) (or Occluded(true) after document.hidden already rested) is idempotent.
    let dup = step_web_occluded(&mut raf, &mut cap, &mut rest_state, true, false, false);
    assert!(dup.rest_effects.is_empty());
    assert_eq!(rest_state, Rest::Rested);

    // Unoccluding a clean canvas returns Idle without a spurious redraw, and next draw arms Rest again.
    let reveal = step_web_occluded(&mut raf, &mut cap, &mut rest_state, false, false, false);
    assert!(!reveal.reveal_redraw);
    assert!(reveal.rest_effects.is_empty());
    assert_eq!(raf.phase, WebRafPhase::Idle);

    let t1 = t0 + Duration::from_secs(5);
    assert!(rest::step(&mut rest_state, RestEvent::Drew { now: t1, low: false }).is_empty());
    assert_eq!(
        rest::step(&mut rest_state, RestEvent::Woke { now: t1 + rest::REST_AFTER }),
        Effects::one(RestEffect::GiveBackUnused),
    );
    assert_eq!(rest_state, Rest::Idle);

    // Going Occluded(true) from Rest::Idle also emits GiveBackAll and moves to Rest::Rested.
    let occ_idle = step_web_occluded(&mut raf, &mut cap, &mut rest_state, true, false, false);
    assert_eq!(occ_idle.rest_effects, Effects::one(RestEffect::GiveBackAll));
    assert_eq!(rest_state, Rest::Rested);
}

#[test]
fn sustained_covered_wake_bursts_fire_30s_trim_unused_without_waking_raf() {
    use std::time::Duration;

    let t0 = crate::time::now();
    let mut raf = initial_web_raf_state(true, false);
    let mut cap = FrameCap::new(None, None, true);
    let mut rest_state = Rest::Rested;

    // Quiet occluded canvas: zero covered-trim timers and WaitOnly (zero idle wakeups).
    assert_eq!(raf.covered_trim, CoveredTrim::Idle);
    assert_eq!(raf.covered_trim.deadline(), None);
    assert_eq!(
        plan_canvas_wake_with_cap(raf, false, false, None, None, Some(10.0), None, None, 1.0, 1.0),
        CanvasWakeAction::WaitOnly,
        "quiet covered canvas ignores visible rest_deadline and schedules zero timers"
    );

    // Continuous SSE covered_wake() bursts every 5 s across 95 s fire TrimUnused at 30 s, 60 s, 90 s
    // and only ever ask for WaitUntil (never RequestRedraw / rAF!).
    let mut trim_secs = Vec::new();
    for sec in (0..=95).step_by(5) {
        let now = t0 + Duration::from_secs(sec);
        let eff = step_covered_trim(&mut raf.covered_trim, CoveredTrimEvent::CoveredWake { now });
        if !eff.is_empty() {
            assert_eq!(eff, Effects::one(CoveredTrimEffect::TrimUnused));
            trim_secs.push(sec);
        }
        let due_s = raf
            .covered_trim
            .deadline()
            .expect("covered trim armed during bursts")
            .saturating_duration_since(t0)
            .as_secs_f64();
        let action = plan_canvas_wake_with_cap(
            raf,
            false,
            false,
            None,
            None,
            None,
            Some(due_s),
            None,
            sec as f64,
            sec as f64,
        );
        assert_eq!(
            action,
            CanvasWakeAction::WaitUntil(due_s),
            "covered trim at {sec}s must arm WaitUntil without ever requesting rAF"
        );
    }
    assert_eq!(trim_secs, vec![30, 60, 90]);

    // When bursts stop after t = 95 s (due armed at t = 120 s), the final timer Tick fires one
    // TrimUnused at t = 120 s and returns to Idle so zero timers remain armed afterward.
    let final_due = raf.covered_trim.deadline().expect("final due");
    assert_eq!(final_due, t0 + Duration::from_secs(120));
    assert!(
        step_covered_trim(
            &mut raf.covered_trim,
            CoveredTrimEvent::Tick { now: t0 + Duration::from_secs(119) }
        )
        .is_empty()
    );
    assert_eq!(
        step_covered_trim(&mut raf.covered_trim, CoveredTrimEvent::Tick { now: final_due }),
        Effects::one(CoveredTrimEffect::TrimUnused),
    );
    assert_eq!(raf.covered_trim, CoveredTrim::Idle);
    assert_eq!(
        plan_canvas_wake_with_cap(raf, false, false, None, None, None, None, None, 120.0, 120.0),
        CanvasWakeAction::WaitOnly,
        "after final covered trim, quiet background tab must stop waking"
    );

    // Hidden tab (`hidden = true` even while phase is Idle/Armed) also schedules the earlier of
    // runtime_deadline and covered_trim_deadline via WaitUntil without waking rAF.
    let mut hidden_raf = idle_state();
    let _ = step_web_raf(&mut hidden_raf, WebRafEvent::RequestRedraw { now: crate::time::now() });
    assert!(step_covered_trim(&mut hidden_raf.covered_trim, CoveredTrimEvent::CoveredWake { now: t0 }).is_empty());
    assert_eq!(
        plan_canvas_wake_with_cap(hidden_raf, true, false, Some(60.0), None, None, Some(30.0), None, 1.0, 1.0),
        CanvasWakeAction::WaitUntil(30.0),
    );
    assert_eq!(
        plan_canvas_wake_with_cap(hidden_raf, true, false, Some(5.0), None, None, Some(30.0), None, 1.0, 1.0),
        CanvasWakeAction::WaitUntil(5.0),
    );

    // Returning visible (`Occluded(false)` with !hidden && !suspended) disarms CoveredTrim.
    assert!(step_covered_trim(&mut raf.covered_trim, CoveredTrimEvent::CoveredWake { now: final_due }).is_empty());
    assert!(raf.covered_trim.deadline().is_some());
    let _ = step_web_occluded(&mut raf, &mut cap, &mut rest_state, false, false, false);
    assert_eq!(raf.covered_trim, CoveredTrim::Idle);
    assert_eq!(raf.phase, WebRafPhase::Idle);
}

#[test]
fn occluded_false_while_hidden_or_suspended_defers_reveal_until_fully_visible() {
    let t0 = crate::time::now();
    let mut raf = idle_state();
    let mut cap = FrameCap::new(None, None, true);
    let mut rest_state = Rest::default();

    assert!(rest::step(&mut rest_state, RestEvent::Drew { now: t0, low: false }).is_empty());
    let _ = step_web_occluded(&mut raf, &mut cap, &mut rest_state, true, true, false);
    assert!(step_web_raf(&mut raf, WebRafEvent::CoveredDirty).is_empty());
    assert!(step_covered_trim(&mut raf.covered_trim, CoveredTrimEvent::CoveredWake { now: t0 }).is_empty());

    // Occluded(false) while document is STILL hidden must NOT emit reveal_redraw or disarm CoveredTrim,
    // and must preserve the dirty catch-up obligation in PendingReveal.
    let still_hidden = step_web_occluded(&mut raf, &mut cap, &mut rest_state, false, true, false);
    assert!(!still_hidden.reveal_redraw);
    assert_eq!(raf.phase, WebRafPhase::PendingReveal);
    assert!(raf.covered_trim.deadline().is_some());
    assert_eq!(
        plan_canvas_wake_with_cap(raf, true, false, None, None, None, Some(30.0), None, 1.0, 1.0),
        CanvasWakeAction::WaitUntil(30.0),
        "PendingReveal while hidden stays covered and never requests rAF"
    );

    // Re-occluding before reveal preserves Occluded { dirty: true }.
    let re_occ = step_web_occluded(&mut raf, &mut cap, &mut rest_state, true, true, false);
    assert!(!re_occ.reveal_redraw);
    assert_eq!(raf.phase, WebRafPhase::Occluded { dirty: true });

    // Unoccluding while suspended also defers in PendingReveal until suspended clears.
    let still_suspended = step_web_occluded(&mut raf, &mut cap, &mut rest_state, false, false, true);
    assert!(!still_suspended.reveal_redraw);
    assert_eq!(raf.phase, WebRafPhase::PendingReveal);

    // The moment both hidden and suspended clear, plan_canvas_wake_with_cap requests the catch-up redraw.
    assert_eq!(
        plan_canvas_wake_with_cap(raf, false, false, None, None, None, None, None, 2.0, 2.0),
        CanvasWakeAction::RequestRedraw,
    );
    assert_eq!(
        step_web_raf(&mut raf, WebRafEvent::RequestRedraw { now: crate::time::now() }),
        Effects::one(WebRafEffect::RequestRedraw),
    );
    assert!(matches!(raf.phase, WebRafPhase::Armed { .. }));
}

#[test]
fn pending_unseen_rest_hook_fires_once_when_dom_hide_precedes_occlusion() {
    let t0 = crate::time::now();
    let mut raf = idle_state();
    let mut rest_state = Rest::default();

    // Never drew -> nothing pending.
    assert!(!take_pending_unseen_rest(&mut raf, rest_state));

    // Frame drew -> marks unseen_rest_hook Pending.
    assert!(rest::step(&mut rest_state, RestEvent::Drew { now: t0, low: false }).is_empty());
    raf.unseen_rest_hook = UnseenRestHook::Pending;
    // While still Drawing, take_pending_unseen_rest returns false.
    assert!(!take_pending_unseen_rest(&mut raf, rest_state));

    // DOM visibilitychange -> hidden steps Rest::Unseen directly (leaving Rest::Rested).
    let _ = rest::step(&mut rest_state, RestEvent::Unseen);
    assert_eq!(rest_state, Rest::Rested);
    // First unseen flush consumes Pending exactly once; subsequent checks are no-ops.
    assert!(take_pending_unseen_rest(&mut raf, rest_state));
    assert!(!take_pending_unseen_rest(&mut raf, rest_state));
}

struct QueuedWakeState {
    rx: std::sync::mpsc::Receiver<u32>,
    received: Vec<u32>,
    polls: u32,
    waker: Option<crate::Waker>,
}

fn queued_wake_view(s: &QueuedWakeState, _: &mut crate::Cx<QueuedWakeState>) -> crate::El {
    crate::el()
        .size(40.0 + s.received.len() as f32 * 8.0, 20.0)
        .fill(crate::Color::WHITE)
}

fn queued_wake_setup(s: &mut QueuedWakeState, waker: crate::Waker) {
    s.waker = Some(waker);
}

fn queued_wake_poll(s: &mut QueuedWakeState, _: f64, _: &mut crate::Tx) -> bool {
    s.polls += 1;
    let mut changed = false;
    while let Ok(item) = s.rx.try_recv() {
        s.received.push(item);
        changed = true;
    }
    changed
}

fn start_queued_wake_app(
    connect_host: bool,
) -> (
    crate::Runtime<QueuedWakeState>,
    std::sync::Arc<crate::app::Shared<QueuedWakeState>>,
    crate::AppHandle<QueuedWakeState>,
    std::sync::mpsc::Sender<u32>,
    crate::Waker,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
    std::sync::Arc<std::sync::atomic::AtomicUsize>,
) {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (tx, rx) = std::sync::mpsc::channel();
    let mut spec = crate::AppSpec::without_init("web-wake-queue", (200.0, 80.0), queued_wake_view);
    spec.setup = Some(queued_wake_setup);
    spec.poll = Some(queued_wake_poll);
    let app = spec.with_state(QueuedWakeState {
        rx,
        received: Vec::new(),
        polls: 0,
        waker: None,
    });
    let handle = app.handle();
    let fallback_wakes = Arc::new(AtomicUsize::new(0));
    let fallback_count = Arc::clone(&fallback_wakes);
    let host_wakes = Arc::new(AtomicUsize::new(0));
    let host_count = Arc::clone(&host_wakes);
    let (mut rt, shared, _, _, _) = super::super::start_web_runtime(
        app,
        (200.0, 80.0),
        crate::Env::default(),
        Arc::new(move || {
            fallback_count.fetch_add(1, Ordering::AcqRel);
        }),
        Arc::new(|| {}),
    );
    if connect_host {
        shared.core.connect(Arc::new(move || {
            host_count.fetch_add(1, Ordering::AcqRel);
        }));
        let _ = shared.core.take_window();
        host_wakes.store(0, Ordering::Release);
    }
    rt.wall_start = Some(crate::time::now());
    rt.frame.set_test_clock(crate::ManualClock::new(60.0));
    rt.frame(0.0);
    let setup_waker = rt.state.waker.clone().expect("setup must receive waker");
    (rt, shared, handle, tx, setup_waker, host_wakes, fallback_wakes)
}

fn drive_web_app_wake<S: 'static>(
    rt: &mut crate::Runtime<S>,
    shared: &crate::app::Shared<S>,
    covered: bool,
) -> WebAppWakeOutcome {
    let requests = shared.core.take_window();
    let stale_before = rt.stale();
    let (had_updates, any_updated) = super::super::drain_runtime_updates_checked(rt, shared);
    let updates_changed = any_updated
        || stale_before
        || rt.stale()
        || rt.needs_commit()
        || rt.patch_pending()
        || rt.has_pending_input();
    rt.with_scoped_driver(|core, app| {
        apply_web_app_wake(
            core,
            app,
            WebAppWakeInput {
                is_app_wake: true,
                covered,
                host_changed: false,
                had_updates,
                updates_changed,
                explicit_wake: requests.woken,
                compositor_animating: false,
            },
        )
    })
}

#[test]
fn second_setup_wake_after_quiet_poll_cancels_timer_frame_before_raf() {
    let (mut rt, shared, _handle, tx, setup_waker, _host_wakes, _fallback_wakes) =
        start_queued_wake_app(true);
    let polls_after_boot = rt.state.polls;

    // Wake 1 on a resting visible canvas takes TryQuietAppPoll -> Some(true), arming
    // TimerWake::Asked and requesting one rAF redraw.
    tx.send(1).unwrap();
    setup_waker();
    let first = drive_web_app_wake(&mut rt, &shared, false);
    assert_eq!(first.plan, WebAppWakePlan::TryQuietAppPoll);
    assert_eq!(first.app_wake, Some(Some(true)));
    assert!(first.needs_redraw);
    assert!(first.mark_frame_full);
    assert!(!first.urgent_frame);
    assert_eq!(rt.state.received, vec![1]);
    assert!(rt.stale());

    // Wake 2 arrives before rAF runs: stale_before is already true so it takes
    // Redraw { invalidate: false } and MUST cancel TimerWake::Asked.
    tx.send(2).unwrap();
    setup_waker();
    let second = drive_web_app_wake(&mut rt, &shared, false);
    assert_eq!(second.plan, WebAppWakePlan::Redraw { invalidate: false });
    assert_eq!(second.app_wake, None);
    assert!(second.needs_redraw);
    assert!(second.mark_frame_full);
    assert!(!second.urgent_frame);

    // The single pending rAF frame polls item 2 immediately instead of skipping poll() on
    // Wake 1's stale TimerWake::Asked credit.
    rt.frame(0.0);
    assert_eq!(rt.state.received, vec![1, 2]);
    assert_eq!(rt.state.polls, polls_after_boot + 2);
    assert!(!rt.stale());
}

#[test]
fn covered_second_wake_after_visible_quiet_poll_polls_immediately() {
    let (mut rt, shared, _handle, tx, setup_waker, _host_wakes, _fallback_wakes) =
        start_queued_wake_app(true);

    // Visible Wake 1 runs TryQuietAppPoll -> Some(true), arming TimerWake::Asked.
    tx.send(1).unwrap();
    setup_waker();
    let first = drive_web_app_wake(&mut rt, &shared, false);
    assert_eq!(first.plan, WebAppWakePlan::TryQuietAppPoll);
    assert_eq!(first.app_wake, Some(Some(true)));
    assert_eq!(rt.state.received, vec![1]);

    // Before rAF fires, the canvas becomes occluded/covered and Wake 2 arrives.
    // Canceling TimerWake::Asked before covered_wake() ensures poll_alone runs immediately.
    tx.send(2).unwrap();
    setup_waker();
    let second = drive_web_app_wake(&mut rt, &shared, true);
    assert_eq!(second.plan, WebAppWakePlan::Redraw { invalidate: false });
    assert!(!second.needs_redraw);
    assert!(second.covered_dirty);
    assert_eq!(rt.state.received, vec![1, 2]);
}

#[test]
fn web_setup_waker_marks_shared_woken_for_coalesced_updates_and_islands() {
    use std::sync::atomic::Ordering;

    // 1. Connected host (primary canvas or independent island): setup waker sets
    // `requests.woken = true`, invokes the connected host waker once without double-firing
    // the fallback closure, and prevents QuietNoOp suppression when coalesced with update_if(false).
    let (mut rt, shared, handle, tx, setup_waker, host_wakes, fallback_wakes) =
        start_queued_wake_app(true);
    handle.update_if(|_, _| false);
    tx.send(42).unwrap();
    let wakes_before = host_wakes.load(Ordering::Acquire);
    setup_waker();
    assert_eq!(host_wakes.load(Ordering::Acquire), wakes_before + 1);
    assert_eq!(fallback_wakes.load(Ordering::Acquire), 0);

    let coalesced = drive_web_app_wake(&mut rt, &shared, false);
    assert_eq!(coalesced.plan, WebAppWakePlan::TryQuietAppPoll);
    assert_eq!(coalesced.app_wake, Some(Some(true)));
    assert!(coalesced.needs_redraw);
    assert_eq!(rt.state.received, vec![42]);

    // Bare setup wake sets `requests.woken = true` so independent islands'
    // `had_updates || requests.woken || urgent_redraw` gate admits the wake.
    setup_waker();
    assert!(shared.core.take_window().woken);

    // 2. Standalone unconnected runtime (tests without `shared.core.connect(...)`):
    // still records `requests.woken = true` and invokes the fallback waker, stopping after close.
    let (_rt2, shared2, _handle2, _tx2, setup_waker2, _host_wakes2, fallback_wakes2) =
        start_queued_wake_app(false);
    setup_waker2();
    assert!(shared2.core.take_window().woken);
    assert_eq!(fallback_wakes2.load(Ordering::Acquire), 1);

    shared2.core.close_host();
    setup_waker2();
    assert_eq!(fallback_wakes2.load(Ordering::Acquire), 1);
}

#[test]
fn about_to_wait_skips_same_turn_rest_woke_with_zero_rest_after_then_fires_next_turn() {
    use std::time::Duration;

    let step_after_draw = |raf: &mut WebRafState, rest_state: &mut Rest, now| -> Vec<RestEffect> {
        let mut out = Vec::new();
        for event in rest::after_draw_events(now, false) {
            note_web_rest_event(raf, event);
            out.extend(rest::step_with_delay(rest_state, event, Duration::ZERO));
        }
        out
    };
    let trailing_wake = |raf: &mut WebRafState, rest_state: &mut Rest, now| -> Vec<RestEffect> {
        if !take_about_to_wait_rest_wake(raf) { return Vec::new(); }
        let event = RestEvent::Woke { now };
        note_web_rest_event(raf, event);
        rest::step_with_delay(rest_state, event, Duration::ZERO).into_iter().collect()
    };

    let t0 = crate::time::now() + Duration::from_secs(1);
    let mut raf = idle_state();
    let mut rest_state = Rest::default();

    // Turn 1: single draw settling idle with `rest_after(Duration::ZERO)`.
    assert!(step_after_draw(&mut raf, &mut rest_state, t0).is_empty());
    assert_eq!(raf.unseen_rest_hook, UnseenRestHook::Pending);
    assert!(raf.rest_drew_this_turn);
    let expected = Rest::Drawing { due: t0, soft_due: t0 + rest::SUSTAINED_TRIM_AFTER };
    assert_eq!(rest_state, expected);

    // Same-turn trailing `about_to_wait` skips `GiveBackUnused`, stays `Drawing`, and schedules
    // `WaitUntil` at exact unquantized `due` (no timer starvation and no `RequestRedraw` spin).
    let t0_end = t0 + Duration::from_millis(1);
    assert!(trailing_wake(&mut raf, &mut rest_state, t0_end).is_empty());
    assert!(!raf.rest_drew_this_turn);
    assert_eq!(rest_state, expected);
    assert_eq!(rest_state.wake_deadline(false, true, t0_end), Some(t0));
    let plan = |r, rd, e| plan_canvas_wake_with_cap(r, false, false, None, None, rd, None, None, e, e);
    assert_eq!(plan(raf, Some(1.0), 1.001), CanvasWakeAction::WaitUntil(1.0));

    // Turn 2: subsequent idle wake without a draw emits `GiveBackUnused` once and returns `WaitOnly`.
    assert_eq!(trailing_wake(&mut raf, &mut rest_state, t0_end), vec![RestEffect::GiveBackUnused]);
    assert_eq!(rest_state, Rest::Idle);
    assert_eq!(rest_state.wake_deadline(false, true, t0_end), None);
    assert_eq!(plan(raf, None, 1.001), CanvasWakeAction::WaitOnly);

    // Armed rAF stays `Drawing` with `WaitOnly`, still emits `TrimUnused` at `soft_due`, and lets
    // a later drawless timer `Woke` transition to `Idle`.
    let t1 = t0 + Duration::from_secs(2);
    assert!(step_after_draw(&mut raf, &mut rest_state, t1).is_empty());
    assert_eq!(step_web_raf(&mut raf, WebRafEvent::RequestRedraw { now: crate::time::now() }), Effects::one(WebRafEffect::RequestRedraw));
    assert!(trailing_wake(&mut raf, &mut rest_state, t1).is_empty());
    assert_eq!(rest_state.wake_deadline(true, false, t1), None);
    assert_eq!(plan(raf, None, 3.0), CanvasWakeAction::WaitOnly);
    let t_trim = t1 + rest::SUSTAINED_TRIM_AFTER;
    assert_eq!(step_after_draw(&mut raf, &mut rest_state, t_trim), vec![RestEffect::TrimUnused]);
    assert!(trailing_wake(&mut raf, &mut rest_state, t_trim).is_empty());
    assert!(matches!(rest_state, Rest::Drawing { .. }));
    let woke = RestEvent::Woke { now: t_trim };
    note_web_rest_event(&mut raf, woke);
    assert_eq!(rest::step_with_delay(&mut rest_state, woke, Duration::ZERO), Effects::one(RestEffect::GiveBackUnused));
    assert_eq!(rest_state, Rest::Idle);

    // Covered `about_to_wait` and occlusion both clear the same-turn latch so it never leaks.
    let mut cap = FrameCap::new(None, None, true);
    assert!(step_after_draw(&mut raf, &mut rest_state, t_trim + Duration::from_secs(1)).is_empty());
    let _ = step_web_occluded(&mut raf, &mut cap, &mut rest_state, true, false, false);
    assert!(!raf.rest_drew_this_turn);
    assert!(step_after_draw(&mut raf, &mut rest_state, t_trim + Duration::from_secs(2)).is_empty());
    assert!(!take_about_to_wait_rest_wake(&mut raf));
    assert!(take_about_to_wait_rest_wake(&mut raf));
}
