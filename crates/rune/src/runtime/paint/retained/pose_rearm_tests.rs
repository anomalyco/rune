//! Regression tests keeping GPU pose-only retained scrolling armed across passive HUD shape
//! updates (`El::shape_with_rev`) and transient non-structural frame-gate rejections while
//! still exiting immediately on active live shapes (`El::shape_with_live`) and avoiding
//! `ArmAndDraw -> Disarm` thrashing under continuous per-frame blockers.

use std::cell::Cell;
use std::rc::Rc;

use super::{PoseGateRejectAction, PoseGateRejectInput, classify_pose_gate_rejection};
use crate::present::{
    PopulatedRange, PoseFastPathState, PoseRejectReason, RetainedLayerId, RetainedLayerSpec,
    ScrollConfig,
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
    live_rev: LiveRev,
    tick: u32,
}

fn hud_scroll_view(s: &HudScrollState, _: &mut Cx<HudScrollState>) -> El {
    let p_rev = Rc::clone(&s.passive_rev);
    let p_rev_draw = Rc::clone(&s.passive_rev);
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
                .children(rows)
                .retained_layer(spec),
        )
}

fn make_hud_scroll_runtime() -> (Runtime<HudScrollState>, Rc<Cell<u64>>, LiveRev) {
    let passive_rev = Rc::new(Cell::new(1));
    let live_rev = LiveRev::new();
    let mut rt = Runtime::new(
        HudScrollState {
            passive_rev: Rc::clone(&passive_rev),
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
    (rt, passive_rev, live_rev)
}

#[test]
fn passive_hud_shape_rev_admits_pose_only_while_active_live_shape_exits_pose() {
    let (mut rt, passive_rev, live_rev) = make_hud_scroll_runtime();
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("initial retained scrollport must arm PoseOnly");

    rt.wheel_event(
        WheelEvent::new(0.0, -48.0)
            .at(100.0, 100.0)
            .precise(false)
            .notch(true),
    );
    assert!(rt.core().retained_present_animating());

    // 1. Passive `El::shape_with_rev` HUD chart bump (e.g., PerfPanel / PluginLiveChart recording
    //    Frame N metrics) must NOT veto `PoseOnly` on Frame N+1!
    passive_rev.set(2);
    assert!(
        rt.core().has_dirty_versioned_shape(),
        "passive HUD rev bump must mark versioned shape dirty"
    );
    assert!(
        !rt.core().has_dirty_active_shape(),
        "passive HUD rev bump must not mark active live shape dirty"
    );
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Ok(()),
        "passive HUD shape_with_rev bump must still admit PoseOnly during active WheelEase"
    );
    let _ = rt
        .present_step_pose_headless([240, 190])
        .expect("PoseOnly step must succeed across dirty passive HUD shape");

    // 2. Active `El::shape_with_live` bump MUST still exit `PoseOnly` immediately (even if the
    //    host already drained `live_wake`), so active animations never freeze.
    let _ = live_rev.bump();
    let _ = rt.core_mut().take_live_wake();
    assert!(!rt.core().live_pending());
    assert!(rt.core().has_dirty_active_shape());
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Err(PoseRejectReason::UnrelatedDirtyOrCommit),
        "active shape_with_live bump must exit PoseOnly immediately"
    );

    // 3. The next full commit flushes BOTH active and passive shapes cleanly.
    let _ = rt.frame(1.0 / 60.0);
    assert!(!rt.core().has_dirty_active_shape());
    assert!(
        !rt.core().has_dirty_versioned_shape(),
        "full commit must flush pending passive HUD shape cleanly"
    );
}

