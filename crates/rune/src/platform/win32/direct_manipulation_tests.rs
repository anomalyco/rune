use super::{
    CONTACT_ARM_POLLS, ComApartmentState, ComInit, DEFAULT_VIEWPORT_SIZE, Effect, Event,
    GestureStep, INTERACTION_ARM_FAILSAFE_POLLS, InteractionType, POINTER_TYPE_TOUCHPAD,
    RPC_E_CHANGED_MODE_HR, RunningMode, State, ViewportStatus, classify_com_init_hr,
    compute_scale_delta, parse_transform, pointer_id_from_wparam, run_com_guarded,
    sanitize_viewport_size, should_claim_pointer_type, step,
};
use crate::input::host_events::{WheelOutcome, magnify, wheel_precise_step};
use crate::{Cx, El, Env, GesturePhase, Mods, Runtime, el};

fn drive(state: &mut State, event: Event) -> Vec<Effect> {
    step(state, event).into_iter().collect()
}

fn xform(scale: f32, tx: f32, ty: f32) -> [f32; 6] {
    [scale, 0.0, 0.0, scale, tx, ty]
}

fn approx(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-5
}

#[test]
fn status_from_raw_and_is_active() {
    assert_eq!(ViewportStatus::from_raw(0), ViewportStatus::Building);
    assert_eq!(ViewportStatus::from_raw(1), ViewportStatus::Enabled);
    assert_eq!(ViewportStatus::from_raw(2), ViewportStatus::Disabled);
    assert_eq!(ViewportStatus::from_raw(3), ViewportStatus::Running);
    assert_eq!(ViewportStatus::from_raw(4), ViewportStatus::Inertia);
    assert_eq!(ViewportStatus::from_raw(5), ViewportStatus::Ready);
    assert_eq!(ViewportStatus::from_raw(6), ViewportStatus::Suspended);
    assert_eq!(ViewportStatus::from_raw(-1), ViewportStatus::Suspended);
    assert_eq!(ViewportStatus::from_raw(99), ViewportStatus::Suspended);

    assert!(ViewportStatus::Running.is_active());
    assert!(ViewportStatus::Inertia.is_active());
    assert!(!ViewportStatus::Building.is_active());
    assert!(!ViewportStatus::Enabled.is_active());
    assert!(!ViewportStatus::Disabled.is_active());
    assert!(!ViewportStatus::Ready.is_active());
    assert!(!ViewportStatus::Suspended.is_active());
}

#[test]
fn pointer_hittest_claims_only_touchpad() {
    assert_eq!(pointer_id_from_wparam(0xABCD_0042), 0x0042);
    assert_eq!(pointer_id_from_wparam(0), 0);
    assert_eq!(pointer_id_from_wparam(0xFFFF), 0xFFFF);

    assert!(should_claim_pointer_type(Some(POINTER_TYPE_TOUCHPAD)));
    assert!(!should_claim_pointer_type(Some(1))); // PT_POINTER
    assert!(!should_claim_pointer_type(Some(2))); // PT_TOUCH
    assert!(!should_claim_pointer_type(Some(3))); // PT_PEN
    assert!(!should_claim_pointer_type(Some(4))); // PT_MOUSE
    assert!(!should_claim_pointer_type(None));
}

#[test]
fn viewport_size_sanitization() {
    assert_eq!(sanitize_viewport_size(0, 0), (DEFAULT_VIEWPORT_SIZE, DEFAULT_VIEWPORT_SIZE));
    assert_eq!(sanitize_viewport_size(0, 480), (DEFAULT_VIEWPORT_SIZE, 480));
    assert_eq!(sanitize_viewport_size(1280, 0), (1280, DEFAULT_VIEWPORT_SIZE));
    assert_eq!(sanitize_viewport_size(1920, 1080), (1920, 1080));
    assert_eq!(sanitize_viewport_size(u32::MAX, 100), (i32::MAX, 100));
}

#[test]
fn com_init_classification_and_balanced_apartment() {
    assert_eq!(classify_com_init_hr(0), ComInit::NeedsUninit); // S_OK
    assert_eq!(classify_com_init_hr(1), ComInit::NeedsUninit); // S_FALSE
    assert_eq!(classify_com_init_hr(RPC_E_CHANGED_MODE_HR), ComInit::WrongApartment);
    assert_eq!(classify_com_init_hr(0x8000_4005_u32 as i32), ComInit::Failed); // E_FAIL
    assert_eq!(classify_com_init_hr(0x8007_000E_u32 as i32), ComInit::Failed); // E_OUTOFMEMORY

    let mut apt = ComApartmentState::initialized();
    assert!(apt.take_uninit());
    assert!(!apt.take_uninit(), "CoUninitialize must fire at most once");
    assert!(!ComApartmentState::default().take_uninit());
}

#[test]
fn com_callback_panic_containment() {
    assert!(run_com_guarded(|| {}));
    #[cfg(not(target_arch = "wasm32"))]
    assert!(!run_com_guarded(|| panic!("synthetic COM callback panic")));
}

