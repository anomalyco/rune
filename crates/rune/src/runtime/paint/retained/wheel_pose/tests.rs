//! Regression tests keeping GPU pose-only retained scrolling armed across stationary passive HUD
//! shape updates (`El::shape_with_rev`) and transient frame-gate / post-submit rejections while:
//! - still exiting immediately on active live shapes (`El::shape_with_live`) and passive shapes
//!   inside the armed retained scroll subtree,
//! - guaranteeing one trailing full flush when a `PoseOnly` `WheelEase` lands with deferred
//!   passive HUD shapes, and
//! - capping consecutive zero-yield arm-then-reject cycles (`MAX_ZERO_YIELD_REARMS == 2`) so
//!   persistent blockers never thrash `ArmAndDraw -> Disarm`.

use std::cell::Cell;
use std::rc::Rc;

use super::{PoseGateRejectAction, PoseGateRejectInput, classify_pose_gate_rejection};
use crate::present::{
    PopulatedRange, PoseFastPathState, PoseRejectReason, PresentBridge, RetainedLayerId,
    RetainedLayerSpec, ScrollConfig,
};
use crate::{Color, Cx, El, Env, LiveRev, Runtime, ScrollSpec, Shape, WheelEvent, col, el};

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
const HUD_COLOR: Color = Color {
    r: 0.25,
    g: 0.78,
    b: 0.48,
    a: 1.0,
};
const LIVE_COLOR: Color = Color {
    r: 0.92,
    g: 0.36,
    b: 0.24,
    a: 1.0,
};

struct HudScrollState {
    passive_rev: Rc<Cell<u64>>,
    retained_passive_rev: Rc<Cell<u64>>,
    live_rev: LiveRev,
    tick: u32,
}

fn hud_scroll_view(s: &HudScrollState, _: &mut Cx<HudScrollState>) -> El {
    let p_rev = Rc::clone(&s.passive_rev);
    let p_rev_draw = Rc::clone(&s.passive_rev);
    let r_rev = Rc::clone(&s.retained_passive_rev);
    let r_rev_draw = Rc::clone(&s.retained_passive_rev);
    let l_rev = s.live_rev.clone();
    let rows = (0..32usize).map(|i| {
        el().key(format!("row-{i}"))
            .size(180.0, 28.0)
            .fill(if i % 2 == 0 { CARD_A } else { CARD_B })
    });
    let spec = RetainedLayerSpec::new(RetainedLayerId(61)).with_scroll(ScrollConfig::vertical(
        PopulatedRange::vertical(0.0, 960.0),
        0.0,
    ));
    el().w_full()
        .h_full()
        .fill(BG)
        .child(
            el().key("passive-hud-chart")
                .absolute(10.0, 4.0)
                .size(100.0, 12.0)
                .shape_with_rev(p_rev, move |[w, h], _, sh: Shape| {
                    let frac = ((p_rev_draw.get() % 5) as f32 + 1.0) / 5.0;
                    sh.rect([0.0, 0.0, w * frac, h], HUD_COLOR)
                }),
        )
        .child(
            el().key("active-live-chart")
                .absolute(120.0, 4.0)
                .size(100.0, 12.0)
                .shape_with_live(&s.live_rev, move |[w, h], _, sh: Shape| {
                    let frac = ((l_rev.get() % 5) as f32 + 1.0) / 5.0;
                    sh.rect([0.0, 0.0, w * frac, h], LIVE_COLOR)
                }),
        )
        .child(
            col()
                .key("scroll-list")
                .absolute(10.0, 22.0)
                .size(200.0, 160.0)
                .scroll(ScrollSpec::default())
                .child(
                    el().key("retained-child-passive-shape")
                        .size(180.0, 20.0)
                        .shape_with_rev(r_rev, move |[w, h], _, sh: Shape| {
                            let frac = ((r_rev_draw.get() % 5) as f32 + 1.0) / 5.0;
                            sh.rect([0.0, 0.0, w * frac, h], HUD_COLOR)
                        }),
                )
                .children(rows)
                .retained_layer(spec),
        )
}

