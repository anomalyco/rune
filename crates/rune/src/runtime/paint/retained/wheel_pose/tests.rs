//! Regression tests keeping GPU pose-only retained scrolling armed across stationary passive HUD
//! shape updates (`El::shape_with_rev`) and transient frame-gate / post-submit rejections while:
//! - still exiting immediately on active live shapes (`El::shape_with_live`) and passive shapes
//!   inside the armed retained scroll subtree,
//! - guaranteeing one trailing full flush when a `PoseOnly` `WheelEase` lands with deferred
//!   passive HUD shapes, and
//! - capping consecutive zero-yield arm-then-reject cycles (`MAX_ZERO_YIELD_REARMS == 2`) so
//!   persistent blockers never thrash `ArmAndDraw -> Disarm`.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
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

fn rewind_synced(rt: &Runtime<HudScrollState>) -> bool {
    rt.core()
        .motion
        .rewind_can_record_unchanged(rt.core().viewport)
}

fn wants_lazy_arm(rt: &Runtime<HudScrollState>) -> bool {
    rt.core()
        .paint
        .present
        .as_deref()
        .unwrap()
        .wants_lazy_pose_arm()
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
    assert!(rewind_synced(&rt), "initial full frame must leave Rewind Synced");
    let vp_id = viewport_node_id(&rt);
    let initial_row_y = rewind_node_y(&rewind.snapshot_clip(), "row-4");

    // 1. Notched WheelEase with active Rewind runs wholly on PoseOnly (0 UnrelatedDirtyOrCommit),
    //    marks Rewind NeedsSync mid-burst, and schedules immediate resync on landing even when a
    //    distant unrelated `loop_wake` is armed.
    let _ = rt.present_arm_pose_headless([240, 190]).expect("arm with Rewind must succeed");
    let distant_land = rt.core().now_clock() + 5.0;
    rt.core_mut().motion.arm_loop_wake(distant_land, distant_land);
    let pose0 = rt.present_pose_telemetry().pose_only_frames;
    let rej0 = rt.present_pose_telemetry().rejection_count(PoseRejectReason::UnrelatedDirtyOrCommit);

    rt.wheel_event(WheelEvent::new(0.0, -36.0).at(100.0, 100.0).precise(false).notch(true));
    assert!(rt.core().retained_present_animating());

    let mut pose_steps = 0usize;
    for _ in 0..90 {
        if !rt.core().retained_present_animating() {
            break;
        }
        assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
        let _ = rt.present_step_pose_headless([240, 190]).expect("WheelEase PoseOnly must succeed");
        pose_steps += 1;
        assert!(!rewind_synced(&rt), "PoseOnly must mark Rewind NeedsSync mid-burst");
    }
    assert!(pose_steps >= 2, "expected multi-frame WheelEase glide, got {pose_steps}");
    let tel = rt.present_pose_telemetry();
    assert_eq!(tel.pose_only_frames - pose0, pose_steps as u64);
    assert_eq!(tel.rejection_count(PoseRejectReason::UnrelatedDirtyOrCommit), rej0);

    let views_before = rt.present_view_commits();
    assert!(!rt.core().needs_commit());
    assert!(rt.core().wake_deadline().is_some_and(|d| d <= rt.core().now_clock() + 1e-6));
    let settled_scroll_y = rt.core().scroll.scrolls[&vp_id].offset as f32;
    assert!(settled_scroll_y > 10.0);

    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.present_view_commits(), views_before, "resync must skip view()");
    assert!(rewind_synced(&rt), "trailing build() must resync Rewind to Synced");
    assert!(rt.core().rests());
    let settled_row_y = rewind_node_y(&rewind.snapshot_clip(), "row-4");
    assert!((settled_row_y - (initial_row_y - settled_scroll_y)).abs() <= 0.5);

    // 2. Phased direct wheel burst ended via `wheel_ended()` resyncs immediately without `view()`.
    let _ = rt.present_arm_pose_headless([240, 190]).expect("re-arm must succeed");
    rt.wheel_event(
        WheelEvent::new(0.0, -20.0)
            .at(100.0, 100.0)
            .phase(crate::GesturePhase::Began)
            .precise(true),
    );
    let _ = rt.present_step_pose_headless([240, 190]).expect("direct wheel PoseOnly must succeed");
    assert!(!rewind_synced(&rt));
    rt.wheel_ended();
    let views_burst = rt.present_view_commits();
    assert!(!rt.core().needs_commit() && !rt.core().rests());
    let burst_scroll_y = rt.core().scroll.scrolls[&vp_id].offset as f32;
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.present_view_commits(), views_burst);
    assert!(rewind_synced(&rt));
    let burst_row_y = rewind_node_y(&rewind.snapshot_clip(), "row-4");
    assert!((burst_row_y - (initial_row_y - burst_scroll_y)).abs() <= 0.5);

    // 3. Unphased direct wheel burst (no `wheel_ended()`) arms a sliding trailing settle wake
    //    earlier than any distant `loop_wake` and resyncs Rewind once the settle window elapses.
    let _ = rt.present_arm_pose_headless([240, 190]).expect("re-arm before unphased wheel");
    let distant_wake = rt.core().now_clock() + 5.0;
    rt.core_mut().motion.arm_loop_wake(distant_wake, distant_wake);
    for _ in 0..2 {
        rt.wheel_event(WheelEvent::new(0.0, -12.0).at(100.0, 100.0).precise(true));
        let _ = rt.present_step_pose_headless([240, 190]).expect("unphased wheel PoseOnly");
    }
    assert!(!rewind_synced(&rt));
    let settle_wake = rt.core().wake_deadline().expect("unphased wheel must arm settle wake");
    assert!(settle_wake > rt.core().now_clock() && settle_wake < distant_wake);
    let views_unphased = rt.present_view_commits();
    let unphased_scroll_y = rt.core().scroll.scrolls[&vp_id].offset as f32;
    let _ = rt.frame(super::DIRECT_WHEEL_REWIND_SETTLE + 0.01);
    assert_eq!(rt.present_view_commits(), views_unphased);
    assert!(rewind_synced(&rt), "elapsed settle wake must resync Rewind to Synced");
    assert!(rt.core().rests());
    let unphased_row_y = rewind_node_y(&rewind.snapshot_clip(), "row-4");
    assert!((unphased_row_y - (initial_row_y - unphased_scroll_y)).abs() <= 0.5);
    rt.present_shutdown();
}