#[test]
fn scroll_gesture_emits_phased_pixel_deltas_and_inertia_momentum() {
    let mut state = State::Idle;
    assert!(!state.should_poll());

    assert!(drive(&mut state, Event::ContactClaimed).is_empty());
    assert!(state.should_poll());

    assert!(
        drive(&mut state, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready })
            .is_empty()
    );
    assert!(matches!(state, State::Running { mode: RunningMode::Pending, .. }));

    // First pan transform classifies as Scroll: Began(0,0) + Moved(dx, dy).
    let fx = drive(&mut state, Event::ContentTransform(xform(1.0, 0.0, -24.5)));
    assert_eq!(
        fx,
        vec![
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Began, momentum: false, cancelled: false }),
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: -24.5, phase: GesturePhase::Moved, momentum: false, cancelled: false }),
        ]
    );

    // Subsequent pan reports incremental diagonal deltas.
    let fx = drive(&mut state, Event::ContentTransform(xform(1.0, 12.25, -60.0)));
    assert_eq!(
        fx,
        vec![Effect::Emit(GestureStep::Wheel {
            dx_px: 12.25,
            dy_px: -35.5,
            phase: GesturePhase::Moved,
            momentum: false,
            cancelled: false,
        })]
    );

    // Fingers lift -> INERTIA ends active touch scroll and immediately begins momentum phase.
    let fx = drive(&mut state, Event::StatusChanged { current: ViewportStatus::Inertia, previous: ViewportStatus::Running });
    assert_eq!(
        fx,
        vec![
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Ended, momentum: false, cancelled: false }),
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Began, momentum: true, cancelled: false }),
        ]
    );

    // Inertia deltas carry momentum = true and remain incremental.
    let fx = drive(&mut state, Event::ContentTransform(xform(1.0, 12.25, -85.0)));
    assert_eq!(
        fx,
        vec![Effect::Emit(GestureStep::Wheel {
            dx_px: 0.0,
            dy_px: -25.0,
            phase: GesturePhase::Moved,
            momentum: true,
            cancelled: false,
        })]
    );

    // Inertia completes -> READY ends momentum and requests viewport transform reset.
    let fx = drive(&mut state, Event::StatusChanged { current: ViewportStatus::Ready, previous: ViewportStatus::Inertia });
    assert_eq!(
        fx,
        vec![
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Ended, momentum: true, cancelled: false }),
            Effect::ResetViewportTransform,
        ]
    );
    assert_eq!(state, State::Idle);
    assert!(!state.should_poll());

    // Synthetic identity transform emitted by ZoomToRect after READY must be ignored.
    assert!(drive(&mut state, Event::ContentTransform(xform(1.0, 0.0, 0.0))).is_empty());
}

#[test]
fn scroll_without_inertia_ends_cleanly_on_ready() {
    let mut state = State::Idle;
    drop(drive(&mut state, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready }));
    drop(drive(&mut state, Event::ContentTransform(xform(1.0, -18.0, 0.0))));
    let fx = drive(&mut state, Event::StatusChanged { current: ViewportStatus::Ready, previous: ViewportStatus::Running });
    assert_eq!(
        fx,
        vec![
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Ended, momentum: false, cancelled: false }),
            Effect::ResetViewportTransform,
        ]
    );
    assert_eq!(state, State::Idle);
}

#[test]
fn catching_inertia_preserves_cumulative_baseline_without_jump() {
    let mut state = State::Idle;
    drop(drive(&mut state, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready }));
    drop(drive(&mut state, Event::ContentTransform(xform(1.0, 0.0, -100.0))));
    drop(drive(&mut state, Event::StatusChanged { current: ViewportStatus::Inertia, previous: ViewportStatus::Running }));
    drop(drive(&mut state, Event::ContentTransform(xform(1.0, 0.0, -160.0))));

    // Fingers touch back down mid-coast (INERTIA -> RUNNING without passing through READY).
    let fx = drive(&mut state, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Inertia });
    assert_eq!(
        fx,
        vec![Effect::Emit(GestureStep::Wheel {
            dx_px: 0.0,
            dy_px: 0.0,
            phase: GesturePhase::Ended,
            momentum: true,
            cancelled: false,
        })]
    );

    // Transform continues from -160 -> -172: delta must be -12, never -172.
    let fx = drive(&mut state, Event::ContentTransform(xform(1.0, 0.0, -172.0)));
    assert_eq!(
        fx,
        vec![
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Began, momentum: false, cancelled: false }),
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: -12.0, phase: GesturePhase::Moved, momentum: false, cancelled: false }),
        ]
    );
}

#[test]
fn armed_contact_times_out_to_idle_when_never_running() {
    let mut state = State::Idle;
    drop(drive(&mut state, Event::ContactClaimed));
    assert_eq!(state, State::Armed { remaining: CONTACT_ARM_POLLS });

    for i in 1..CONTACT_ARM_POLLS {
        assert!(drive(&mut state, Event::PollTick).is_empty());
        assert_eq!(state, State::Armed { remaining: CONTACT_ARM_POLLS - i });
        assert!(state.should_poll());
    }
    assert!(drive(&mut state, Event::PollTick).is_empty());
    assert_eq!(state, State::Idle);
    assert!(!state.should_poll());
}