fn make_hud_scroll_runtime() -> (Runtime<HudScrollState>, Rc<Cell<u64>>, Rc<Cell<u64>>, LiveRev) {
    let passive_rev = Rc::new(Cell::new(1));
    let retained_passive_rev = Rc::new(Cell::new(1));
    let live_rev = LiveRev::new();
    let mut rt = Runtime::new(
        HudScrollState {
            passive_rev: Rc::clone(&passive_rev),
            retained_passive_rev: Rc::clone(&retained_passive_rev),
            live_rev: live_rev.clone(),
            tick: 0,
        },
        hud_scroll_view,
        (240.0, 190.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    let _ = rt.frame(0.0);
    for _ in 0..16 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
    (rt, passive_rev, retained_passive_rev, live_rev)
}

#[test]
fn passive_hud_shape_rev_admits_pose_only_while_retained_and_active_shapes_exit_pose() {
    let (mut rt, passive_rev, retained_passive_rev, live_rev) = make_hud_scroll_runtime();
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("initial retained scrollport must arm PoseOnly");

    rt.wheel_event(
        WheelEvent::new(0.0, -72.0)
            .at(100.0, 100.0)
            .precise(false)
            .notch(true),
    );
    assert!(rt.core().retained_present_animating());

    // 1. Stationary passive `El::shape_with_rev` HUD chart OUTSIDE the retained layer must NOT
    //    veto `PoseOnly` on Frame N+1.
    passive_rev.set(2);
    assert!(rt.core().has_dirty_versioned_shape());
    assert!(!rt.core().has_dirty_active_shape());
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Ok(()),
        "stationary passive HUD shape outside retained layer must still admit PoseOnly"
    );
    let _ = rt
        .present_step_pose_headless([240, 190])
        .expect("PoseOnly step must succeed across dirty outside passive HUD shape");

    // 2. Passive `El::shape_with_rev` INSIDE the scrolling retained layer MUST still exit
    //    `PoseOnly` so scrolling viewport content is never stale.
    retained_passive_rev.set(2);
    assert!(!rt.core().has_dirty_active_shape());
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Err(PoseRejectReason::UnrelatedDirtyOrCommit),
        "dirty passive shape inside armed retained scroll layer must exit PoseOnly"
    );
    let _ = rt.frame(1.0 / 60.0);
    assert!(!rt.core().has_dirty_versioned_shape());

    // 3. Re-arm and verify active `El::shape_with_live` STILL exits `PoseOnly` immediately (even
    //    when `live_wake` was already drained).
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("re-arm after retained passive flush must succeed");
    rt.wheel_event(
        WheelEvent::new(0.0, -48.0)
            .at(100.0, 100.0)
            .precise(false)
            .notch(true),
    );
    let _ = live_rev.bump();
    let _ = rt.core_mut().take_live_wake();
    assert!(!rt.core().live_pending());
    assert!(rt.core().has_dirty_active_shape());
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Err(PoseRejectReason::UnrelatedDirtyOrCommit),
        "active shape_with_live bump must exit PoseOnly immediately"
    );

    let _ = rt.frame(1.0 / 60.0);
    assert!(!rt.core().has_dirty_active_shape());
    assert!(!rt.core().has_dirty_versioned_shape());
}

#[test]
fn wheel_ease_landing_with_deferred_passive_hud_shape_schedules_trailing_full_flush() {
    let (mut rt, passive_rev, _retained_passive_rev, _live_rev) = make_hud_scroll_runtime();
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("initial arm must succeed");

    rt.wheel_event(
        WheelEvent::new(0.0, -36.0)
            .at(100.0, 100.0)
            .precise(false)
            .notch(true),
    );
    assert!(rt.core().retained_present_animating());

    // Bump ONLY the stationary passive HUD shape (zero active revisions!).
    passive_rev.set(2);
    assert!(rt.core().has_dirty_versioned_shape());
    assert!(!rt.core().has_dirty_active_shape());

    // Step every frame of the `WheelEase` glide through `PoseOnly` until landing.
    let mut pose_steps = 0usize;
    for _ in 0..90 {
        if !rt.core().retained_present_animating() {
            break;
        }
        assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
        let _ = rt
            .present_step_pose_headless([240, 190])
            .expect("every WheelEase frame including landing must run PoseOnly");
        pose_steps += 1;
    }
    assert!(pose_steps >= 2, "expected multi-frame WheelEase glide, got {pose_steps}");
    assert!(!rt.core().retained_present_animating());

    // Upon landing with deferred passive shapes, runtime MUST request one trailing full commit
    // WITHOUT forcing any active shape revision.
    assert!(rt.core().has_dirty_versioned_shape());
    assert!(!rt.core().has_dirty_active_shape());
    assert!(
        rt.core().needs_commit(),
        "WheelEase landing with deferred passive HUD shape must mark needs_commit for trailing flush"
    );
    assert!(
        !rt.core().rests(),
        "WheelEase landing with deferred passive HUD shape must not rest before trailing flush"
    );

    // The single trailing full frame flushes the deferred passive HUD shape and rests cleanly.
    let _ = rt.frame(1.0 / 60.0);
    assert!(
        !rt.core().has_dirty_versioned_shape(),
        "trailing full frame after WheelEase landing must flush deferred passive HUD shape"
    );
    assert!(!rt.core().needs_commit());
    assert!(rt.core().rests());
}

