//! Unit tests for pre-pose certified `on_visible_rows` sliding, pre-`build()` scroll observer
//! sync, and mid-gesture `same_gesture_rearm` retention.

use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use crate::present::{
    PopulatedRange, PoseRejectReason, RetainedLayerId, RetainedLayerSpec, ScrollConfig,
};
use crate::{
    Color, Cx, El, Env, GesturePhase, GrowthSpec, Live, Runtime, ScrollSpec, WheelEvent, col, el,
    text,
};

const WIN_BG: Color = Color {
    r: 0.08,
    g: 0.09,
    b: 0.12,
    a: 1.0,
};
const ROW_A: Color = Color {
    r: 0.16,
    g: 0.22,
    b: 0.30,
    a: 1.0,
};
const ROW_B: Color = Color {
    r: 0.12,
    g: 0.16,
    b: 0.22,
    a: 1.0,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum ObsMode {
    ReadOnly,
    ReturnTrue,
    MutateLive,
}

struct SlideState {
    views: Rc<Cell<u64>>,
    reports: Vec<Range<usize>>,
    near_reports: Vec<bool>,
    mode: ObsMode,
    live_marker: Live<f32>,
    badge: usize,
}

impl SlideState {
    fn new(mode: ObsMode) -> Self {
        Self {
            views: Rc::new(Cell::new(0)),
            reports: Vec::new(),
            near_reports: Vec::new(),
            mode,
            live_marker: Live::new(0.0),
            badge: 0,
        }
    }
}

fn slide_view(s: &SlideState, _: &mut Cx<SlideState>) -> El {
    s.views.set(s.views.get() + 1);
    let list = col()
        .key("slide-list")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows(
            80,
            60.0,
            |_: &SlideState, i| format!("row-{i}").into(),
            |_: &SlideState, i| {
                el().size(180.0, 60.0)
                    .fill(if i % 2 == 0 { ROW_A } else { ROW_B })
                    .child(text(format!("Row {i}")))
            },
        )
        .on_visible_rows(|st: &mut SlideState, range| {
            st.reports.push(range.clone());
            match st.mode {
                ObsMode::ReadOnly => false,
                ObsMode::ReturnTrue => {
                    st.badge = range.end;
                    true
                }
                ObsMode::MutateLive => {
                    st.live_marker.set(range.end as f32);
                    false
                }
            }
        });
    let spec = RetainedLayerSpec::new(RetainedLayerId(41))
        .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
    el().w_full()
        .h_full()
        .fill(WIN_BG)
        .child(
            el().key("badge")
                .absolute(10.0, 0.0)
                .size(180.0, 14.0)
                .live_opacity(&s.live_marker)
                .child(text(format!("b={}", s.badge))),
        )
        .child(
            col()
                .key("slide-scroll")
                .absolute(10.0, 16.0)
                .size(200.0, 150.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .on_near_top_if(500.0, |st: &mut SlideState, near| {
                    st.near_reports.push(near);
                    false
                })
                .child(list)
                .retained_layer(spec),
        )
}

fn settle_and_arm(rt: &mut Runtime<SlideState>, target: [u32; 2]) {
    for i in 0..24 {
        let _ = rt.frame(if i == 0 { 0.0 } else { 1.0 / 60.0 });
        if rt
            .core()
            .present_layer_content(RetainedLayerId(41))
            .is_some_and(|c| c.virtual_window.is_some())
            && !rt.core().has_pending_input()
        {
            break;
        }
    }
    let bridge = rt.core_mut().paint.present.as_deref_mut().expect("bridge");
    let frame = bridge.latest_frame().expect("frame");
    let (armed, _) = bridge
        .plan_arm_single_layer(&frame, target, 1, 1)
        .expect("arm plan");
    bridge.commit_armed_pose(armed);
    bridge.mark_arm_attempted_for_current_rev();
}

fn step_pose_driver(
    rt: &mut Runtime<SlideState>,
    target: [u32; 2],
) -> Result<crate::present::PosePlan, PoseRejectReason> {
    let mut out = None;
    rt.with_driver(&mut |core, drv| {
        out = Some(core.step_retained_pose_only_with_driver(drv, target, 1, 1));
    });
    out.unwrap()
}

#[test]
fn certified_readonly_on_visible_rows_slides_in_pose_only_with_zero_rebuilds() {
    let mut rt = Runtime::new(
        SlideState::new(ObsMode::ReadOnly),
        slide_view,
        (240.0, 190.0),
        Env::new(true, 1.0),
    );
    settle_and_arm(&mut rt, [240, 190]);
    let views0 = rt.state.views.get();
    assert_eq!(rt.state.reports.last(), Some(&(0..3)));
    let reports0 = rt.state.reports.len();

    // Scroll across multiple 60pt row boundaries inside mounted overscan: stays in PoseOnly!
    for &(dy, expected) in &[(-20.0f32, 0..3), (-15.0, 0..4), (-30.0, 1..4)] {
        rt.wheel_event(
            WheelEvent::new(0.0, dy)
                .at(80.0, 80.0)
                .phase(GesturePhase::Moved)
                .precise(true)
                .notch(false),
        );
        assert!(rt.core().can_pose_only_frame().is_ok());
        let plan = step_pose_driver(&mut rt, [240, 190])
            .expect("read-only on_visible_rows crossing must stay in PoseOnly");
        rt.core_mut()
            .paint
            .present
            .as_deref_mut()
            .unwrap()
            .note_pose_submit_succeeded(plan.encoded_frame_id);
        assert_eq!(rt.state.reports.last(), Some(&expected));
    }

    assert_eq!(
        rt.state.views.get(),
        views0,
        "zero view rebuilds across row slides"
    );
    assert_eq!(
        rt.state.reports.len(),
        reports0 + 2,
        "fires exactly once per distinct visible_range change (0..4, then 1..4)"
    );
    let armed = rt
        .core()
        .paint
        .present
        .as_deref()
        .unwrap()
        .armed_pose_layer()
        .expect("still armed");
    let cert = armed.virtual_window.as_ref().expect("cert");
    assert_eq!(
        (cert.observed_visible_start, cert.observed_visible_end),
        (1, 4)
    );
}

#[test]
fn mutating_on_visible_rows_disarms_cleanly_to_full_without_double_firing() {
    for mode in [ObsMode::ReturnTrue, ObsMode::MutateLive] {
        let mut rt = Runtime::new(
            SlideState::new(mode),
            slide_view,
            (240.0, 190.0),
            Env::new(true, 1.0),
        );
        settle_and_arm(&mut rt, [240, 190]);
        let views0 = rt.state.views.get();
        let reports0 = rt.state.reports.len();

        // Cross row boundary 0..3 -> 0..4 (offset 35.0 -> bottom 185.0 > 180.0).
        rt.wheel_event(
            WheelEvent::new(0.0, -35.0)
                .at(80.0, 80.0)
                .phase(GesturePhase::Moved)
                .precise(true)
                .notch(false),
        );
        assert_eq!(
            step_pose_driver(&mut rt, [240, 190]),
            Err(PoseRejectReason::UnrelatedDirtyOrCommit),
            "mutating on_visible_rows must disarm with UnrelatedDirtyOrCommit"
        );
        assert!(
            rt.core()
                .paint
                .present
                .as_deref()
                .unwrap()
                .armed_pose_layer()
                .is_none()
        );
        assert_eq!(rt.state.reports.len(), reports0 + 1);
        assert_eq!(rt.state.reports.last(), Some(&(0..4)));

        // Full fallback frame runs commit (when ReturnTrue) / latches Live without double-firing!
        let _ = rt.frame(1.0 / 120.0);
        assert_eq!(
            rt.state.reports.len(),
            reports0 + 1,
            "fallback Full frame must never double-fire on_visible_rows"
        );
        if mode == ObsMode::ReturnTrue {
            assert!(
                rt.state.views.get() > views0,
                "ReturnTrue must rebuild view on Full fallback"
            );
        }
    }
}

#[test]
fn mid_gesture_gate_rejection_and_full_splice_preserve_same_gesture_rearm() {
    let mut rt = Runtime::new(
        SlideState::new(ObsMode::ReadOnly),
        slide_view,
        (240.0, 190.0),
        Env::new(true, 1.0),
    );
    settle_and_arm(&mut rt, [240, 190]);

    // Begin trackpad gesture (`wheel_gesture_active() == true`), then clear pending_pose_wheel to
    // simulate a mid-gesture `poll.cadence` / `restore.persist` tick arriving between samples.
    rt.wheel_event(
        WheelEvent::new(0.0, -4.0)
            .at(80.0, 80.0)
            .phase(GesturePhase::Began)
            .precise(true)
            .notch(false),
    );
    let plan = step_pose_driver(&mut rt, [240, 190]).expect("initial pose step");
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .note_pose_submit_succeeded(plan.encoded_frame_id);
    assert!(rt.core().wheel_gesture_active());
    assert!(
        !rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .can_take_pose_only_frame()
    );

    // Preemption by a mid-gesture timer tick must disarm AND preserve `same_gesture_rearm`!
    rt.core_mut().record_pose_gate_rejection(
        false,
        false,
        Err(PoseRejectReason::UnrelatedDirtyOrCommit),
        false,
        false,
    );
    let bridge = rt.core().paint.present.as_deref().unwrap();
    assert!(bridge.armed_pose_layer().is_none());
    assert!(
        bridge.wants_lazy_pose_arm(),
        "mid-gesture gate rejection must preserve same_gesture_rearm while wheel_gesture_active"
    );

    // Subsequent mid-gesture Full frame (e.g. overscan splice) must keep `same_gesture_rearm`
    // alive until ArmAndDraw succeeds or the gesture ends.
    let _ = rt.frame(1.0 / 120.0);
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "mid-gesture Full frame must preserve same_gesture_rearm while gesture is active"
    );
}