#[test]
fn pending_zero_motion_and_fast_flick_inertia() {
    // Two-finger tap that reaches Running and returns to Ready without movement emits no gesture.
    let mut tap = State::Idle;
    drop(drive(&mut tap, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready }));
    assert!(drive(&mut tap, Event::ContentTransform(xform(1.0, 0.0, 0.0))).is_empty());
    assert_eq!(
        drive(&mut tap, Event::StatusChanged { current: ViewportStatus::Ready, previous: ViewportStatus::Running }),
        vec![Effect::ResetViewportTransform]
    );

    // Fast flick whose very first non-zero delta arrives during INERTIA lazily begins momentum.
    let mut flick = State::Idle;
    drop(drive(&mut flick, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready }));
    assert!(
        drive(&mut flick, Event::StatusChanged { current: ViewportStatus::Inertia, previous: ViewportStatus::Running })
            .is_empty()
    );
    let fx = drive(&mut flick, Event::ContentTransform(xform(1.0, 0.0, -30.0)));
    assert_eq!(
        fx,
        vec![
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Began, momentum: true, cancelled: false }),
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: -30.0, phase: GesturePhase::Moved, momentum: true, cancelled: false }),
        ]
    );
    assert_eq!(
        drive(&mut flick, Event::StatusChanged { current: ViewportStatus::Ready, previous: ViewportStatus::Inertia }),
        vec![
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Ended, momentum: true, cancelled: false }),
            Effect::ResetViewportTransform,
        ]
    );
}

#[test]
fn pinch_emits_incremental_scale_deltas_and_suppresses_pivot_translation() {
    let mut state = State::Idle;
    drop(drive(&mut state, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready }));

    let fx1 = drive(&mut state, Event::ContentTransform(xform(1.25, -50.0, -30.0)));
    assert_eq!(fx1.len(), 2);
    assert_eq!(fx1[0], Effect::Emit(GestureStep::Pinch { delta: 0.0, phase: GesturePhase::Began, cancelled: false }));
    let Effect::Emit(GestureStep::Pinch { delta: d1, phase: GesturePhase::Moved, cancelled: false }) = fx1[1] else {
        panic!("expected pinch moved, got {:?}", fx1[1]);
    };
    assert!(approx(d1, 0.25));

    let fx2 = drive(&mut state, Event::ContentTransform(xform(1.5, -100.0, -60.0)));
    assert_eq!(fx2.len(), 1);
    let Effect::Emit(GestureStep::Pinch { delta: d2, phase: GesturePhase::Moved, cancelled: false }) = fx2[0] else {
        panic!("expected pinch moved, got {:?}", fx2[0]);
    };
    assert!(approx(d2, 0.2));

    // Pure pivot drift at constant scale must emit neither wheel nor pinch.
    assert!(drive(&mut state, Event::ContentTransform(xform(1.5, -110.0, -65.0))).is_empty());

    let fx3 = drive(&mut state, Event::ContentTransform(xform(0.75, 50.0, 30.0)));
    let Effect::Emit(GestureStep::Pinch { delta: d3, phase: GesturePhase::Moved, cancelled: false }) = fx3[0] else {
        panic!("expected pinch moved, got {:?}", fx3[0]);
    };
    assert!(approx(d3, -0.5));
    assert!(approx((1.0 + d1) * (1.0 + d2) * (1.0 + d3), 0.75));

    let end = drive(&mut state, Event::StatusChanged { current: ViewportStatus::Ready, previous: ViewportStatus::Running });
    assert_eq!(
        end,
        vec![
            Effect::Emit(GestureStep::Pinch { delta: 0.0, phase: GesturePhase::Ended, cancelled: false }),
            Effect::ResetViewportTransform,
        ]
    );
}

#[test]
fn scroll_promotes_to_pinch_on_scale_change_cancelling_scroll() {
    let mut state = State::Idle;
    drop(drive(&mut state, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready }));
    drop(drive(&mut state, Event::ContentTransform(xform(1.0, 2.0, 0.0))));

    let fx = drive(&mut state, Event::ContentTransform(xform(1.05, -8.0, -4.0)));
    assert_eq!(fx.len(), 3);
    assert_eq!(
        fx[0],
        Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Ended, momentum: false, cancelled: true })
    );
    assert_eq!(
        fx[1],
        Effect::Emit(GestureStep::Pinch { delta: 0.0, phase: GesturePhase::Began, cancelled: false })
    );
    let Effect::Emit(GestureStep::Pinch { delta, phase: GesturePhase::Moved, cancelled: false }) = fx[2] else {
        panic!("expected pinch moved, got {:?}", fx[2]);
    };
    assert!(approx(delta, 0.05));
}

#[test]
fn pinch_inertia_drains_silently_keeps_polling_and_resets_on_ready() {
    let mut state = State::Idle;
    drop(drive(&mut state, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready }));
    drop(drive(&mut state, Event::ContentTransform(xform(1.2, -20.0, -10.0))));

    let fx = drive(&mut state, Event::StatusChanged { current: ViewportStatus::Inertia, previous: ViewportStatus::Running });
    assert_eq!(fx, vec![Effect::Emit(GestureStep::Pinch { delta: 0.0, phase: GesturePhase::Ended, cancelled: false })]);
    assert!(matches!(state, State::Draining { .. }));
    assert!(state.should_poll());

    // Poll ticks must not time out `Draining`, and inertia tail transforms must emit nothing.
    for _ in 0..=CONTACT_ARM_POLLS {
        assert!(drive(&mut state, Event::PollTick).is_empty());
        assert!(state.should_poll());
    }
    assert!(drive(&mut state, Event::ContentTransform(xform(1.3, 10.0, 10.0))).is_empty());
    assert!(state.should_poll());

    // `READY` ends silent draining with a viewport transform reset and stops polling.
    let end = drive(&mut state, Event::StatusChanged { current: ViewportStatus::Ready, previous: ViewportStatus::Inertia });
    assert_eq!(end, vec![Effect::ResetViewportTransform]);
    assert_eq!(state, State::Idle);
    assert!(!state.should_poll());
}

