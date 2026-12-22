//! Unit tests for macOS `DrawableCountPolicy` settlement coordination:
//! synchronous `retire_now()` drain, memory-pressure gating during active drawing,
//! and unphased mouse-wheel scroll promotion.

use std::time::Duration;

use super::{
    DemoteOp, can_demote_on_rest, finish_demote_step, frame_promotes_drawables,
    scroll_promotes_drawables,
};
use crate::window::Rest;
use crate::window::surface::launch_drawables::DrawableCountPolicy;

#[test]
fn synchronous_retire_now_drains_demoting_to_two_without_stalling() {
    let mut policy = DrawableCountPolicy::Three;
    // Initial IdleRest sees GPU still busy -> enters Demoting.
    assert_eq!(policy.idle_rest(false, true), None);
    assert_eq!(policy, DrawableCountPolicy::Demoting);

    // `retire_now()` completes synchronously (`RetireNowIsIdle -> true`), so `finish_demote_step`
    // must immediately step `GpuDrained` and apply latency `1` instead of stranding `Demoting`.
    let mut ops = Vec::new();
    finish_demote_step(&mut policy, None, true, true, |op| {
        ops.push(op);
        true
    });
    assert_eq!(
        ops,
        vec![DemoteOp::RetireNowIsIdle, DemoteOp::ApplyLatency(1)],
    );
    assert_eq!(policy, DrawableCountPolicy::Two);
}

#[test]
fn async_retire_now_keeps_demoting_until_retire_due_and_refused_retry_does_not_loop() {
    // When `retire_now()` leaves `Retire::Pending` (`RetireNowIsIdle -> false`), stay `Demoting`
    // so `Host::retire_due` completes the demotion later.
    let mut policy = DrawableCountPolicy::Demoting;
    let mut ops = Vec::new();
    finish_demote_step(&mut policy, None, true, true, |op| {
        ops.push(op);
        false
    });
    assert_eq!(ops, vec![DemoteOp::RetireNowIsIdle]);
    assert_eq!(policy, DrawableCountPolicy::Demoting);

    // If initial `ApplyLatency(1)` is refused (e.g., acquired drawable still held) and
    // `retire_now()` finishes synchronously while `ApplyLatency(1)` still refuses, stay
    // `Demoting` cleanly without looping.
    let mut deferred = DrawableCountPolicy::Three;
    assert_eq!(deferred.idle_rest(true, true), Some(1));
    assert_eq!(deferred, DrawableCountPolicy::Two);
    let mut retry_ops = Vec::new();
    finish_demote_step(&mut deferred, Some(1), false, true, |op| {
        retry_ops.push(op);
        matches!(op, DemoteOp::RetireNowIsIdle)
    });
    assert_eq!(
        retry_ops,
        vec![
            DemoteOp::ApplyLatency(1),
            DemoteOp::RetireNowIsIdle,
            DemoteOp::ApplyLatency(1),
        ],
    );
    assert_eq!(deferred, DrawableCountPolicy::Demoting);
}

#[test]
fn memory_pressure_during_active_drawing_never_demotes_drawable_count() {
    let now = crate::time::now();
    let drawing = Rest::Drawing {
        due: now + Duration::from_secs(2),
        soft_due: now + Duration::from_secs(30),
    };

    // Active drawing (with or without memory warning) must never demote.
    assert!(!can_demote_on_rest(drawing, false));
    assert!(!can_demote_on_rest(drawing, true));

    // OS memory-pressure warnings must not demote directly; only actual rest transitions do.
    assert!(!can_demote_on_rest(Rest::Idle, true));
    assert!(!can_demote_on_rest(Rest::Rested, true));

    // Actual `RestEffect::GiveBackUnused` (Idle) and `GiveBackAll` (Rested) permit demotion.
    assert!(can_demote_on_rest(Rest::Idle, false));
    assert!(can_demote_on_rest(Rest::Rested, false));
}

