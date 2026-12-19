//! Regression tests for `PoseOnly` survival across paced ambient `loop_wake` ticks, arm-time
//! staging guards (`prepare_pose_arm_staging`), unphased `WheelEase` subpixel hover-jitter
//! suppression, and zero-yield / dirty-subreason telemetry wiring.

use rune_motion::{Spring, Vec2};
use rune_present::PoseDirtySubreason;
#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;

use super::MAX_AMBIENT_LOOP_DEFER;
use crate::present::{
    PopulatedRange, PoseRejectReason, PresentBridge, PropertyUpdate, RetainedLayerId,
    RetainedLayerSpec, ScrollConfig,
};
use crate::runtime::AnimSource;
use crate::{
    Color, Cx, Cycle, DotCycle, DotCycleDot, El, Env, GesturePhase, Runtime, ScrollSpec,
    TouchPhase, WheelEvent, col, el,
};

const BG: Color = Color {
    r: 0.07,
    g: 0.09,
    b: 0.12,
    a: 1.0,
};
const CARD_A: Color = Color {
    r: 0.16,
    g: 0.21,
    b: 0.29,
    a: 1.0,
};
const CARD_B: Color = Color {
    r: 0.20,
    g: 0.27,
    b: 0.36,
    a: 1.0,
};
const ACCENT: Color = Color {
    r: 0.25,
    g: 0.72,
    b: 0.96,
    a: 1.0,
};

const SPINNER_STOPS: &[(f32, f32)] = &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)];
static SPINNER_DOTS: [DotCycleDot; 2] = [
    DotCycleDot {
        x: 2.0,
        y: 6.0,
        size: 4.0,
        radius: 1.0,
        still: 0.5,
        cycle: Some(Cycle {
            period: 1.0,
            phase: 0.0,
            stops: SPINNER_STOPS,
            still: 0.5,
            fps: 30.0,
        }),
    },
    DotCycleDot {
        x: 10.0,
        y: 6.0,
        size: 4.0,
        radius: 1.0,
        still: 0.5,
        cycle: Some(Cycle {
            period: 1.0,
            phase: 0.5,
            stops: SPINNER_STOPS,
            still: 0.5,
            fps: 30.0,
        }),
    },
];

struct SurvivalState {
    tick: u32,
    spinner_outside: bool,
    spinner_inside: bool,
}

fn spinner_el(key: &'static str) -> El {
    el().key(key)
        .size(16.0, 16.0)
        .pixel_snap(false)
        .dot_cycle(DotCycle {
            view: 16.0,
            color: ACCENT,
            fps: 30.0,
            dots: &SPINNER_DOTS,
            essential: false,
        })
}

fn survival_view(s: &SurvivalState, _: &mut Cx<SurvivalState>) -> El {
    let mut list = col()
        .key("scroll-list")
        .absolute(10.0, 22.0)
        .size(200.0, 160.0)
        .scroll(ScrollSpec::default());
    if s.spinner_inside {
        list = list.child(spinner_el("inside-spinner"));
    }
    for i in 0..32usize {
        list = list.child(
            el().key(format!("row-{i}"))
                .size(180.0, 28.0)
                .fill(if i % 2 == 0 { CARD_A } else { CARD_B }),
        );
    }
    let spec = RetainedLayerSpec::new(RetainedLayerId(81)).with_scroll(ScrollConfig::vertical(
        PopulatedRange::vertical(0.0, 960.0),
        0.0,
    ));
    let mut root = el().w_full().h_full().fill(BG);
    if s.spinner_outside {
        root = root.child(
            el().key("hud-bar")
                .absolute(10.0, 4.0)
                .size(200.0, 16.0)
                .child(spinner_el("hud-spinner")),
        );
    }
    let _ = s.tick;
    root.child(list.retained_layer(spec))
}