#[test]
fn pinch_inertia_reentering_running_preserves_baseline_without_phantom_jump() {
    // Re-entry without intermediate tail transforms preserves pinch-end scale and translation.
    let mut direct = State::Idle;
    drop(drive(&mut direct, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready }));
    drop(drive(&mut direct, Event::ContentTransform(xform(1.5, -80.0, -40.0))));
    drop(drive(&mut direct, Event::StatusChanged { current: ViewportStatus::Inertia, previous: ViewportStatus::Running }));

    // A new contact claim during draining must keep the draining baseline intact.
    assert!(drive(&mut direct, Event::ContactClaimed).is_empty());
    assert!(
        drive(&mut direct, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Inertia })
            .is_empty()
    );

    // Repeating the same cumulative matrix emits nothing (no phantom zoom or scroll jump).
    assert!(drive(&mut direct, Event::ContentTransform(xform(1.5, -80.0, -40.0))).is_empty());

    // Continuing from 1.5 -> 1.8 emits delta = 0.2 (never 0.8 from a reset baseline of 1.0).
    let fx = drive(&mut direct, Event::ContentTransform(xform(1.8, -95.0, -50.0)));
    assert_eq!(fx.len(), 2);
    assert_eq!(fx[0], Effect::Emit(GestureStep::Pinch { delta: 0.0, phase: GesturePhase::Began, cancelled: false }));
    let Effect::Emit(GestureStep::Pinch { delta, phase: GesturePhase::Moved, cancelled: false }) = fx[1] else {
        panic!("expected pinch moved, got {:?}", fx[1]);
    };
    assert!(approx(delta, 0.2));

    // Re-entry after a silent inertia tail also preserves the latest matrix without jumping.
    let mut tailed = State::Idle;
    drop(drive(&mut tailed, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready }));
    drop(drive(&mut tailed, Event::ContentTransform(xform(1.2, -10.0, -5.0))));
    drop(drive(&mut tailed, Event::StatusChanged { current: ViewportStatus::Inertia, previous: ViewportStatus::Running }));
    assert!(drive(&mut tailed, Event::ContentTransform(xform(1.2, -30.0, -15.0))).is_empty());
    assert!(
        drive(&mut tailed, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Inertia })
            .is_empty()
    );
    assert!(drive(&mut tailed, Event::ContentTransform(xform(1.2, -30.0, -15.0))).is_empty());
    let scroll = drive(&mut tailed, Event::ContentTransform(xform(1.2, -30.0, -27.0)));
    assert_eq!(
        scroll,
        vec![
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Began, momentum: false, cancelled: false }),
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: -12.0, phase: GesturePhase::Moved, momentum: false, cancelled: false }),
        ]
    );
}

#[test]
fn armed_contact_survives_stale_inertia_to_ready_transition() {
    let mut state = State::Idle;
    assert!(drive(&mut state, Event::ContactClaimed).is_empty());
    assert_eq!(state, State::Armed { remaining: CONTACT_ARM_POLLS });

    // Stale `Inertia -> Ready` still requests a transform reset, but keeps `Armed` intact.
    let fx = drive(&mut state, Event::StatusChanged { current: ViewportStatus::Ready, previous: ViewportStatus::Inertia });
    assert_eq!(fx, vec![Effect::ResetViewportTransform]);
    assert_eq!(state, State::Armed { remaining: CONTACT_ARM_POLLS });
    assert!(state.should_poll());

    // Non-active `Enabled -> Ready` leaves `Armed` untouched with no extra reset.
    let noop = drive(&mut state, Event::StatusChanged { current: ViewportStatus::Ready, previous: ViewportStatus::Enabled });
    assert!(noop.is_empty());
    assert_eq!(state, State::Armed { remaining: CONTACT_ARM_POLLS });
}

#[test]
fn suspended_disabled_and_cancel_emit_cancelled_ended() {
    // Scroll interrupted by Cancel.
    let mut s = State::Idle;
    drop(drive(&mut s, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready }));
    drop(drive(&mut s, Event::ContentTransform(xform(1.0, 0.0, -10.0))));
    assert_eq!(
        drive(&mut s, Event::Cancel),
        vec![Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Ended, momentum: false, cancelled: true })]
    );
    assert!(drive(&mut s, Event::Cancel).is_empty());

    // Inertia interrupted by Suspended.
    let mut i = State::Idle;
    drop(drive(&mut i, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready }));
    drop(drive(&mut i, Event::ContentTransform(xform(1.0, 0.0, -10.0))));
    drop(drive(&mut i, Event::StatusChanged { current: ViewportStatus::Inertia, previous: ViewportStatus::Running }));
    assert_eq!(
        drive(&mut i, Event::StatusChanged { current: ViewportStatus::Suspended, previous: ViewportStatus::Inertia }),
        vec![Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Ended, momentum: true, cancelled: true })]
    );

    // Pinch interrupted by Disabled.
    let mut p = State::Idle;
    drop(drive(&mut p, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready }));
    drop(drive(&mut p, Event::ContentTransform(xform(1.4, 0.0, 0.0))));
    assert_eq!(
        drive(&mut p, Event::StatusChanged { current: ViewportStatus::Disabled, previous: ViewportStatus::Running }),
        vec![Effect::Emit(GestureStep::Pinch { delta: 0.0, phase: GesturePhase::Ended, cancelled: true })]
    );
}