#[test]
fn transient_gate_rejection_rearms_caps_zero_yield_thrashing_and_handles_submit_failure() {
    let (mut rt, _passive_rev, _retained_passive_rev, live_rev) = make_hud_scroll_runtime();
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("initial arm must succeed");
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .mark_arm_attempted_for_current_rev();

    rt.wheel_event(
        WheelEvent::new(0.0, -96.0)
            .at(100.0, 100.0)
            .precise(false)
            .notch(true),
    );
    assert!(rt.core().retained_present_animating());

    // 1. First transient `UnrelatedDirtyOrCommit` rejection (before any PoseOnly frame) records
    //    `consecutive_zero_pose_arms == 1 < MAX_ZERO_YIELD_REARMS` and requests bounded re-arm.
    rt.update(|s, _| s.tick += 1);
    assert_eq!(rt.state.tick, 1);
    let preflight = rt.core().can_pose_only_frame();
    assert_eq!(preflight, Err(PoseRejectReason::UnrelatedDirtyOrCommit));
    let rej0 = rt
        .present_pose_telemetry()
        .rejection_count(PoseRejectReason::UnrelatedDirtyOrCommit);
    rt.core_mut()
        .record_pose_gate_rejection(false, false, preflight, false, false);
    assert_eq!(
        rt.present_pose_telemetry()
            .rejection_count(PoseRejectReason::UnrelatedDirtyOrCommit),
        rej0 + 1
    );
    {
        let bridge = rt.core().paint.present.as_deref().unwrap();
        assert!(matches!(bridge.pose_state(), PoseFastPathState::Full));
        assert_eq!(bridge.consecutive_zero_pose_arms(), 1);
        assert!(
            bridge.wants_lazy_pose_arm(),
            "first zero-yield transient reject must request bounded same_gesture_rearm"
        );
    }

    // Single `Full` frame advances the glide and preserves `wants_pending_pose_arm()` + streak.
    assert!(rt.frame(1.0 / 120.0));
    assert!(rt.core().wants_pending_pose_arm());
    assert_eq!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .consecutive_zero_pose_arms(),
        1
    );

    // 2. Re-arm (#2) then immediately hit a SECOND transient reject with 0 admitted PoseOnly
    //    frames: `consecutive_zero_pose_arms` hits `MAX_ZERO_YIELD_REARMS` (2) and MUST stop
    //    requesting `same_gesture_rearm` so persistent host blockers never thrash ArmAndDraw!
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("first same-gesture re-arm must succeed");
    rt.update(|s, _| s.tick += 1);
    assert_eq!(rt.state.tick, 2);
    let preflight2 = rt.core().can_pose_only_frame();
    assert_eq!(preflight2, Err(PoseRejectReason::UnrelatedDirtyOrCommit));
    rt.core_mut()
        .record_pose_gate_rejection(false, false, preflight2, false, false);
    {
        let bridge = rt.core().paint.present.as_deref().unwrap();
        assert!(matches!(bridge.pose_state(), PoseFastPathState::Full));
        assert_eq!(
            bridge.consecutive_zero_pose_arms(),
            PresentBridge::MAX_ZERO_YIELD_REARMS
        );
        assert!(
            !bridge.wants_lazy_pose_arm(),
            "2 consecutive zero-yield arm->reject cycles must suppress further same_gesture_rearm"
        );
    }

    // 3. A fresh gesture (`request_lazy_pose_arm`) or any successful `PoseOnly` frame resets
    //    `consecutive_zero_pose_arms` back to `0`.
    assert!(rt.frame(1.0 / 120.0));
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .request_lazy_pose_arm();
    assert_eq!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .consecutive_zero_pose_arms(),
        0
    );
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("fresh gesture arm must succeed");
    let _ = rt
        .present_step_pose_headless([240, 190])
        .expect("admitted PoseOnly frame must succeed");
    assert_eq!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .consecutive_zero_pose_arms(),
        0,
        "successful PoseOnly frame must keep consecutive_zero_pose_arms at 0"
    );

    // 4. Real post-submit failures (`SubmitFailed` / `AtlasOrBindingChanged`) respect the exact
    //    same bounded `MAX_ZERO_YIELD_REARMS` cap when routed through `request_same_gesture_rearm`.
    let _ = rt.frame(1.0 / 120.0);
    rt.wheel_event(
        WheelEvent::new(0.0, -72.0)
            .at(100.0, 100.0)
            .precise(false)
            .notch(true),
    );
    for expected_streak in 1..=PresentBridge::MAX_ZERO_YIELD_REARMS {
        let _ = rt
            .present_arm_pose_headless([240, 190])
            .expect("arm before simulated post-submit failure");
        let plan = rt
            .core_mut()
            .step_retained_pose_only([240, 190], 1, 1)
            .expect("step must latch PosePending before submit");
        let reason = if expected_streak == 1 {
            PoseRejectReason::SubmitFailed
        } else {
            PoseRejectReason::AtlasOrBindingChanged
        };
        let bridge = rt.core_mut().paint.present.as_deref_mut().unwrap();
        bridge.note_pose_submit_failed(plan.encoded_frame_id, reason);
        bridge.request_same_gesture_rearm();
        assert_eq!(bridge.consecutive_zero_pose_arms(), expected_streak);
        assert_eq!(
            bridge.wants_lazy_pose_arm(),
            expected_streak < PresentBridge::MAX_ZERO_YIELD_REARMS,
            "post-submit failure streak={expected_streak} must enforce MAX_ZERO_YIELD_REARMS cap"
        );
        if expected_streak < PresentBridge::MAX_ZERO_YIELD_REARMS {
            let _ = rt.frame(1.0 / 120.0);
        }
    }

    // 5. Continuous per-frame active-shape blocker disarms cleanly without requesting re-arm.
    let _ = rt.frame(1.0 / 120.0);
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .request_lazy_pose_arm();
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("arm before continuous blocker check");
    rt.wheel_event(
        WheelEvent::new(0.0, -72.0)
            .at(100.0, 100.0)
            .precise(false)
            .notch(true),
    );
    let _ = live_rev.bump();
    let _ = rt.core_mut().take_live_wake();
    let blocker_preflight = rt.core().can_pose_only_frame();
    assert_eq!(
        blocker_preflight,
        Err(PoseRejectReason::UnrelatedDirtyOrCommit)
    );
    rt.core_mut()
        .record_pose_gate_rejection(false, false, blocker_preflight, false, false);
    {
        let bridge = rt.core().paint.present.as_deref().unwrap();
        assert!(matches!(bridge.pose_state(), PoseFastPathState::Full));
        assert!(!bridge.wants_lazy_pose_arm());
    }
}