fn make_survival_runtime(spinner_outside: bool, spinner_inside: bool) -> Runtime<SurvivalState> {
    let mut rt = Runtime::new(
        SurvivalState {
            tick: 0,
            spinner_outside,
            spinner_inside,
        },
        survival_view,
        (240.0, 190.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    let _ = rt.frame(0.0);
    rt
}

#[test]
fn ambient_dot_cycle_loop_wake_is_deferred_during_pose_scroll_up_to_cap() {
    for (outside, inside) in [(true, false), (false, true)] {
        let mut rt = make_survival_runtime(outside, inside);
        let (due, _) = rt
            .core()
            .motion
            .raw_loop_wake()
            .expect("30 Hz DotCycle must arm raw_loop_wake");
        assert!(!rt.core().motion.loops_active());

        let _ = rt
            .present_arm_pose_headless([240, 190])
            .expect("retained scrollport must arm PoseOnly");

        rt.core_mut().clock = due + 0.01;
        rt.core_mut().motion.set_scroll_hold_wake(None);
        rt.core_mut().motion.add_anim_sources(AnimSource::LOOP);
        rt.wheel_event(
            WheelEvent::new(0.0, -24.0)
                .at(100.0, 100.0)
                .phase(GesturePhase::Began)
                .precise(true),
        );
        rt.core_mut().motion.set_scroll_hold_wake(None);
        assert_eq!(
            rt.core().can_pose_only_frame(),
            Ok(()),
            "due 30 Hz DotCycle inside deferral window must keep PoseOnly armed (outside={outside}, inside={inside})"
        );

        // Once the deferral window hits `MAX_AMBIENT_LOOP_DEFER`, `PoseOnly` must yield.
        rt.core_mut().clock = due + MAX_AMBIENT_LOOP_DEFER + 0.001;
        assert_eq!(
            rt.core().can_pose_only_frame(),
            Err(PoseRejectReason::UnrelatedDirtyOrCommit),
            "overdue ambient loop_wake at cap must exit PoseOnly so the spinner ticks"
        );

        // A due `scroll_hold_wake` is never deferred even inside the ambient loop window.
        rt.core_mut().clock = due + 0.02;
        rt.core_mut()
            .motion
            .set_scroll_hold_wake(Some((due + 0.015, due + 0.015)));
        assert_eq!(
            rt.core().can_pose_only_frame(),
            Err(PoseRejectReason::UnrelatedDirtyOrCommit),
            "due scroll_hold_wake must never be deferred"
        );

        // Mixed deadlines (e.g. tooltip fade / delayed start) also cancel deferral immediately.
        rt.core_mut().motion.set_scroll_hold_wake(None);
        assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
        rt.core_mut().paint.keep.or_insert().cycles.other_deadline();
        assert_eq!(
            rt.core().can_pose_only_frame(),
            Err(PoseRejectReason::UnrelatedDirtyOrCommit),
            "mixed raw_loop_wake deadline must never be deferred"
        );
        rt.present_shutdown();
    }
}

#[test]
fn ambient_loop_wake_is_not_deferred_for_independent_present_without_scroll() {
    fn indep_view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(82)).with_independent_present(true);
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                el().key("hud-bar")
                    .absolute(10.0, 4.0)
                    .size(200.0, 16.0)
                    .child(spinner_el("indep-hud-spinner")),
            )
            .child(
                el().key("indep-card")
                    .absolute(10.0, 28.0)
                    .size(120.0, 80.0)
                    .fill(CARD_A)
                    .retained_layer(spec),
            )
    }

    let mut rt = Runtime::new((), indep_view, (240.0, 190.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    let _ = rt.frame(0.0);
    let (due, _) = rt
        .core()
        .motion
        .raw_loop_wake()
        .expect("30 Hz DotCycle must arm raw_loop_wake");

    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("independent_present layer must arm PoseOnly");
    let _ = rt
        .core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .send_property(
            PropertyUpdate::SetTranslation {
                id: RetainedLayerId(82),
                target: Vec2::new(40.0, 0.0),
                spring: Some(Spring::new(0.2, 0.0)),
            },
            0.0,
        );

    {
        let bridge = rt.core().paint.present.as_deref().unwrap();
        assert!(bridge.single_layer_wants_independent_present());
        assert!(bridge.is_animating());
        assert!(bridge.can_take_pose_only_frame());
        assert!(!bridge.has_pending_pose_wheel());
    }
    assert!(!rt.core().has_active_pose_scroll_gesture());
    assert!(!rt.core().touch_pan_active());

    rt.core_mut().clock = due + 0.01;
    rt.core_mut().motion.set_scroll_hold_wake(None);
    rt.core_mut().motion.add_anim_sources(AnimSource::LOOP);
    assert!(
        !super::guard::can_defer_ambient_loop_wake(rt.core(), due + 0.01),
        "independent_present animation without active scroll motion must not defer ambient loop_wake"
    );
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Err(PoseRejectReason::UnrelatedDirtyOrCommit),
        "due ambient loop_wake must resume immediately when no scroll motion is active"
    );
    rt.present_shutdown();
}