#[test]
fn non_finite_zero_and_negative_transforms_are_rejected() {
    assert_eq!(parse_transform(xform(0.0, 1.0, 2.0)), None);
    assert_eq!(parse_transform(xform(-1.0, 1.0, 2.0)), None);
    assert_eq!(parse_transform(xform(f32::NAN, 0.0, 0.0)), None);
    assert_eq!(parse_transform(xform(f32::INFINITY, 0.0, 0.0)), None);
    assert_eq!(parse_transform([1.0, 0.0, 0.0, -0.5, 0.0, 0.0]), None);
    assert_eq!(parse_transform(xform(1.0, f32::NAN, 0.0)), None);
    assert_eq!(parse_transform(xform(1.0, 0.0, f32::NEG_INFINITY)), None);

    assert_eq!(compute_scale_delta(0.0, 1.0), None);
    assert_eq!(compute_scale_delta(-1.0, 1.0), None);
    assert_eq!(compute_scale_delta(1.0, 0.0), None);
    assert_eq!(compute_scale_delta(f64::NAN, 1.0), None);
    assert_eq!(compute_scale_delta(1.0, f64::INFINITY), None);
    assert_eq!(compute_scale_delta(1e-308, 1e308), None);

    // Negative zero normalization.
    let (_, tx, ty) = parse_transform(xform(1.0, -0.0, -0.0)).expect("valid identity");
    assert!(tx.is_sign_positive() && ty.is_sign_positive());

    // Invalid frames mid-gesture do not corrupt baseline.
    let mut state = State::Idle;
    drop(drive(&mut state, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready }));
    drop(drive(&mut state, Event::ContentTransform(xform(1.0, 0.0, -20.0))));
    assert!(drive(&mut state, Event::ContentTransform(xform(0.0, -999.0, -999.0))).is_empty());
    assert!(drive(&mut state, Event::ContentTransform(xform(f32::NAN, 0.0, f32::INFINITY))).is_empty());
    assert_eq!(
        drive(&mut state, Event::ContentTransform(xform(1.0, 0.0, -35.0))),
        vec![Effect::Emit(GestureStep::Wheel {
            dx_px: 0.0,
            dy_px: -15.0,
            phase: GesturePhase::Moved,
            momentum: false,
            cancelled: false,
        })]
    );
}

#[test]
fn wheel_precise_step_and_magnify_runtime_integration() {
    #[derive(Default)]
    struct S {
        wheels: Vec<(f32, f32, GesturePhase, bool, bool, bool, bool)>,
        pinches: Vec<(f32, GesturePhase, bool, bool)>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        el().size(300.0, 300.0)
            .hit()
            .on_wheel(|s: &mut S, ev, _| {
                s.wheels.push((ev.dx, ev.dy, ev.phase, ev.momentum, ev.cancelled, ev.precise, ev.notch));
                true
            })
            .on_magnify(|s: &mut S, ev, _| {
                s.pinches.push((ev.delta, ev.phase, ev.cancelled, ev.wheel));
                true
            })
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 300.0), Env::new(true, 2.0));
    rt.set_trackpad_momentum(false);
    rt.frame(0.0);
    rt.pointer_move(100.0, 100.0);

    let mods = Mods::default();
    // Invalid scales are ignored without NaN/inf propagation.
    assert_eq!(wheel_precise_step(rt.core_mut(), 0.0, -20.0, GesturePhase::Moved, false, false, 0.0, mods), WheelOutcome::Ignored);
    assert_eq!(wheel_precise_step(rt.core_mut(), 0.0, -20.0, GesturePhase::Moved, false, false, -2.0, mods), WheelOutcome::Ignored);
    assert_eq!(wheel_precise_step(rt.core_mut(), 0.0, f64::NAN, GesturePhase::Moved, false, false, 2.0, mods), WheelOutcome::Ignored);

    // HiDPI scale = 2.0: -40 physical px -> -20 logical pts, precise=true, notch=false.
    assert_eq!(wheel_precise_step(rt.core_mut(), 0.0, 0.0, GesturePhase::Began, false, false, 2.0, mods), WheelOutcome::Scrolled);
    assert_eq!(wheel_precise_step(rt.core_mut(), 10.0, -40.0, GesturePhase::Moved, false, false, 2.0, mods), WheelOutcome::Scrolled);
    assert_eq!(wheel_precise_step(rt.core_mut(), 0.0, 0.0, GesturePhase::Ended, false, false, 2.0, mods), WheelOutcome::Scrolled);
    // Inertia momentum phase preserves momentum=true.
    assert_eq!(wheel_precise_step(rt.core_mut(), 0.0, 0.0, GesturePhase::Began, true, false, 2.0, mods), WheelOutcome::Scrolled);
    assert_eq!(wheel_precise_step(rt.core_mut(), 0.0, -16.0, GesturePhase::Moved, true, false, 2.0, mods), WheelOutcome::Scrolled);
    assert_eq!(wheel_precise_step(rt.core_mut(), 0.0, 0.0, GesturePhase::Ended, true, false, 2.0, mods), WheelOutcome::Scrolled);

    // Ctrl + active precise scroll pinches (wheel = true), but momentum does not.
    let ctrl = Mods { ctrl: true, ..Mods::default() };
    assert_eq!(wheel_precise_step(rt.core_mut(), 0.0, 40.0, GesturePhase::Moved, false, false, 2.0, ctrl), WheelOutcome::Pinched);
    assert_eq!(wheel_precise_step(rt.core_mut(), 0.0, 40.0, GesturePhase::Moved, true, false, 2.0, ctrl), WheelOutcome::Scrolled);

    // Native phased two-finger pinch (wheel = false).
    assert!(magnify(rt.core_mut(), 0.0, GesturePhase::Began, false));
    assert!(magnify(rt.core_mut(), 0.25, GesturePhase::Moved, false));
    assert!(magnify(rt.core_mut(), 0.0, GesturePhase::Ended, false));

    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.wheels.len(), 7);
    assert_eq!(rt.state.wheels[0], (0.0, 0.0, GesturePhase::Began, false, false, true, false));
    assert_eq!(rt.state.wheels[1], (5.0, -20.0, GesturePhase::Moved, false, false, true, false));
    assert_eq!(rt.state.wheels[2], (0.0, 0.0, GesturePhase::Ended, false, false, true, false));
    assert_eq!(rt.state.wheels[3], (0.0, 0.0, GesturePhase::Began, true, false, true, false));
    assert_eq!(rt.state.wheels[4], (0.0, -8.0, GesturePhase::Moved, true, false, true, false));
    assert_eq!(rt.state.wheels[5], (0.0, 0.0, GesturePhase::Ended, true, false, true, false));
    assert_eq!(rt.state.wheels[6], (0.0, 20.0, GesturePhase::Moved, true, false, true, false));

    assert_eq!(rt.state.pinches.len(), 4);
    assert!(rt.state.pinches[0].3, "Ctrl+scroll pinch marks wheel = true");
    assert_eq!(rt.state.pinches[1], (0.0, GesturePhase::Began, false, false));
    assert_eq!(rt.state.pinches[2], (0.25, GesturePhase::Moved, false, false));
    assert_eq!(rt.state.pinches[3], (0.0, GesturePhase::Ended, false, false));
}