#[test]
fn classify_pose_gate_rejection_explicit_state_table() {
    // Transient non-structural rejects while armed during an active gesture disarm + re-arm.
    for reason in [
        PoseRejectReason::UnrelatedDirtyOrCommit,
        PoseRejectReason::PostCompositeOverlay,
        PoseRejectReason::CompositorOrEffectPass,
        PoseRejectReason::AtlasOrBindingChanged,
    ] {
        assert_eq!(
            classify_pose_gate_rejection(PoseGateRejectInput {
                reason,
                was_armed: true,
                active_wheel_gesture: true,
                continuous_blocker: false,
            }),
            PoseGateRejectAction::DisarmAndRearm,
            "{reason:?} during armed active wheel gesture without continuous blocker must DisarmAndRearm"
        );
        assert_eq!(
            classify_pose_gate_rejection(PoseGateRejectInput {
                reason,
                was_armed: true,
                active_wheel_gesture: true,
                continuous_blocker: true,
            }),
            PoseGateRejectAction::Disarm,
            "{reason:?} with continuous blocker during armed wheel gesture must Disarm (never RecordOnly)"
        );
        assert_eq!(
            classify_pose_gate_rejection(PoseGateRejectInput {
                reason,
                was_armed: false,
                active_wheel_gesture: true,
                continuous_blocker: false,
            }),
            PoseGateRejectAction::RecordOnly { rearm: false },
            "already-unarmed {reason:?} must never refresh bounded re-arm budget"
        );
    }

    // Structural rejects always disarm without requesting same-gesture re-arm.
    for reason in [
        PoseRejectReason::UnsupportedSubtree,
        PoseRejectReason::DragOrResizeActive,
        PoseRejectReason::ScrollChainHandoff,
    ] {
        assert_eq!(
            classify_pose_gate_rejection(PoseGateRejectInput {
                reason,
                was_armed: true,
                active_wheel_gesture: true,
                continuous_blocker: false,
            }),
            PoseGateRejectAction::Disarm,
            "structural {reason:?} must Disarm without re-arm"
        );
    }

    // Painted-coverage boundary always requests re-arm (disarming if armed).
    assert_eq!(
        classify_pose_gate_rejection(PoseGateRejectInput {
            reason: PoseRejectReason::OutsidePaintedCoverage,
            was_armed: true,
            active_wheel_gesture: true,
            continuous_blocker: false,
        }),
        PoseGateRejectAction::DisarmAndRearm
    );
    assert_eq!(
        classify_pose_gate_rejection(PoseGateRejectInput {
            reason: PoseRejectReason::OutsidePaintedCoverage,
            was_armed: false,
            active_wheel_gesture: true,
            continuous_blocker: false,
        }),
        PoseGateRejectAction::RecordOnly { rearm: true }
    );
}