#[test]
fn unphased_mouse_wheel_scroll_promotes_drawables_immediately() {
    use crate::{Env, Runtime, ScrollSpec, col, el};

    let mut rt = Runtime::new(
        (),
        |_, _| {
            col()
                .size(200.0, 100.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(el().size(200.0, 1200.0))
        },
        (200.0, 100.0),
        Env::default(),
    );
    rt.frame(0.0);

    // At rest, neither phased gestures nor scroll coasting/direct scroll are active.
    assert!(!scroll_promotes_drawables(rt.core(), false));

    // Phased trackpad gesture promotes immediately.
    assert!(scroll_promotes_drawables(rt.core(), true));

    // An unphased discrete mouse-wheel tick activates scroll motion (`WheelEase` / `scrolling`)
    // even though `wheel_gesture_active()` is false, promoting immediately to 3 drawables.
    rt.wheel(50.0, 50.0, -40.0);
    rt.frame(1.0 / 60.0);
    assert!(
        !rt.core().wheel_gesture_active(),
        "unphased mouse wheel must not rely on phased trackpad gesture flag",
    );
    assert!(
        scroll_promotes_drawables(rt.core(), false),
        "unphased mouse-wheel scrolling must promote drawables immediately",
    );
}

#[test]
fn virtual_fill_only_frames_do_not_promote_drawables_while_scroll_and_motion_do() {
    use std::borrow::Cow;

    use crate::runtime::AnimSource;
    use crate::{Color, Env, GrowthSpec, Runtime, ScrollSpec, Spring, VirtualFill, col, el};

    let keys: Vec<String> = (0..40).map(|i| format!("r{i}")).collect();
    let mut rt = Runtime::new(
        keys,
        |keys: &Vec<String>, _| {
            let list = col()
                .key("rows")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_overscan(2.0, 1.75)
                .virtual_fill(VirtualFill::Budgeted)
                .virtual_rows(
                    keys.len(),
                    58.0,
                    |k: &Vec<String>, i| Cow::Borrowed(k[i].as_str()),
                    |_: &Vec<String>, _| el().w_full().h(58.0).fill(Color::WHITE),
                );
            col()
                .key("scroll")
                .w_full()
                .h_full()
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list)
        },
        (1280.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);

    // Frame 1 schedules background overscan hydration (VIRTUAL_FILL only).
    assert!(rt.frame(1.0 / 60.0), "Budgeted list schedules follow-up VIRTUAL_FILL frames");
    assert_eq!(rt.core().anim_sources(), AnimSource::VIRTUAL_FILL);
    assert!(
        !frame_promotes_drawables(rt.core(), false, false, false, None),
        "background-only VIRTUAL_FILL must not count as drawable-promoting active motion",
    );

    // Even if already in TwoWarm, a VIRTUAL_FILL-only frame cools back to Two instead of
    // promoting TwoWarm -> Three (avoiding a 3rd full-screen IOSurface).
    let mut warm = DrawableCountPolicy::TwoWarm;
    let active = frame_promotes_drawables(rt.core(), false, false, false, None);
    let scroll = scroll_promotes_drawables(rt.core(), false);
    assert_eq!(warm.settle_frame(active, scroll), None);
    assert_eq!(warm, DrawableCountPolicy::Two);

    // Tracing alone does not promote an idle or VIRTUAL_FILL-only runtime; external motion
    // (window move / video / compositor) still promotes, with or without tracing.
    assert!(!frame_promotes_drawables(rt.core(), false, true, false, None));
    assert!(!frame_promotes_drawables(rt.core(), true, true, false, None));
    assert!(frame_promotes_drawables(rt.core(), false, false, true, None));
    assert!(frame_promotes_drawables(rt.core(), false, true, true, None));

    // Across all follow-up overscan hydration frames, Two stays at Two.
    let mut policy = DrawableCountPolicy::Two;
    let mut fill_frames = 0usize;
    for _ in 0..32 {
        if rt.frame(1.0 / 60.0) {
            fill_frames += 1;
            assert!(fill_frames < 20, "Budgeted fill must finish promptly");
            assert_eq!(rt.core().anim_sources(), AnimSource::VIRTUAL_FILL);
            let active = frame_promotes_drawables(rt.core(), false, false, false, None);
            let scroll = scroll_promotes_drawables(rt.core(), false);
            assert!(!active);
            assert_eq!(policy.settle_frame(active, scroll), None);
            assert_eq!(policy, DrawableCountPolicy::Two);
        } else if rt.wake_deadline().is_none() {
            break;
        }
    }
    assert!(fill_frames >= 1, "expected at least one follow-up VIRTUAL_FILL frame");
    assert_eq!(policy, DrawableCountPolicy::Two);

    // Interactive scrolling promotes Two -> Three immediately.
    rt.wheel(100.0, 100.0, -60.0);
    let _ = rt.frame(1.0 / 60.0);
    let scroll_active = scroll_promotes_drawables(rt.core(), false);
    let active = frame_promotes_drawables(rt.core(), false, false, false, None);
    assert!(active && scroll_active);
    assert_eq!(policy.settle_frame(active, scroll_active), Some(2));
    assert_eq!(policy, DrawableCountPolicy::Three);

    // Non-scroll spring animation (AnimSource::TRACKS) promotes Two -> TwoWarm -> Three.
    let mut motion_rt = Runtime::new(
        0.0f32,
        |x: &f32, _| {
            col()
                .size(240.0, 100.0)
                .child(el().key("m").size(40.0, 20.0).offset(*x, 0.0).fill(Color::WHITE))
        },
        (240.0, 100.0),
        Env::new(true, 1.0),
    );
    motion_rt.set_system_reduced_motion(false);
    motion_rt.frame(0.0);
    motion_rt.update(|x, tx| {
        *x = 80.0;
        tx.motion(Spring::SMOOTH);
    });
    let mut motion_policy = DrawableCountPolicy::Two;
    assert!(motion_rt.frame(1.0 / 60.0));
    assert_ne!(motion_rt.core().anim_sources() & AnimSource::TRACKS, 0);
    let active1 = frame_promotes_drawables(motion_rt.core(), false, false, false, None);
    assert!(active1, "spring motion frame 1 must warm drawables");
    assert!(frame_promotes_drawables(motion_rt.core(), false, true, false, None));
    assert_eq!(motion_policy.settle_frame(active1, false), None);
    assert_eq!(motion_policy, DrawableCountPolicy::TwoWarm);

    assert!(motion_rt.frame(1.0 / 60.0));
    let active2 = frame_promotes_drawables(motion_rt.core(), false, false, false, None);
    assert!(active2, "spring motion frame 2 must promote TwoWarm -> Three");
    assert_eq!(motion_policy.settle_frame(active2, false), Some(2));
    assert_eq!(motion_policy, DrawableCountPolicy::Three);
}

#[test]
fn active_on_drag_promotes_drawables_immediately_on_first_frame_and_plain_press_does_not() {
    use crate::el::{Drag, el};
    use crate::{Cx, Env, Runtime};

    let mut plain = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| el().key("btn").size(200.0, 200.0).on_press(|_: &mut ()| {}),
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    plain.frame(0.0);
    plain.pointer_down(50.0, 50.0);
    plain.frame(1.0 / 60.0);
    assert!(!plain.core().input_gesture_active());
    let mut plain_policy = DrawableCountPolicy::Two;
    let plain_scroll = scroll_promotes_drawables(plain.core(), plain.core().input_gesture_active());
    assert!(!plain_scroll);
    assert_eq!(plain_policy.settle_frame(false, plain_scroll), None);
    assert_eq!(plain_policy, DrawableCountPolicy::Two);

    let mut drag = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            el().key("pad").size(200.0, 200.0).on_drag(|_: &mut (), _: &mut Drag, _| {})
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    drag.frame(0.0);
    drag.pointer_down(50.0, 50.0);
    drag.frame(1.0 / 60.0);
    assert!(drag.core().input_gesture_active());
    let mut drag_policy = DrawableCountPolicy::Two;
    let drag_scroll = scroll_promotes_drawables(drag.core(), drag.core().input_gesture_active());
    assert!(drag_scroll);
    assert_eq!(drag_policy.settle_frame(false, drag_scroll), Some(2));
    assert_eq!(drag_policy, DrawableCountPolicy::Three);

    drag.pointer_up(50.0, 50.0);
    drag.frame(0.0);
    assert!(!drag.core().input_gesture_active());
    assert!(!scroll_promotes_drawables(drag.core(), drag.core().input_gesture_active()));
}

#[test]
fn launch_drawables_cap_clamps_recreated_surface_latency_to_two_drawables() {
    use crate::window::surface::LaunchDrawables;

    let mut config = rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 2560,
        height: 1600,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let mut policy = LaunchDrawables::cap(&mut config);
    assert_eq!(config.desired_maximum_frame_latency, 1);
    assert_eq!(policy, DrawableCountPolicy::Two);
    assert_eq!(policy.settle_frame(false, false), None);
    assert_eq!(policy, DrawableCountPolicy::Two);

    config.desired_maximum_frame_latency = 1;
    assert_eq!(LaunchDrawables::cap(&mut config), DrawableCountPolicy::FixedTwo);
    assert_eq!(config.desired_maximum_frame_latency, 1);
}