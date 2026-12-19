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

fn test_open_args(node_index: usize) -> crate::runtime::paint::retained::RetainedOpenArgs {
    crate::runtime::paint::retained::RetainedOpenArgs {
        node_index,
        scale: 1.0,
        r_px: [10.0, 10.0, 210.0, 160.0],
        r_exact: [10.0, 10.0, 210.0, 160.0],
        clip_px: [0.0, 0.0, 240.0, 190.0],
        fade: [0.0; 4],
        fade_origin: [0.0; 4],
        parent_rigid: [0.0; 2],
        has_rounded_clip: false,
        is_turned: false,
        in_cache: false,
        blur: 0.0,
        lifted: false,
        isolate: false,
        layer_depth: 0,
    }
}

#[test]
fn detect_subtree_traits_evaluates_stick_bottom_against_active_wheel_target() {
    use crate::runtime::scroll::bottom::AT_BOTTOM;

    fn chat_view(_: &(), _: &mut Cx<()>) -> El {
        let mut list = col()
            .key("chat-scroll")
            .absolute(10.0, 10.0)
            .size(200.0, 150.0)
            .scroll(ScrollSpec { stick_bottom: true });
        for i in 0..32usize {
            list = list.child(
                el().key(format!("msg-{i}"))
                    .size(180.0, 28.0)
                    .fill(if i % 2 == 0 { CARD_A } else { CARD_B }),
            );
        }
        el().w_full().h_full().fill(BG).child(list)
    }

    let mut rt = Runtime::new((), chat_view, (240.0, 190.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    let _ = rt.frame(0.0);
    for _ in 0..16 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }

    let root_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("chat-scroll"))
        .expect("chat-scroll node");
    let root_id = rt.core().tree.nodes[root_idx].id;
    let args = test_open_args(root_idx);

    assert_eq!(rt.scroll_pinned("chat-scroll"), Some(true));
    assert!(
        rt.core().detect_subtree_traits(root_idx, args).1,
        "pinned stick_bottom scrollport must remain pose-blocked"
    );

    // Notch 1 UP leaves `st.offset` at `st.max` before the first ease step while the active
    // `WheelEase` targets above `st.max - AT_BOTTOM`.
    rt.wheel_event(
        WheelEvent::new(0.0, 120.0)
            .at(100.0, 80.0)
            .precise(false)
            .notch(true),
    );
    let (offset, max, target) = {
        let st = &rt.core().scroll.scrolls[&root_id];
        (
            st.offset,
            st.max,
            st.mode.wheel().expect("active upward WheelEase").target(),
        )
    };
    assert!(offset >= max - AT_BOTTOM);
    assert!(target < max - AT_BOTTOM);
    assert!(
        !rt.core().detect_subtree_traits(root_idx, args).1,
        "active upward WheelEase clearing AT_BOTTOM must not block detect_subtree_traits"
    );

    // Aiming back to the bottom keeps the scrollport blocked so re-pinning still runs.
    rt.wheel_event(
        WheelEvent::new(0.0, -120.0)
            .at(100.0, 80.0)
            .precise(false)
            .notch(true),
    );
    assert!(
        rt.core().detect_subtree_traits(root_idx, args).1,
        "scrollport retargeted back to bottom must remain pose-blocked"
    );

    // Even when detached above bottom, an active downward WheelEase targeting bottom stays blocked.
    rt.wheel_event(
        WheelEvent::new(0.0, 120.0)
            .at(100.0, 80.0)
            .precise(true)
            .notch(false),
    );
    for _ in 0..16 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
    // Advance past `WheelLock`'s `RUN_IDLE` (0.5 s) so the unphased precise scroll does not
    // coerce the following notched event back into a precise jump (`DeltaKind::Precise`).
    let _ = rt.frame(0.6);
    assert!(!rt.core().detect_subtree_traits(root_idx, args).1);
    rt.core_mut().scroll.scrolls.get_mut(&root_id).unwrap().max = f64::NAN;
    assert!(
        rt.core().detect_subtree_traits(root_idx, args).1,
        "non-finite stick_bottom max must remain pose-blocked"
    );
    rt.core_mut().scroll.scrolls.get_mut(&root_id).unwrap().max = max;
    rt.wheel_event(
        WheelEvent::new(0.0, -120.0)
            .at(100.0, 80.0)
            .precise(false)
            .notch(true),
    );
    let down_wheel = rt.core().scroll.scrolls[&root_id]
        .mode
        .wheel()
        .expect("active downward WheelEase");
    assert!(down_wheel.ends_at_end() && down_wheel.target() >= max - AT_BOTTOM);
    assert!(
        rt.core().detect_subtree_traits(root_idx, args).1,
        "downward WheelEase targeting within AT_BOTTOM must stay pose-blocked"
    );

}