#[test]
fn interaction_type_from_raw_maps_known_and_unknown_values() {
    assert_eq!(InteractionType::from_raw(0), InteractionType::Begin);
    assert_eq!(InteractionType::from_raw(1), InteractionType::Manipulation);
    assert_eq!(InteractionType::from_raw(2), InteractionType::GestureTap);
    assert_eq!(InteractionType::from_raw(3), InteractionType::GestureHold);
    assert_eq!(InteractionType::from_raw(4), InteractionType::GestureCrossSlide);
    assert_eq!(InteractionType::from_raw(5), InteractionType::GesturePinchZoom);
    assert_eq!(InteractionType::from_raw(100), InteractionType::End);
    assert_eq!(InteractionType::from_raw(-1), InteractionType::Unknown);
    assert_eq!(InteractionType::from_raw(6), InteractionType::Unknown);
    assert_eq!(InteractionType::from_raw(99), InteractionType::Unknown);
    assert_eq!(InteractionType::from_raw(101), InteractionType::Unknown);
}

#[test]
fn long_finger_pause_at_120hz_stays_armed_and_resumes_scroll_smoothly() {
    let mut state = State::Idle;
    assert!(drive(&mut state, Event::ContactClaimed).is_empty());
    assert_eq!(state, State::Armed { remaining: CONTACT_ARM_POLLS });

    // `OnInteraction(BEGIN)` arrives on the first poll while two fingers rest stationary.
    assert!(drive(&mut state, Event::Interaction(InteractionType::Begin)).is_empty());
    assert_eq!(state, State::Interacting { remaining: INTERACTION_ARM_FAILSAFE_POLLS });

    // Hold fingers stationary for 72 frames (~600 ms at 120 Hz), well past `CONTACT_ARM_POLLS`.
    for _ in 0..72 {
        assert!(drive(&mut state, Event::PollTick).is_empty());
        assert!(state.should_poll());
    }
    assert!(matches!(state, State::Interacting { .. }));

    // A second finger `DM_POINTERHITTEST` during the hold must never downgrade back to 12 frames.
    assert!(drive(&mut state, Event::ContactClaimed).is_empty());
    assert_eq!(state, State::Interacting { remaining: INTERACTION_ARM_FAILSAFE_POLLS });
    for _ in 0..60 {
        assert!(drive(&mut state, Event::PollTick).is_empty());
        assert!(state.should_poll());
    }

    // Fingers begin panning -> `RUNNING` + incremental pixel scroll deltas.
    assert!(
        drive(&mut state, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready })
            .is_empty()
    );
    assert_eq!(
        drive(&mut state, Event::ContentTransform(xform(1.0, 0.0, -32.0))),
        vec![
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Began, momentum: false, cancelled: false }),
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: -32.0, phase: GesturePhase::Moved, momentum: false, cancelled: false }),
        ]
    );

    // Pause fingers mid-scroll for another 60+ frames (~500 ms at 120 Hz) while `RUNNING`.
    for _ in 0..65 {
        assert!(drive(&mut state, Event::PollTick).is_empty());
        assert!(drive(&mut state, Event::ContentTransform(xform(1.0, 0.0, -32.0))).is_empty());
        assert!(state.should_poll());
    }

    // Resume panning -> continues seamlessly without re-emitting `Began`.
    assert_eq!(
        drive(&mut state, Event::ContentTransform(xform(1.0, 4.0, -50.0))),
        vec![Effect::Emit(GestureStep::Wheel {
            dx_px: 4.0,
            dy_px: -18.0,
            phase: GesturePhase::Moved,
            momentum: false,
            cancelled: false,
        })]
    );

    // Finger lift triggers `INTERACTION_END` before `INERTIA` -> momentum must complete cleanly.
    assert!(drive(&mut state, Event::Interaction(InteractionType::End)).is_empty());
    assert_eq!(
        drive(&mut state, Event::StatusChanged { current: ViewportStatus::Inertia, previous: ViewportStatus::Running }),
        vec![
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Ended, momentum: false, cancelled: false }),
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Began, momentum: true, cancelled: false }),
        ]
    );
    assert_eq!(
        drive(&mut state, Event::ContentTransform(xform(1.0, 4.0, -70.0))),
        vec![Effect::Emit(GestureStep::Wheel {
            dx_px: 0.0,
            dy_px: -20.0,
            phase: GesturePhase::Moved,
            momentum: true,
            cancelled: false,
        })]
    );
    assert_eq!(
        drive(&mut state, Event::StatusChanged { current: ViewportStatus::Ready, previous: ViewportStatus::Inertia }),
        vec![
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Ended, momentum: true, cancelled: false }),
            Effect::ResetViewportTransform,
        ]
    );
    assert_eq!(state, State::Idle);
    assert!(!state.should_poll());
}