#[test]
fn ambient_loop_wake_is_not_deferred_for_deferred_touch_pan_lift_while_coasting() {
    let mut rt = make_survival_runtime(true, false);
    let (due, _) = rt
        .core()
        .motion
        .raw_loop_wake()
        .expect("30 Hz DotCycle must arm raw_loop_wake");
    assert!(due > 0.0);
    assert!(!rt.core().motion.loops_active());

    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("retained scrollport must arm PoseOnly");

    rt.touch(1, TouchPhase::Started, 100.0, 160.0, 0.00);
    rt.touch(1, TouchPhase::Moved, 100.0, 140.0, 0.01);
    rt.touch(1, TouchPhase::Moved, 100.0, 120.0, 0.02);
    rt.touch(1, TouchPhase::Moved, 100.0, 100.0, 0.03);
    rt.touch(1, TouchPhase::Moved, 100.0, 80.0, 0.04);
    rt.touch(1, TouchPhase::Ended, 100.0, 80.0, 0.045);
    rt.core_mut().motion.set_scroll_hold_wake(None);

    assert!(
        rt.core_mut().prepare_deferred_touch_coast_for_pose(),
        "deferred touch-pan lift with fling velocity must arm coast with pending pan"
    );
    assert!(rt.core().touch_coast_animating());
    assert!(rt.core().has_active_pose_scroll_gesture());
    assert!(!rt.core().touch_pan_active());
    {
        let bridge = rt.core().paint.present.as_deref().unwrap();
        assert!(bridge.has_pending_pose_wheel());
        assert!(rt.core().bridge_ready_is_deferred_touch_pan(bridge));
    }

    rt.core_mut().clock = due + 0.01;
    rt.core_mut().motion.add_anim_sources(AnimSource::LOOP);
    assert!(
        !super::guard::can_defer_ambient_loop_wake(rt.core(), due + 0.01),
        "deferred touch-pan lift must not defer ambient loop_wake while touch_coast_animating() is true"
    );
    assert_eq!(
        rt.core().can_pose_only_frame_with_touch_coast(),
        Err(PoseRejectReason::UnrelatedDirtyOrCommit),
        "due ambient loop_wake must not be deferred across a deferred touch-pan lift"
    );

    // Clearing the deferred-pan marker (as the next coast frame does) restores deferral eligibility.
    rt.core_mut().paint.deferred_touch_coast_pan = None;
    assert!(
        super::guard::can_defer_ambient_loop_wake(rt.core(), due + 0.01),
        "non-deferred touch coast inside the deferral window must remain eligible to defer"
    );
    rt.present_shutdown();
}