#[test]
fn transient_gate_rejection_rearms_active_wheel_ease_while_continuous_blocker_disarms_cleanly() {
    // 1. One-off transient `UnrelatedDirtyOrCommit` rejection (e.g., due poll wake or HUD state
    //    commit) during an active armed `WheelEase` glide disarms and requests bounded
    //    `same_gesture_rearm`, so the next full frame re-arms and subsequent frames resume
    //    `PoseOnly` instead of staying stuck in `NoArmedLayer`.
    let (mut rt, _passive_rev, live_rev) = make_hud_scroll_runtime();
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
        WheelEvent::new(0.0, -72.0)
            .at(100.0, 100.0)
            .precise(false)
            .notch(true),
    );
    assert!(rt.core().retained_present_animating());

    // Trigger a one-off non-structural commit (`needs_commit() == true`).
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
        rej0 + 1,
        "transient gate rejection must record UnrelatedDirtyOrCommit exactly once"
    );
    {
        let bridge = rt.core().paint.present.as_deref().unwrap();
        assert!(
            matches!(bridge.pose_state(), PoseFastPathState::Full),
            "gate rejection on active WheelEase must disarm armed state before Full frame"
        );
        assert!(
            bridge.wants_lazy_pose_arm(),
            "transient UnrelatedDirtyOrCommit during active WheelEase must request same_gesture_rearm"
        );
    }

    // The single `Full` frame advances the glide and bumps `base_stream_rev`, leaving
    // `wants_pending_pose_arm() == true` so host `maybe_stage_arm_retained_pose` re-arms `PoseOnly`.
    let still_animating = rt.frame(1.0 / 120.0);
    assert!(still_animating, "WheelEase glide must still be active after 1 frame");
    assert!(
        rt.core().wants_pending_pose_arm(),
        "Full frame after transient reject must keep wants_pending_pose_arm armed for re-arm"
    );
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("same-gesture re-arm after transient reject must succeed");
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Ok(()),
        "subsequent frames of the same WheelEase gesture must resume PoseOnly"
    );
    let _ = rt
        .present_step_pose_headless([240, 190])
        .expect("re-armed WheelEase frame must execute PoseOnly");

    // 2. Continuous per-frame blocker (active `shape_with_live` dirty) disarms cleanly WITHOUT
    //    requesting same-gesture re-arm, preventing `ArmAndDraw -> Disarm` thrashing.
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
        assert!(
            !bridge.wants_lazy_pose_arm(),
            "continuous active-shape blocker must disarm without requesting same_gesture_rearm"
        );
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
                active_runtime_glide: true,
                active_wheel_gesture: true,
                continuous_blocker: false,
            }),
            PoseGateRejectAction::DisarmAndRearm,
            "{reason:?} during armed active glide without continuous blocker must DisarmAndRearm"
        );
        assert_eq!(
            classify_pose_gate_rejection(PoseGateRejectInput {
                reason,
                was_armed: true,
                active_runtime_glide: false,
                active_wheel_gesture: true,
                continuous_blocker: false,
            }),
            PoseGateRejectAction::DisarmAndRearm,
            "{reason:?} during armed wheel-only gesture without continuous blocker must DisarmAndRearm"
        );
        assert_eq!(
            classify_pose_gate_rejection(PoseGateRejectInput {
                reason,
                was_armed: true,
                active_runtime_glide: true,
                active_wheel_gesture: true,
                continuous_blocker: true,
            }),
            PoseGateRejectAction::Disarm,
            "{reason:?} with continuous blocker must Disarm without re-arm thrashing"
        );
        assert_eq!(
            classify_pose_gate_rejection(PoseGateRejectInput {
                reason,
                was_armed: false,
                active_runtime_glide: true,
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
                active_runtime_glide: true,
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
            active_runtime_glide: true,
            active_wheel_gesture: true,
            continuous_blocker: false,
        }),
        PoseGateRejectAction::DisarmAndRearm
    );
    assert_eq!(
        classify_pose_gate_rejection(PoseGateRejectInput {
            reason: PoseRejectReason::OutsidePaintedCoverage,
            was_armed: false,
            active_runtime_glide: false,
            active_wheel_gesture: true,
            continuous_blocker: false,
        }),
        PoseGateRejectAction::RecordOnly { rearm: true }
    );
}