#[test]
fn touch_coast_with_active_rewind_steps_pose_only_marks_needs_sync_and_resyncs_on_settle() {
    const FRAME: f64 = 1.0 / 60.0;
    let (mut rt, _passive_rev, _retained_passive_rev, _live_rev) = make_hud_scroll_runtime();
    let rewind = crate::rewind::Rewind::new();
    rt.update(|_, tx| tx.record_rewind(Some(&rewind)));
    let _ = rt.frame(1.0 / 120.0);
    assert!(rewind_synced(&rt));
    let vp_id = viewport_node_id(&rt);

    let t0 = rt.core().clock;
    swipe_y_at_vel(&mut rt, 1, 100.0, 140.0, -2000.0, 0.04, t0);
    assert!(rt.frame(FRAME), "post-lift frame must enter TouchScroll::Coasting");
    assert!(rewind_synced(&rt));
    let before_pose_offset = rt.core().scroll.scrolls[&vp_id].offset as f32;
    let before_pose_row_y = rewind_node_y(&rewind.snapshot_clip(), "row-4");

    let _ = rt.present_arm_pose_headless([240, 190]).expect("touch coast arm with Rewind");
    let st = rt.core_mut().scroll.scrolls.get_mut(&vp_id).unwrap();
    st.mode = st.mode.to_momentum(180.0);

    let pose0 = rt.present_pose_telemetry().pose_only_frames;
    let rej0 = rt.present_pose_telemetry().rejection_count(PoseRejectReason::UnrelatedDirtyOrCommit);

    for step in 0..3 {
        assert_eq!(rt.core().can_pose_only_frame_with_touch_coast(), Ok(()));
        let plan = rt
            .core_mut()
            .step_retained_pose_only_with_coast(FRAME, [240, 190], 1, 1)
            .expect("TouchCoast PoseOnly with active Rewind must succeed");
        rt.core_mut()
            .paint
            .present
            .as_deref_mut()
            .unwrap()
            .note_pose_submit_succeeded(plan.encoded_frame_id);
        assert!(!rewind_synced(&rt), "TouchCoast PoseOnly frame {step} must mark Rewind NeedsSync");
    }

    let st = rt.core_mut().scroll.scrolls.get_mut(&vp_id).unwrap();
    st.mode = st.mode.to_momentum(10.5);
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
    assert_eq!(tel.rejection_count(PoseRejectReason::UnrelatedDirtyOrCommit), rej0);

    assert_eq!(
        rt.core_mut().step_retained_pose_only_with_coast(FRAME, [240, 190], 1, 1),
        Err(PoseRejectReason::UnrelatedDirtyOrCommit),
    );
    assert!(!rt.frame(FRAME), "Full fallback on settling coast must halt coast and resync Rewind");
    assert!(rewind_synced(&rt), "settling Full frame must resync Rewind back to Synced");
    let delta_scroll = rt.core().scroll.scrolls[&vp_id].offset as f32 - before_pose_offset;
    assert!(delta_scroll > 5.0, "expected coast movement > 5 pt, got {delta_scroll}");
    let settled_row_y = rewind_node_y(&rewind.snapshot_clip(), "row-4");
    assert!((settled_row_y - (before_pose_row_y - delta_scroll)).abs() <= 0.5);
    rt.present_shutdown();
}