fn rewind_node_y(clip: &crate::rewind::Clip, name: &str) -> f32 {
    let last = clip.len().checked_sub(1).expect("rewind clip must have frames");
    clip.frame(last)
        .into_iter()
        .find(|(id, _)| clip.name(*id) == name)
        .unwrap_or_else(|| panic!("missing {name:?} in rewind clip"))
        .1
        .rect[1]
}

fn viewport_node_id(rt: &Runtime<HudScrollState>) -> rune_motion::NodeId {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("scroll-list"))
        .expect("missing scroll-list node")
        .id
}

fn swipe_y_at_vel(
    rt: &mut Runtime<HudScrollState>,
    id: u64,
    x: f32,
    y0: f32,
    vel_y: f32,
    duration_s: f64,
    t0: f64,
) {
    let steps = ((duration_s / 0.01).round() as usize).max(4);
    let total_dy = vel_y * duration_s as f32;
    rt.touch(id, crate::runtime::TouchPhase::Started, x, y0, t0);
    for i in 1..=steps {
        let frac = i as f64 / steps as f64;
        rt.touch(
            id,
            crate::runtime::TouchPhase::Moved,
            x,
            y0 + total_dy * frac as f32,
            t0 + duration_s * frac,
        );
    }
    rt.touch(
        id,
        crate::runtime::TouchPhase::Ended,
        x,
        y0 + total_dy,
        t0 + duration_s + 0.005,
    );
}