#[test]
fn long_finger_pause_at_120hz_followed_by_pinch_and_mid_pinch_hold() {
    let mut state = State::Idle;
    drop(drive(&mut state, Event::ContactClaimed));
    drop(drive(&mut state, Event::Interaction(InteractionType::Begin)));

    // 90 stationary frames (~750 ms at 120 Hz) before spreading fingers to pinch.
    for _ in 0..90 {
        assert!(drive(&mut state, Event::PollTick).is_empty());
        assert!(state.should_poll());
    }

    assert!(
        drive(&mut state, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready })
            .is_empty()
    );
    let fx1 = drive(&mut state, Event::ContentTransform(xform(1.2, -10.0, -5.0)));
    assert_eq!(fx1.len(), 2);
    assert_eq!(fx1[0], Effect::Emit(GestureStep::Pinch { delta: 0.0, phase: GesturePhase::Began, cancelled: false }));
    let Effect::Emit(GestureStep::Pinch { delta: d1, phase: GesturePhase::Moved, cancelled: false }) = fx1[1] else {
        panic!("expected pinch moved, got {:?}", fx1[1]);
    };
    assert!(approx(d1, 0.2));

    // Hold fingers still for 60 frames (~500 ms at 120 Hz) mid-pinch.
    for _ in 0..60 {
        assert!(drive(&mut state, Event::PollTick).is_empty());
        assert!(drive(&mut state, Event::ContentTransform(xform(1.2, -10.0, -5.0))).is_empty());
        assert!(state.should_poll());
    }

    // Resume pinch from 1.2 -> 1.44 (delta = 0.2).
    let fx2 = drive(&mut state, Event::ContentTransform(xform(1.44, -20.0, -10.0)));
    assert_eq!(fx2.len(), 1);
    let Effect::Emit(GestureStep::Pinch { delta: d2, phase: GesturePhase::Moved, cancelled: false }) = fx2[0] else {
        panic!("expected pinch moved, got {:?}", fx2[0]);
    };
    assert!(approx(d2, 0.2));

    // `INTERACTION_END` before `READY` does not drop the pinch end or viewport transform reset.
    assert!(drive(&mut state, Event::Interaction(InteractionType::End)).is_empty());
    assert_eq!(
        drive(&mut state, Event::StatusChanged { current: ViewportStatus::Ready, previous: ViewportStatus::Running }),
        vec![
            Effect::Emit(GestureStep::Pinch { delta: 0.0, phase: GesturePhase::Ended, cancelled: false }),
            Effect::ResetViewportTransform,
        ]
    );
    assert_eq!(state, State::Idle);
    assert!(!state.should_poll());
}

#[test]
fn interaction_end_disarms_stationary_hold_and_aborted_taps_immediately() {
    // Two-finger hold lifted without movement returns straight to `Idle` on `INTERACTION_END`.
    let mut state = State::Idle;
    drop(drive(&mut state, Event::ContactClaimed));
    drop(drive(&mut state, Event::Interaction(InteractionType::Begin)));
    for _ in 0..40 {
        assert!(drive(&mut state, Event::PollTick).is_empty());
    }
    assert!(drive(&mut state, Event::Interaction(InteractionType::GestureTap)).is_empty());
    assert!(state.should_poll());
    assert!(drive(&mut state, Event::Interaction(InteractionType::End)).is_empty());
    assert_eq!(state, State::Idle);
    assert!(!state.should_poll());

    // `INTERACTION_END` while still in pre-begin `Armed` also disarms immediately.
    let mut armed = State::Idle;
    drop(drive(&mut armed, Event::ContactClaimed));
    assert!(armed.should_poll());
    assert!(drive(&mut armed, Event::Interaction(InteractionType::End)).is_empty());
    assert_eq!(armed, State::Idle);
    assert!(!armed.should_poll());

    // Async `INTERACTION_BEGIN` directly from `Idle` arms polling and disarms cleanly on `END`.
    let mut async_begin = State::Idle;
    assert!(drive(&mut async_begin, Event::Interaction(InteractionType::Begin)).is_empty());
    assert_eq!(async_begin, State::Interacting { remaining: INTERACTION_ARM_FAILSAFE_POLLS });
    assert!(async_begin.should_poll());
    assert!(drive(&mut async_begin, Event::Interaction(InteractionType::End)).is_empty());
    assert_eq!(async_begin, State::Idle);
    assert!(!async_begin.should_poll());
}