#[test]
fn continuous_pose_blocker_gates_all_lazy_pose_arm_sites_and_arm_and_draw_predicate() {
    let (mut rt, _passive_rev, _retained_passive_rev, live_rev) = make_hud_scroll_runtime();
    let vp_id = viewport_node_id(&rt);
    assert!(!rt.core().has_continuous_pose_blocker());

    let _ = live_rev.bump();
    let _ = rt.core_mut().take_live_wake();
    assert!(rt.core().has_continuous_pose_blocker());

    // 1. Notched wheel on unarmed active retained layer (`wheel_pose.rs`).
    rt.wheel_event(WheelEvent::new(0.0, -36.0).at(100.0, 100.0).precise(false).notch(true));
    assert!(!wants_lazy_arm(&rt));

    // 2. Direct precise wheel on unarmed active retained layer (`pose.rs`).
    rt.wheel_event(
        WheelEvent::new(0.0, -16.0)
            .at(100.0, 100.0)
            .phase(crate::GesturePhase::Began)
            .precise(true),
    );
    assert!(!wants_lazy_arm(&rt));

    // 3. Touch-coast lazy arm request (`touch_pose.rs`).
    rt.core_mut().request_lazy_pose_arm_for_touch_coast(vp_id);
    assert!(!wants_lazy_arm(&rt));

    // 4. Passthrough wheel (`wheel_pose.rs`).
    rt.core_mut().paint.present.as_deref_mut().unwrap().contents.clear();
    rt.wheel_event(WheelEvent::new(0.0, -24.0).at(100.0, 100.0).precise(false).notch(true));
    assert!(!wants_lazy_arm(&rt));

    // 5. Web host `ArmAndDraw` gate rejects staging when `has_continuous_pose_blocker` is true.
    let clean_gate = crate::platform::web_math::present::WebPoseArmGate {
        has_active_retained: true,
        surface_size: (240, 190),
        ..crate::platform::web_math::present::WebPoseArmGate::default()
    };
    assert!(crate::platform::web_math::present::can_attempt_web_pose_arm(clean_gate));
    assert!(!crate::platform::web_math::present::can_attempt_web_pose_arm(
        crate::platform::web_math::present::WebPoseArmGate {
            has_continuous_pose_blocker: rt.core().has_continuous_pose_blocker(),
            ..clean_gate
        }
    ));

    // 6. Clearing the blocker restores lazy arming, and re-introducing a blocker suppresses
    //    `wants_pending_pose_arm()` so unchanged-frame host skips stay intact.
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
    assert!(wants_lazy_arm(&rt));
    assert!(rt.core().wants_pending_pose_arm());
    let _ = live_rev.bump();
    let _ = rt.core_mut().take_live_wake();
    assert!(!rt.core().wants_pending_pose_arm());
    rt.present_shutdown();
}