#[test]
fn wheel_ease_and_burst_with_active_rewind_run_pose_only_mark_needs_sync_and_resync_on_settle() {
    let (mut rt, _passive_rev, _retained_passive_rev, _live_rev) = make_hud_scroll_runtime();
    let rewind = crate::rewind::Rewind::new();
    rt.update(|_, tx| tx.record_rewind(Some(&rewind)));
    let _ = rt.frame(1.0 / 120.0);
    assert!(
        rt.core()
            .motion
            .rewind_can_record_unchanged(rt.core().viewport),
        "initial full frame must leave active Rewind in Synced state"
    );
    let vp_id = viewport_node_id(&rt);
    let initial_row_y = rewind_node_y(&rewind.snapshot_clip(), "row-4");

    // 1. Notched WheelEase with active Rewind attached runs wholly on PoseOnly with 0
    //    UnrelatedDirtyOrCommit rejections, marks Rewind NeedsSync mid-burst, and schedules one
    //    trailing non-view() build() resync upon landing.
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("retained scrollport with active Rewind must arm PoseOnly");
    let pose0 = rt.present_pose_telemetry().pose_only_frames;
    let rej0 = rt
        .present_pose_telemetry()
        .rejection_count(PoseRejectReason::UnrelatedDirtyOrCommit);

    rt.wheel_event(
        WheelEvent::new(0.0, -36.0)
            .at(100.0, 100.0)
            .precise(false)
            .notch(true),
    );
    assert!(rt.core().retained_present_animating());

    let mut pose_steps = 0usize;
    for _ in 0..90 {
        if !rt.core().retained_present_animating() {
            break;
        }
        assert_eq!(
            rt.core().can_pose_only_frame(),
            Ok(()),
            "WheelEase with active Rewind must admit PoseOnly"
        );
        let _ = rt
            .present_step_pose_headless([240, 190])
            .expect("WheelEase PoseOnly step with active Rewind must succeed");
        pose_steps += 1;
        assert!(
            !rt.core()
                .motion
                .rewind_can_record_unchanged(rt.core().viewport),
            "PoseOnly frame must mark Rewind NeedsSync so stale pre-scroll rects are never recorded unchanged"
        );
    }
    assert!(pose_steps >= 2, "expected multi-frame WheelEase glide, got {pose_steps}");
    let tel = rt.present_pose_telemetry();
    assert_eq!(tel.pose_only_frames - pose0, pose_steps as u64);
    assert_eq!(
        tel.rejection_count(PoseRejectReason::UnrelatedDirtyOrCommit),
        rej0,
        "active Rewind must never trigger UnrelatedDirtyOrCommit during WheelEase"
    );

    let views_before_resync = rt.present_view_commits();
    assert!(
        !rt.core().needs_commit(),
        "settled WheelEase Rewind resync must not force a view() commit"
    );
    assert!(
        !rt.core().rests(),
        "settled WheelEase with unsynced Rewind must schedule a trailing build() resync wake"
    );
    let settled_scroll_y = rt.core().scroll.scrolls[&vp_id].offset as f32;
    assert!(settled_scroll_y > 10.0);

    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.present_view_commits(),
        views_before_resync,
        "trailing Rewind resync must paint settled rects without rebuilding view()"
    );
    assert!(
        rt.core()
            .motion
            .rewind_can_record_unchanged(rt.core().viewport),
        "trailing build() must resync Rewind back to Synced"
    );
    assert!(rt.core().rests(), "runtime must rest cleanly after Rewind resync");
    let settled_row_y = rewind_node_y(&rewind.snapshot_clip(), "row-4");
    assert!(
        (settled_row_y - (initial_row_y - settled_scroll_y)).abs() <= 0.5,
        "Rewind must capture settled WheelEase rect (initial={initial_row_y}, scroll={settled_scroll_y}, recorded={settled_row_y})"
    );

    // 2. Direct precise wheel burst ended via `wheel_ended` (`finish_retained_pose_wheel_burst`)
    //    likewise marks NeedsSync mid-burst and schedules one trailing non-view() build() resync.
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("re-arm after WheelEase resync must succeed");
    rt.wheel_event(
        WheelEvent::new(0.0, -20.0)
            .at(100.0, 100.0)
            .phase(crate::GesturePhase::Began)
            .precise(true),
    );
    let _ = rt
        .present_step_pose_headless([240, 190])
        .expect("direct precise wheel with active Rewind must step PoseOnly");
    assert!(
        !rt.core()
            .motion
            .rewind_can_record_unchanged(rt.core().viewport)
    );
    rt.wheel_ended();
    let views_before_burst_resync = rt.present_view_commits();
    assert!(!rt.core().needs_commit());
    assert!(
        !rt.core().rests(),
        "finish_retained_pose_wheel_burst with unsynced Rewind must schedule a trailing resync wake"
    );
    let burst_scroll_y = rt.core().scroll.scrolls[&vp_id].offset as f32;
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.present_view_commits(), views_before_burst_resync);
    assert!(
        rt.core()
            .motion
            .rewind_can_record_unchanged(rt.core().viewport)
    );
    let burst_row_y = rewind_node_y(&rewind.snapshot_clip(), "row-4");
    assert!(
        (burst_row_y - (initial_row_y - burst_scroll_y)).abs() <= 0.5,
        "Rewind must capture settled burst rect (initial={initial_row_y}, scroll={burst_scroll_y}, recorded={burst_row_y})"
    );
    rt.present_shutdown();
}