#[test]
fn detect_subtree_traits_admits_stationary_inner_scroll_chrome_and_blocks_active() {
    use std::cell::Cell;
    use std::rc::Rc;

    use crate::present::{ScrollChromeDriver, VerticalNativeBarSnapshot};

    struct StubInnerChrome(Rc<Cell<Option<f64>>>);
    impl ScrollChromeDriver for StubInnerChrome {
        fn on_normal_scroll(&self, _: crate::ScrollPos, _: bool, _: bool, _: f64) {}
        fn snapshot_vertical_native(&self, _: f64) -> Option<VerticalNativeBarSnapshot> {
            None
        }
        fn commit_pose_scroll(
            &self,
            _: crate::ScrollPos,
            _: [f32; 4],
            _: [f32; 4],
            _: bool,
            _: f64,
        ) {
        }
        fn post_pose_hold_wake_at(&self, now: f64) -> Option<f64> {
            self.0.get().filter(|&until| until.is_finite() && until > now)
        }
    }

    let hold_due = Rc::new(Cell::new(None));
    let mut rt = Runtime::new(
        Rc::clone(&hold_due),
        |due: &Rc<Cell<Option<f64>>>, _: &mut Cx<Rc<Cell<Option<f64>>>>| {
            let drv: Rc<dyn ScrollChromeDriver> = Rc::new(StubInnerChrome(Rc::clone(due)));
            let inner = col()
                .key("inner-scroll")
                .size(180.0, 50.0)
                .scroll(ScrollSpec::default())
                .bind_path(move |_, patch| {
                    patch.native_scroll_chrome(Rc::clone(&drv));
                })
                .child(el().size(180.0, 240.0).fill(CARD_A));
            let wrapper = col()
                .key("inner-wrap")
                .size(180.0, 50.0)
                .child(inner)
                .child(el().key("scroll-bar").size(6.0, 40.0).fill(CARD_B))
                .child(el().key("scroll-bar-x").size(40.0, 6.0).fill(CARD_B));
            el().w_full().h_full().fill(BG).child(
                col()
                    .key("outer-scroll")
                    .absolute(10.0, 10.0)
                    .size(210.0, 160.0)
                    .scroll(ScrollSpec::default())
                    .child(wrapper)
                    .child(el().size(180.0, 400.0).fill(CARD_B)),
            )
        },
        (240.0, 190.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    let _ = rt.frame(0.0);

    let find_idx = |rt: &Runtime<Rc<Cell<Option<f64>>>>, key: &str| {
        rt.core()
            .tree
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing node {key}"))
    };
    let root_idx = find_idx(&rt, "outer-scroll");
    let vbar_id = rt.core().tree.nodes[find_idx(&rt, "scroll-bar")].id;
    let hbar_id = rt.core().tree.nodes[find_idx(&rt, "scroll-bar-x")].id;
    let args = test_open_args(root_idx);

    assert!(
        !rt.core().detect_subtree_traits(root_idx, args).1,
        "stationary inner scroll_chrome must not block outer detect_subtree_traits"
    );

    // Active or clock-skewed pending post-pose hold (`clock < hold_until <= now_clock`) blocks
    // until `clock` reaches `hold_until` and `poll_expired_pose_hold(self.clock)` can expire it.
    let base_clock = rt.core().clock;
    hold_due.set(Some(base_clock + 0.05));
    assert!(
        rt.core().detect_subtree_traits(root_idx, args).1,
        "active inner scroll_chrome post-pose hold must block outer detect_subtree_traits"
    );
    let mut skewed_wall = crate::ManualClock::new(60.0);
    skewed_wall.seek(base_clock + 0.1);
    rt.core_mut().frame.set_test_clock(skewed_wall);
    assert!(
        rt.core().detect_subtree_traits(root_idx, args).1,
        "clock-skewed inner scroll_chrome post-pose hold (clock < hold_until <= now_clock) must stay blocked"
    );
    rt.core_mut().clock = base_clock + 0.05;
    assert!(
        !rt.core().detect_subtree_traits(root_idx, args).1,
        "expired inner scroll_chrome hold wake must re-admit outer detect_subtree_traits"
    );
    hold_due.set(None);

    for bar_id in [vbar_id, hbar_id] {
        rt.core_mut().scene.animate(
            bar_id,
            rune_motion::prop::OPACITY,
            0.5,
            crate::Anim::new(rune_motion::Curve::linear(0.2)),
        );
        assert!(rt.core().scene.store().is_node_animating(bar_id));
        assert!(
            rt.core().detect_subtree_traits(root_idx, args).1,
            "animating inner scroll-bar sibling must block outer detect_subtree_traits"
        );
        rt.core_mut()
            .scene
            .snap(bar_id, rune_motion::prop::OPACITY, 1.0);
        assert!(!rt.core().detect_subtree_traits(root_idx, args).1);
    }

    rt.update(|_, tx| tx.scroll_to("inner-scroll", 0.0, 120.0));
    let _ = rt.frame(1.0 / 120.0);
    assert!(
        rt.core().detect_subtree_traits(root_idx, args).1,
        "actively gliding inner scroller must block outer detect_subtree_traits"
    );
}

#[test]
fn ambient_loop_wake_is_deferred_while_lazy_pose_arm_pending_until_cap() {
    let mut rt = make_survival_runtime(true, false);
    let (due, _) = rt
        .core()
        .motion
        .raw_loop_wake()
        .expect("30 Hz DotCycle must arm raw_loop_wake");

    rt.wheel_event(
        WheelEvent::new(0.0, -72.0)
            .at(100.0, 100.0)
            .precise(false)
            .notch(true),
    );
    rt.core_mut().motion.set_scroll_hold_wake(None);
    rt.core_mut().clock = due + 0.01;
    // Simulate a due non-`ambient` deferrable wake (e.g. a waiting animated icon frame) where
    // `self.ambient` is `None` and `has_continuous_pose_blocker_for` relies on deferral.
    rt.core_mut().ambient = None;
    rt.core_mut().motion.add_anim_sources(AnimSource::ICON_ANIM);

    {
        let bridge = rt.core_mut().paint.present.as_deref_mut().unwrap();
        assert!(bridge.armed_pose_layer().is_none());
        assert!(!bridge.already_attempted_arm_for_current_rev());
        bridge.clear_lazy_pose_arm();
    }
    assert!(
        !super::guard::can_defer_ambient_loop_wake(rt.core(), due + 0.01),
        "unarmed viewport without wants_lazy_pose_arm must not defer ambient loop_wake"
    );
    assert!(
        rt.core().has_continuous_pose_blocker(),
        "due non-ambient loop_wake without pending lazy arm must block"
    );

    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .request_lazy_pose_arm();
    assert!(
        super::guard::can_defer_ambient_loop_wake(rt.core(), due + 0.01),
        "pending lazy pose arm during active scroll must defer due ambient loop_wake"
    );
    assert!(
        !rt.core().has_continuous_pose_blocker(),
        "pending lazy pose arm during active scroll must exempt due deferrable loop_wake"
    );

    // Past `MAX_AMBIENT_LOOP_DEFER`, deferral stops and the blocker returns.
    rt.core_mut().clock = due + MAX_AMBIENT_LOOP_DEFER + 0.001;
    assert!(
        !super::guard::can_defer_ambient_loop_wake(rt.core(), due + MAX_AMBIENT_LOOP_DEFER + 0.001),
        "pending lazy pose arm deferral must stop at MAX_AMBIENT_LOOP_DEFER"
    );
    assert!(rt.core().has_continuous_pose_blocker());

    // Due `scroll_hold_wake` is never deferred while arming.
    rt.core_mut().clock = due + 0.01;
    rt.core_mut()
        .motion
        .set_scroll_hold_wake(Some((due + 0.005, due + 0.005)));
    assert!(
        !super::guard::can_defer_ambient_loop_wake(rt.core(), due + 0.01),
        "due scroll_hold_wake must never be deferred while arming"
    );
    assert!(rt.core().has_continuous_pose_blocker());

    // Structurally failed arm attempts on the current `base_stream_rev` must not keep deferring.
    rt.core_mut().motion.set_scroll_hold_wake(None);
    assert!(!rt.core().has_continuous_pose_blocker());
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .note_arm_failed_for_current_rev();
    assert!(
        !super::guard::can_defer_ambient_loop_wake(rt.core(), due + 0.01),
        "failed arm revision must not defer ambient loop_wake"
    );
    assert!(rt.core().has_continuous_pose_blocker());
    rt.present_shutdown();

    // At rest (no active scroll gesture), `wants_lazy_pose_arm` alone must not defer loop_wake.
    let mut rt_rest = make_survival_runtime(true, false);
    let (rest_due, _) = rt_rest
        .core()
        .motion
        .raw_loop_wake()
        .expect("30 Hz DotCycle must arm raw_loop_wake");
    rt_rest
        .core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .request_lazy_pose_arm();
    rt_rest.core_mut().ambient = None;
    rt_rest.core_mut().clock = rest_due + 0.01;
    rt_rest.core_mut().motion.add_anim_sources(AnimSource::ICON_ANIM);
    rt_rest.core_mut().motion.set_scroll_hold_wake(None);
    assert!(
        !super::guard::can_defer_ambient_loop_wake(rt_rest.core(), rest_due + 0.01),
        "pending lazy pose arm at rest must not defer ambient loop_wake"
    );
    assert!(rt_rest.core().has_continuous_pose_blocker());
    rt_rest.present_shutdown();
}