#[test]
fn prepare_pose_arm_staging_clears_resting_request_and_blocks_non_chrome_tracks_or_live() {
    let mut rt = make_survival_runtime(false, false);

    // 1. At rest with no active scroll gesture or pending wheel, a stale lazy arm request is
    //    cleared so resting frames never stage a doomed `ArmAndDraw`.
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .request_lazy_pose_arm();
    assert!(!rt.core_mut().prepare_pose_arm_staging());
    assert!(
        !rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "stale lazy_pose_arm must be cleared when scroll motion has already stopped"
    );

    // 2. While scrolling with no immediate blocker, arm staging is permitted.
    rt.wheel_event(
        WheelEvent::new(0.0, -72.0)
            .at(100.0, 100.0)
            .precise(false)
            .notch(true),
    );
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .request_lazy_pose_arm();
    assert!(rt.core().scroll.has_active_wheel_ease());
    assert!(rt.core_mut().prepare_pose_arm_staging());

    // 3. Non-chrome `AnimSource::TRACKS` and `AnimSource::LIVE` veto immediate arm staging while
    //    leaving `has_continuous_pose_blocker` false and preserving `lazy_pose_arm` for the next
    //    settled commit once the transient animation completes.
    for blocker in [AnimSource::TRACKS, AnimSource::LIVE] {
        rt.core_mut().motion.add_anim_sources(blocker);
        assert!(!rt.core().has_continuous_pose_blocker());
        assert!(
            !rt.core_mut().prepare_pose_arm_staging(),
            "active non-chrome blocker {blocker:#x} must suppress doomed ArmAndDraw"
        );
        assert!(
            rt.core()
                .paint
                .present
                .as_deref()
                .unwrap()
                .wants_lazy_pose_arm(),
            "transient blocker {blocker:#x} must keep lazy_pose_arm pending while scrolling"
        );
        let cleared = rt.core().motion.anim_sources() & !blocker;
        rt.core_mut().motion.set_anim_sources(cleared);
    }
    assert!(rt.core_mut().prepare_pose_arm_staging());
    rt.present_shutdown();
}