#[test]
fn touch_coast_with_active_rewind_steps_pose_only_marks_needs_sync_and_resyncs_on_settle() {
    const FRAME: f64 = 1.0 / 60.0;
    let (mut rt, _passive_rev, _retained_passive_rev, _live_rev) = make_hud_scroll_runtime();
    let rewind = crate::rewind::Rewind::new();
    rt.update(|_, tx| tx.record_rewind(Some(&rewind)));
    let _ = rt.frame(1.0 / 120.0);
    assert!(
        rt.core()
            .motion
            .rewind_can_record_unchanged(rt.core().viewport)
    );
    let vp_id = viewport_node_id(&rt);

    let t0 = rt.core().clock;
    swipe_y_at_vel(&mut rt, 1, 100.0, 140.0, -2000.0, 0.04, t0);
    assert!(rt.frame(FRAME), "post-lift frame must enter TouchScroll::Coasting");
    assert!(
        rt.core()
            .motion
            .rewind_can_record_unchanged(rt.core().viewport)
    );
    let before_pose_offset = rt.core().scroll.scrolls[&vp_id].offset as f32;
    let before_pose_row_y = rewind_node_y(&rewind.snapshot_clip(), "row-4");

    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("retained touch-coast viewport with active Rewind must arm PoseOnly");
    {
        let st = rt.core_mut().scroll.scrolls.get_mut(&vp_id).unwrap();
        st.mode = st.mode.to_momentum(180.0);
    }

    let pose0 = rt.present_pose_telemetry().pose_only_frames;
    let rej0 = rt
        .present_pose_telemetry()
        .rejection_count(PoseRejectReason::UnrelatedDirtyOrCommit);

    for step in 0..3 {
        assert_eq!(
            rt.core().can_pose_only_frame_with_touch_coast(),
            Ok(()),
            "TouchCoast frame {step} with active Rewind must admit PoseOnly"
        );
        let plan = rt
            .core_mut()
            .step_retained_pose_only_with_coast(FRAME, [240, 190], 1, 1)
            .expect("TouchCoast PoseOnly step with active Rewind must succeed");
        rt.core_mut()
            .paint
            .present
            .as_deref_mut()
            .unwrap()
            .note_pose_submit_succeeded(plan.encoded_frame_id);
        assert!(
            !rt.core()
                .motion
                .rewind_can_record_unchanged(rt.core().viewport),
            "TouchCoast PoseOnly frame {step} must mark Rewind NeedsSync"
        );
    }

    // Approach settle threshold: one more PoseOnly frame above 10 pt/s, then settle via Full.
    {
        let st = rt.core_mut().scroll.scrolls.get_mut(&vp_id).unwrap();
        st.mode = st.mode.to_momentum(10.5);
    }
    let plan = rt
        .core_mut()
        .step_retained_pose_only_with_coast(FRAME, [240, 190], 1, 1)
        .expect("TouchCoast above settle threshold must step PoseOnly");
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .note_pose_submit_succeeded(plan.encoded_frame_id);

    let tel = rt.present_pose_telemetry();
    assert_eq!(tel.pose_only_frames - pose0, 4);
    assert_eq!(
        tel.rejection_count(PoseRejectReason::UnrelatedDirtyOrCommit),
        rej0,
        "active Rewind must not trigger UnrelatedDirtyOrCommit during TouchCoast PoseOnly"
    );

    assert_eq!(
        rt.core_mut()
            .step_retained_pose_only_with_coast(FRAME, [240, 190], 1, 1),
        Err(PoseRejectReason::UnrelatedDirtyOrCommit),
        "settling coast tick must hand off cleanly to Full"
    );
    assert!(
        !rt.frame(FRAME),
        "Full fallback on settling coast frame must halt coast and resync Rewind"
    );
    assert!(
        rt.core()
            .motion
            .rewind_can_record_unchanged(rt.core().viewport),
        "settling Full frame must resync Rewind back to Synced"
    );
    let settled_offset = rt.core().scroll.scrolls[&vp_id].offset as f32;
    let delta_scroll = settled_offset - before_pose_offset;
    assert!(delta_scroll > 5.0, "expected coast movement > 5 pt, got {delta_scroll}");
    let settled_row_y = rewind_node_y(&rewind.snapshot_clip(), "row-4");
    assert!(
        (settled_row_y - (before_pose_row_y - delta_scroll)).abs() <= 0.5,
        "Rewind must capture settled TouchCoast rect (before={before_pose_row_y}, delta={delta_scroll}, recorded={settled_row_y})"
    );
    rt.present_shutdown();
}