#[test]
fn interaction_lost_end_failsafe_and_teardown_paths() {
    // Dropped `INTERACTION_END` eventually expires via the conservative failsafe ceiling.
    let mut state = State::Idle;
    drop(drive(&mut state, Event::ContactClaimed));
    drop(drive(&mut state, Event::Interaction(InteractionType::Begin)));
    for _ in 1..INTERACTION_ARM_FAILSAFE_POLLS {
        assert!(drive(&mut state, Event::PollTick).is_empty());
        assert!(state.should_poll());
    }
    assert_eq!(state, State::Interacting { remaining: 1 });
    assert!(drive(&mut state, Event::PollTick).is_empty());
    assert_eq!(state, State::Idle);
    assert!(!state.should_poll());

    // Intermediate active interaction types promote `Armed` and refresh the failsafe.
    for kind in [
        InteractionType::Manipulation,
        InteractionType::GestureHold,
        InteractionType::GestureCrossSlide,
        InteractionType::GesturePinchZoom,
    ] {
        let mut s = State::Idle;
        drop(drive(&mut s, Event::ContactClaimed));
        assert!(drive(&mut s, Event::Interaction(kind)).is_empty());
        assert_eq!(s, State::Interacting { remaining: INTERACTION_ARM_FAILSAFE_POLLS });
    }

    // Window deactivate (`Cancel`), `Suspended`, and `Disabled` tear down `Interacting` cleanly.
    for teardown in [
        Event::Cancel,
        Event::StatusChanged { current: ViewportStatus::Suspended, previous: ViewportStatus::Ready },
        Event::StatusChanged { current: ViewportStatus::Disabled, previous: ViewportStatus::Ready },
    ] {
        let mut s = State::Idle;
        drop(drive(&mut s, Event::ContactClaimed));
        drop(drive(&mut s, Event::Interaction(InteractionType::Begin)));
        assert!(drive(&mut s, teardown).is_empty());
        assert_eq!(s, State::Idle);
        assert!(!s.should_poll());
    }
}

#[test]
fn recontact_during_inertia_or_draining_survives_ready_and_long_pause() {
    // Fingers land mid-inertia (`ContactClaimed` + `INTERACTION_BEGIN`) and inertia finishes
    // to `READY` before the user moves: momentum ends, viewport resets, and polling stays
    // armed in `Interacting` across a 60-frame pause.
    let mut state = State::Idle;
    drop(drive(&mut state, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready }));
    drop(drive(&mut state, Event::ContentTransform(xform(1.0, 0.0, -80.0))));
    drop(drive(&mut state, Event::StatusChanged { current: ViewportStatus::Inertia, previous: ViewportStatus::Running }));

    assert!(drive(&mut state, Event::ContactClaimed).is_empty());
    assert!(drive(&mut state, Event::Interaction(InteractionType::Begin)).is_empty());

    let ready_fx = drive(&mut state, Event::StatusChanged { current: ViewportStatus::Ready, previous: ViewportStatus::Inertia });
    assert_eq!(
        ready_fx,
        vec![
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Ended, momentum: true, cancelled: false }),
            Effect::ResetViewportTransform,
        ]
    );
    assert_eq!(state, State::Interacting { remaining: INTERACTION_ARM_FAILSAFE_POLLS });
    assert!(state.should_poll());

    // Synthetic identity transform from `ZoomToRect` during the pause is ignored.
    assert!(drive(&mut state, Event::ContentTransform(xform(1.0, 0.0, 0.0))).is_empty());
    for _ in 0..60 {
        assert!(drive(&mut state, Event::PollTick).is_empty());
        assert!(state.should_poll());
    }

    // New pan starts cleanly from reset identity baseline.
    assert!(
        drive(&mut state, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready })
            .is_empty()
    );
    assert_eq!(
        drive(&mut state, Event::ContentTransform(xform(1.0, 0.0, -14.0))),
        vec![
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: 0.0, phase: GesturePhase::Began, momentum: false, cancelled: false }),
            Effect::Emit(GestureStep::Wheel { dx_px: 0.0, dy_px: -14.0, phase: GesturePhase::Moved, momentum: false, cancelled: false }),
        ]
    );

    // If the user lifts the catching fingers before `READY` (`BEGIN` then `END`), `READY` returns to `Idle`.
    let mut lifted = State::Idle;
    drop(drive(&mut lifted, Event::StatusChanged { current: ViewportStatus::Running, previous: ViewportStatus::Ready }));
    drop(drive(&mut lifted, Event::ContentTransform(xform(1.0, 0.0, -50.0))));
    drop(drive(&mut lifted, Event::StatusChanged { current: ViewportStatus::Inertia, previous: ViewportStatus::Running }));
    assert!(drive(&mut lifted, Event::Interaction(InteractionType::Begin)).is_empty());
    assert!(drive(&mut lifted, Event::Interaction(InteractionType::End)).is_empty());
    drop(drive(&mut lifted, Event::StatusChanged { current: ViewportStatus::Ready, previous: ViewportStatus::Inertia }));
    assert_eq!(lifted, State::Idle);
    assert!(!lifted.should_poll());

    // Stale `Inertia -> Ready` while already in `Interacting` requests a reset without disarming.
    let mut stale = State::Idle;
    drop(drive(&mut stale, Event::ContactClaimed));
    drop(drive(&mut stale, Event::Interaction(InteractionType::Begin)));
    assert_eq!(
        drive(&mut stale, Event::StatusChanged { current: ViewportStatus::Ready, previous: ViewportStatus::Inertia }),
        vec![Effect::ResetViewportTransform]
    );
    assert_eq!(stale, State::Interacting { remaining: INTERACTION_ARM_FAILSAFE_POLLS });
    assert!(stale.should_poll());
}