#[test]
fn paced_loop_transient_tracks_and_disjoint_chrome_allow_pose_only_and_preserve_yield() {
    use crate::render::{DropShadowEntry, LayerDropShadowDraw, LayerMaskDraw};
    use crate::runtime::AnimSource;

    let (mut rt, _, _, _) = make_hud_scroll_runtime();
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("initial retained scrollport must arm PoseOnly");

    // 1. Paced 30 Hz `AnimSource::LOOP` between `loop_wake` ticks does NOT block lazy arming or
    //    `PoseOnly` (including during active `WheelEase` glides).
    let next_tick = rt.core().clock + 1.0 / 30.0;
    rt.core_mut().ambient = Some(1.0 / 30.0);
    rt.core_mut().motion.arm_loop_wake(next_tick, next_tick);
    rt.core_mut().motion.add_anim_sources(AnimSource::LOOP);
    rt.core_mut().animating = true;
    assert!(
        !rt.core().has_continuous_pose_blocker(),
        "paced 30 Hz AnimSource::LOOP must not act as a continuous pose blocker"
    );
    rt.wheel_event(
        WheelEvent::new(0.0, -72.0)
            .at(100.0, 100.0)
            .precise(false)
            .notch(true),
    );
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Ok(()),
        "paced 30 Hz AnimSource::LOOP between loop_wake ticks must admit PoseOnly"
    );

    // 2. Transient `AnimSource::TRACKS` does NOT permanently kill lazy arming, while still gating
    //    that individual frame back to `Full`.
    rt.core_mut().motion.add_anim_sources(AnimSource::TRACKS);
    assert!(
        !rt.core().has_continuous_pose_blocker(),
        "transient AnimSource::TRACKS must not block lazy pose arming"
    );
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Err(PoseRejectReason::UnrelatedDirtyOrCommit),
        "transient AnimSource::TRACKS must still fail closed on that frame"
    );
    let cleared = rt.core().motion.anim_sources() & !AnimSource::TRACKS;
    rt.core_mut().motion.set_anim_sources(cleared);

    // 3. Stationary chrome `LayerMaskDraw` & `LayerDropShadowDraw` strictly disjoint from the
    //    scrollport scissor (`[10, 22, 210, 182]`) coexist with `PoseOnly`; overlapping masks fail closed.
    let disjoint_mask = LayerMaskDraw::new(0, [0.0, 0.0, 240.0, 18.0], 0.0, &[(0.0, 0.0), (1.0, 1.0)]);
    let disjoint_shadow = LayerDropShadowDraw::new(
        0,
        [0.0, 0.0, 240.0, 12.0],
        &[DropShadowEntry {
            offset_px: [0.0, 0.0],
            sigma_px: 1.0,
            color: [0.0, 0.0, 0.0, 0.5],
        }],
    )
    .expect("drop shadow");
    rt.core_mut().paint.layer_masks.push(disjoint_mask);
    rt.core_mut().paint.layer_drop_shadows.push(disjoint_shadow);
    assert!(!rt.core().has_continuous_pose_blocker());
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));

    let overlap_mask = LayerMaskDraw::new(0, [0.0, 30.0, 80.0, 40.0], 0.0, &[(0.0, 0.0), (1.0, 1.0)]);
    rt.core_mut().paint.layer_masks.push(overlap_mask);
    assert!(rt.core().has_continuous_pose_blocker());
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Err(PoseRejectReason::CompositorOrEffectPass)
    );
    rt.core_mut().paint.layer_masks.clear();
    rt.core_mut().paint.layer_drop_shadows.clear();

    // 3b. Active `bridge.is_animating()` must NOT mask incompatible `AnimSource::TRACKS`.
    {
        let now_s = rt.core().clock;
        let bridge = rt.core_mut().paint.present.as_deref_mut().unwrap();
        let lid = bridge.armed_pose_layer().unwrap().layer_id;
        let _ = bridge.send_property(
            crate::present::PropertyUpdate::ScrollImpulse {
                id: lid,
                velocity: rune_motion::Vec2::new(0.0, 200.0),
                decay: None,
            },
            now_s,
        );
        assert!(bridge.is_animating());
    }
    rt.core_mut().motion.add_anim_sources(AnimSource::TRACKS);
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Err(PoseRejectReason::UnrelatedDirtyOrCommit),
        "bridge.is_animating() must never bypass incompatible AnimSource::TRACKS"
    );
    let cleared_tracks = rt.core().motion.anim_sources() & !AnimSource::TRACKS;
    rt.core_mut().motion.set_anim_sources(cleared_tracks);

    // 4. First zero-yield due 30 Hz `loop_wake` gets a single bounded grace exemption (0 streak),
    //    while repeated zero-yield due wakes without any admitted `PoseOnly` frame trip
    //    `MAX_ZERO_YIELD_REARMS` and stop re-arming.
    rt.core_mut().clock = next_tick + 0.001;
    for expected in [0u8, 1u8, PresentBridge::MAX_ZERO_YIELD_REARMS] {
        let due_preflight = rt.core().can_pose_only_frame();
        assert_eq!(due_preflight, Err(PoseRejectReason::UnrelatedDirtyOrCommit));
        rt.core_mut()
            .record_pose_gate_rejection(false, false, due_preflight, false, false);
        let bridge = rt.core().paint.present.as_deref().unwrap();
        assert_eq!(bridge.consecutive_zero_pose_arms(), expected);
        let should_rearm = expected < PresentBridge::MAX_ZERO_YIELD_REARMS;
        assert_eq!(bridge.wants_lazy_pose_arm(), should_rearm);
        if should_rearm {
            let _ = rt
                .present_arm_pose_headless([240, 190])
                .expect("re-arm before next zero-yield due wake");
        }
    }
    rt.present_shutdown();
}
