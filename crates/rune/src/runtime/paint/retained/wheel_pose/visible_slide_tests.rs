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
    rt.with_scoped_driver(|core, drv| core.step_retained_pose_only_with_driver(drv, target, 1, 1))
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
    for (dy, expected) in [(-20.0f32, 0..3), (-15.0, 0..4), (-30.0, 1..4)] {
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

    // Preemption by a quiet mid-gesture tick returning `NoArmedLayer` must disarm AND preserve
    // `same_gesture_rearm` while `wheel_gesture_active()` is true!
    rt.core_mut().record_pose_gate_rejection(
        false,
        false,
        Err(PoseRejectReason::NoArmedLayer),
        false,
        false,
    );
    let bridge = rt.core().paint.present.as_deref().unwrap();
    assert!(bridge.armed_pose_layer().is_none());
    assert!(
        bridge.wants_lazy_pose_arm(),
        "mid-gesture NoArmedLayer gate rejection must preserve same_gesture_rearm"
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

    // Ending the gesture clears `same_gesture_rearm` once no coast or wheel ease remains.
    rt.wheel_event(
        WheelEvent::new(0.0, 0.0)
            .at(80.0, 80.0)
            .phase(GesturePhase::Ended)
            .precise(true)
            .notch(false),
    );
    assert!(
        !rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "gesture end must clear same_gesture_rearm when no coast or ease remains"
    );
}

#[test]
fn wheel_ease_mutating_on_visible_rows_rejects_cleanly_and_fires_exactly_once() {
    let mut rt = Runtime::new(
        SlideState::new(ObsMode::ReturnTrue),
        slide_view,
        (240.0, 190.0),
        Env::new(true, 1.0),
    );
    settle_and_arm(&mut rt, [240, 190]);
    let views0 = rt.state.views.get();
    let reports0 = rt.state.reports.len();
    assert_eq!(rt.state.reports.last(), Some(&(0..3)));

    // Queue a notched wheel ease big enough to cross row 3's boundary on an ease step without
    // setting `pending_pose_wheel` so `step_retained_pose_only_with_driver` steps `WheelEase`.
    rt.wheel_event(
        WheelEvent::new(0.0, -90.0)
            .at(80.0, 80.0)
            .precise(false)
            .notch(true),
    );
    let mut rejected = false;
    for _ in 0..24 {
        match step_pose_driver(&mut rt, [240, 190]) {
            Ok(plan) => {
                rt.core_mut()
                    .paint
                    .present
                    .as_deref_mut()
                    .unwrap()
                    .note_pose_submit_succeeded(plan.encoded_frame_id);
            }
            Err(PoseRejectReason::UnrelatedDirtyOrCommit) => {
                rejected = true;
                break;
            }
            Err(other) => panic!("unexpected rejection while stepping WheelEase: {other:?}"),
        }
    }
    assert!(
        rejected,
        "WheelEase crossing row boundary with ReturnTrue must reject"
    );
    let candidate = rt.state.reports.last().cloned().expect("candidate range");
    assert_ne!(candidate, 0..3);
    assert_eq!(rt.state.reports.len(), reports0 + 1);

    // Immediate Full fallback frame must commit the observer's state update without re-reporting
    // `0..3` or double-firing `candidate`.
    let _ = rt.frame(1.0 / 120.0);
    assert!(
        rt.state.views.get() > views0,
        "fallback Full frame must rebuild view"
    );
    assert!(
        !rt.state.reports[reports0..].contains(&(0..3)),
        "fallback Full frame must never revert and re-report old range 0..3: {:?}",
        &rt.state.reports[reports0..]
    );
    let candidate_hits = rt.state.reports[reports0..]
        .iter()
        .filter(|r| **r == candidate)
        .count();
    assert_eq!(
        candidate_hits, 1,
        "candidate range must be delivered exactly once across PoseOnly rejection + Full fallback"
    );
}

#[test]
fn pre_build_scroll_observer_commits_dirty_ui_on_same_frame_without_double_fire() {
    struct PreBuildState {
        near_top: bool,
        calls: usize,
    }
    fn view(s: &PreBuildState, _: &mut Cx<PreBuildState>) -> El {
        el().w_full()
            .h_full()
            .child(
                el().key(if s.near_top {
                    "top-badge"
                } else {
                    "scrolled-badge"
                })
                .size(40.0, 12.0),
            )
            .child(
                col()
                    .key("scroller")
                    .size(200.0, 150.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .on_near_top_if(40.0, |st: &mut PreBuildState, near| {
                        st.calls += 1;
                        if st.near_top != near {
                            st.near_top = near;
                            true
                        } else {
                            false
                        }
                    })
                    .child(el().size(180.0, 600.0)),
            )
    }
    let mut rt = Runtime::new(
        PreBuildState {
            near_top: true,
            calls: 0,
        },
        view,
        (240.0, 190.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    let _ = rt.frame(1.0 / 60.0);
    let calls0 = rt.state.calls;
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("top-badge"))
    );

    // Scroll past 40pt threshold: pre-build observer sync must update UI on THIS exact frame!
    rt.wheel_event(WheelEvent::new(0.0, -80.0).at(80.0, 80.0).precise(true));
    let _ = rt.frame(1.0 / 60.0);
    assert!(!rt.state.near_top);
    assert_eq!(rt.state.calls, calls0 + 1, "on_near_top fires once");
    assert!(
        rt.elements()
            .iter()
            .any(|e| e.key.as_deref() == Some("scrolled-badge")),
        "observer-driven UI change must reach screen on the exact scroll frame, not 1 frame late"
    );
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.calls,
        calls0 + 1,
        "subsequent frame must never double-fire"
    );
}

#[test]
fn retained_present_animating_stays_true_while_armed_chrome_opacity_fades() {
    use rune_present::{ArmedScrollChrome, VerticalNativeChromeSpec};

    struct FadeState {
        op: Live<f32>,
    }
    fn fade_view(s: &FadeState, _: &mut Cx<FadeState>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(55)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 1000.0),
            0.0,
        ));
        el().w_full().h_full().child(
            el().key("outer")
                .size(200.0, 150.0)
                .child(
                    col()
                        .key("vp")
                        .size(200.0, 150.0)
                        .scroll(ScrollSpec {
                            stick_bottom: false,
                        })
                        .retained_layer(spec)
                        .child(el().size(180.0, 1000.0).fill(ROW_A)),
                )
                .child(
                    el().key("scroll-bar")
                        .absolute(192.0, 0.0)
                        .size(8.0, 150.0)
                        .fill(ROW_B)
                        .live_opacity(
                            s.op.smooth_with(crate::Anim::new(crate::Curve::ease_in_out(0.20))),
                        ),
                ),
        )
    }
    let mut rt = Runtime::new(
        FadeState {
            op: Live::new(0.4f32),
        },
        fade_view,
        (240.0, 190.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    let _ = rt.frame(1.0 / 60.0);
    let track_node = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("scroll-bar"))
        .expect("scroll-bar node")
        .id;
    rt.state.op.set(1.0);
    let _ = rt.frame(0.02);
    let thumb_template = *rt.core().instances.last().expect("scroll-bar rect");
    let bridge = rt.core_mut().paint.present.as_deref_mut().expect("bridge");
    let frame = bridge.latest_frame().expect("frame");
    let (mut armed, _) = bridge
        .plan_arm_single_layer(&frame, [240, 190], 1, 1)
        .expect("arm");
    assert!(
        armed.total_instances > armed.prefix_end.saturating_add(armed.retained_len),
        "scroll-bar must paint a suffix instance for base_thumb_slot",
    );
    armed.scroll_chrome = Some(ArmedScrollChrome {
        spec: VerticalNativeChromeSpec {
            viewport_size: [200.0, 150.0],
            max_scroll: [0.0, 850.0],
            strip_width: 8.0,
            thumb_width: 6.0,
            widest_width: 6.0,
            edge_gap: 2.0,
            top_offset: 0.0,
            end_offset: 0.0,
            inset: 2.0,
            min_thumb: 24.0,
            clear_border: 0.0,
            device_pixels: 0.0,
            gutter: false,
            centered: false,
            thumb_only: true,
            rtl: false,
        },
        outer_origin: [0.0, 0.0],
        pinh_dxy: [0.0, 0.0],
        pinh_rigid: [0.0, 0.0],
        hit_clip_pt: [0.0, 0.0, 200.0, 150.0],
        dpi_scale: 1.0,
        arm_logical_scroll_y: 0.0,
        arm_base_scroll_y: 0.0,
        overlay: true,
        track_node,
        slot_node: track_node,
        thumb_node: track_node,
        press_node: track_node,
        base_thumb_slot: Some(armed.prefix_end),
        thumb_template: Some(thumb_template),
    });
    bridge.commit_armed_pose(armed);
    assert!(
        bridge.pose_state().armed_or_pending().is_some(),
        "commit_armed_pose must keep ArmedScrollChrome armed",
    );
    assert!(
        rt.core().retained_present_animating(),
        "retained_present_animating() must stay true while armed scrollbar chrome opacity fades"
    );
}