#[test]
fn continuous_pose_blocker_gates_all_lazy_pose_arm_sites_and_arm_and_draw_predicate() {
    let (mut rt, _passive_rev, _retained_passive_rev, live_rev) = make_hud_scroll_runtime();
    let vp_id = viewport_node_id(&rt);
    assert!(!rt.core().has_continuous_pose_blocker());

    // Activate a continuous blocker: dirty active `El::shape_with_live`.
    let _ = live_rev.bump();
    let _ = rt.core_mut().take_live_wake();
    assert!(rt.core().has_continuous_pose_blocker());

    // 1. Notched wheel on unarmed active retained layer (`wheel_pose.rs`) must NOT request arming.
    rt.wheel_event(
        WheelEvent::new(0.0, -36.0)
            .at(100.0, 100.0)
            .precise(false)
            .notch(true),
    );
    assert!(
        !rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "notched wheel under continuous blocker must not request lazy_pose_arm"
    );

    // 2. Direct precise wheel on unarmed active retained layer (`pose.rs`) must NOT request arming.
    rt.wheel_event(
        WheelEvent::new(0.0, -16.0)
            .at(100.0, 100.0)
            .phase(crate::GesturePhase::Began)
            .precise(true),
    );
    assert!(
        !rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "direct wheel under continuous blocker must not request lazy_pose_arm"
    );

    // 3. Touch-coast lazy arm request (`touch_pose.rs`) must NOT request arming.
    rt.core_mut().request_lazy_pose_arm_for_touch_coast(vp_id);
    assert!(
        !rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "touch coast under continuous blocker must not request lazy_pose_arm"
    );

    // 4. Passthrough wheel (`wheel_pose.rs`) must NOT request arming.
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .contents
        .clear();
    rt.wheel_event(
        WheelEvent::new(0.0, -24.0)
            .at(100.0, 100.0)
            .precise(false)
            .notch(true),
    );
    assert!(
        !rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "passthrough wheel under continuous blocker must not request lazy_pose_arm"
    );

    // 5. Web host `ArmAndDraw` gate rejects staging whenever `has_continuous_pose_blocker` is true.
    let clean_gate = crate::platform::web_math::present::WebPoseArmGate {
        has_active_retained: true,
        surface_size: (240, 190),
        ..crate::platform::web_math::present::WebPoseArmGate::default()
    };
    assert!(crate::platform::web_math::present::can_attempt_web_pose_arm(
        clean_gate
    ));
    assert!(!crate::platform::web_math::present::can_attempt_web_pose_arm(
        crate::platform::web_math::present::WebPoseArmGate {
            has_continuous_pose_blocker: rt.core().has_continuous_pose_blocker(),
            ..clean_gate
        }
    ));

    // 6. Clearing the blocker restores lazy arming cleanly on the next wheel gesture.
    for _ in 0..90 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(!rt.core().has_continuous_pose_blocker());
    rt.wheel_event(
        WheelEvent::new(0.0, -16.0)
            .at(100.0, 100.0)
            .phase(crate::GesturePhase::Began)
            .precise(true),
    );
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "clearing the continuous blocker must allow subsequent wheel gestures to request lazy_pose_arm"
    );
    rt.present_shutdown();
}