#[test]
fn zero_yield_suppression_and_dirty_subreason_telemetry_increment_accurately() {
    let mut rt = make_survival_runtime(false, false);

    // 1. Two consecutive zero-yield `ViewDirty` rejections increment `dirty_subreasons[ViewDirty]`
    //    on every rejection and `zero_yield_suppressions` once `MAX_ZERO_YIELD_REARMS` is hit.
    for expected_streak in 1..=PresentBridge::MAX_ZERO_YIELD_REARMS {
        let _ = rt
            .present_arm_pose_headless([240, 190])
            .expect("arm before zero-yield rejection");
        rt.wheel_event(
            WheelEvent::new(0.0, -24.0)
                .at(100.0, 100.0)
                .phase(GesturePhase::Began)
                .precise(true),
        );
        rt.update(|s, _| s.tick += 1);
        let preflight = rt.core().can_pose_only_frame();
        assert_eq!(preflight, Err(PoseRejectReason::UnrelatedDirtyOrCommit));
        rt.core_mut()
            .record_pose_gate_rejection(false, false, preflight, false, false);
        let tel = rt.present_pose_telemetry();
        assert_eq!(
            tel.dirty_subreason_count(PoseDirtySubreason::ViewDirty),
            u64::from(expected_streak)
        );
        assert_eq!(
            tel.zero_yield_suppressions,
            u64::from(expected_streak >= PresentBridge::MAX_ZERO_YIELD_REARMS)
        );
        if expected_streak < PresentBridge::MAX_ZERO_YIELD_REARMS {
            let _ = rt.frame(1.0 / 120.0);
        }
    }

    // Repeated same-gesture re-arm while already suppressed in the same gesture (e.g.
    // `try_begin_pose_frame` followed by `rollback_wheel_ease_pose` on `OutsidePaintedCoverage`)
    // must not double-count `zero_yield_suppressions`.
    let before = rt.present_pose_telemetry().zero_yield_suppressions;
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .request_same_gesture_rearm();
    assert_eq!(rt.present_pose_telemetry().zero_yield_suppressions, before);

    // Dropping a pending `lazy_pose_arm` on disarm at `MAX_ZERO_YIELD_REARMS` followed
    // immediately by `request_same_gesture_rearm()` counts suppression once, not twice.
    let _ = rt.frame(1.0 / 120.0);
    for attempt in 1..=PresentBridge::MAX_ZERO_YIELD_REARMS {
        let _ = rt
            .present_arm_pose_headless([240, 190])
            .expect("arm before disarm-with-pending rejection");
        let bridge = rt.core_mut().paint.present.as_deref_mut().unwrap();
        bridge.request_same_gesture_rearm();
        let _ = bridge.invalidate_pose(PoseRejectReason::OutsidePaintedCoverage, None, Vec2::ZERO);
        bridge.request_same_gesture_rearm();
        if attempt < PresentBridge::MAX_ZERO_YIELD_REARMS {
            rt.update(|s, _| s.tick += 1);
            let _ = rt.frame(1.0 / 120.0);
        }
    }
    assert_eq!(
        rt.present_pose_telemetry().zero_yield_suppressions,
        before + 1
    );
    rt.update(|s, _| s.tick += 1);

    // 2. Non-chrome `AnimSource::TRACKS` records `AnimationActive` and sets the blocking mask bit.
    let _ = rt.frame(1.0 / 120.0);
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("arm before tracks rejection");
    rt.wheel_event(
        WheelEvent::new(0.0, -24.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    rt.core_mut().motion.add_anim_sources(AnimSource::TRACKS);
    let preflight = rt.core().can_pose_only_frame();
    assert_eq!(preflight, Err(PoseRejectReason::UnrelatedDirtyOrCommit));
    let anim_before = rt
        .present_pose_telemetry()
        .dirty_subreason_count(PoseDirtySubreason::AnimationActive);
    rt.core_mut()
        .record_pose_gate_rejection(false, false, preflight, false, false);
    let tel = rt.present_pose_telemetry();
    assert_eq!(
        tel.dirty_subreason_count(PoseDirtySubreason::AnimationActive),
        anim_before + 1
    );
    assert_ne!(tel.blocking_anim_sources_mask & AnimSource::TRACKS, 0);
    rt.present_shutdown();
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[test]
fn subpixel_scroll_hover_jitter_covers_unphased_vertical_and_horizontal_wheel_ease() {
    use crate::window::host::events::is_subpixel_scroll_hover_jitter;

    fn dual_axis_view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                col()
                    .key("v-scroll")
                    .absolute(0.0, 0.0)
                    .size(120.0, 160.0)
                    .scroll(ScrollSpec::default())
                    .child(el().size(120.0, 800.0).fill(CARD_A)),
            )
            .child(
                col()
                    .key("h-scroll")
                    .absolute(120.0, 0.0)
                    .size(120.0, 160.0)
                    .scroll_x()
                    .child(el().size(800.0, 160.0).fill(CARD_B)),
            )
    }

    let mut rt = Runtime::new((), dual_axis_view, (240.0, 160.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    let _ = rt.frame(0.0);

    // At rest, subpixel hover drift is not suppressed.
    rt.pointer_move(60.0, 80.0);
    assert!(!is_subpixel_scroll_hover_jitter(rt.core(), 60.2, 79.8));

    // Unphased vertical notched wheel starts `WheelEase` without a trackpad gesture phase.
    rt.wheel_event(
        WheelEvent::new(0.0, -72.0)
            .at(60.0, 80.0)
            .precise(false)
            .notch(true),
    );
    assert!(!rt.core().wheel_gesture_active());
    assert!(rt.core().scroll.has_active_wheel_ease());
    assert!(is_subpixel_scroll_hover_jitter(rt.core(), 60.2, 79.8));
    assert!(!is_subpixel_scroll_hover_jitter(rt.core(), 60.6, 80.0));

    // Also verify unphased horizontal `WheelEase` suppresses subpixel jitter without a phase.
    let mut rt_x = Runtime::new((), dual_axis_view, (240.0, 160.0), Env::new(true, 1.0));
    rt_x.set_system_reduced_motion(false);
    let _ = rt_x.frame(0.0);
    rt_x.pointer_move(180.0, 80.0);
    rt_x.wheel_event(
        WheelEvent::new(-72.0, 0.0)
            .at(180.0, 80.0)
            .precise(false)
            .notch(true),
    );
    assert!(!rt_x.core().wheel_gesture_active());
    assert!(rt_x.core().scroll.has_active_wheel_ease());
    assert!(is_subpixel_scroll_hover_jitter(rt_x.core(), 180.2, 79.8));
    assert!(!is_subpixel_scroll_hover_jitter(rt_x.core(), 180.6, 80.0));
}
