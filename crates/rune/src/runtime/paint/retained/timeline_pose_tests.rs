//! Unit tests for Wave 6 timeline `PoseOnly` admission:
//! - Detached `stick_bottom` (`PoseOnly` mid-transcript, `OutsidePaintedCoverage` + re-pin at
//!   `sy >= st.max - 1.0`).
//! - `El::on_near_top` / `El::on_near_top_if` / `El::on_near_top_handler` and threshold-interval
//!   bounds (`on_near_top_if`, `on_at_bottom_if`, `on_far_from_bottom_if`) in
//!   [`crate::present::VirtualWindowCertificate`].
//! - Read-only `El::drawn_rect_into` quiet translation during `PoseOnly` vs visual `live_*`
//!   subscriber rejection.
//! - Content-local descendant `inst.fade` (`.clip().radius()`, `.clip_corners()`,
//!   `.truncate_fade()`, `.clip_fade()`) vs outer viewport `.scroll_fade()` / root
//!   `.clip_rounded()` rejection.
//! - Notched-wheel `WheelEase` smooth glides stepping inside `can_pose_only_frame` /
//!   `step_retained_pose_only`.

use std::cell::Cell;
use std::rc::Rc;

use crate::present::{
    ClipProvenance, FallbackReason, PopulatedRange, PoseRejectReason, PresenterFeedback,
    RetainedLayerId, RetainedLayerSpec, ScrollConfig,
};
use crate::{
    Color, Cx, El, Env, GesturePhase, GrowthSpec, Live, Runtime, ScrollBoolHandler, ScrollFade,
    ScrollSpec, TextStyle, WheelCurve, WheelEvent, col, el, row, text,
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

fn settle<S>(rt: &mut Runtime<S>) {
    let _ = rt.frame(0.0);
    for _ in 0..48 {
        if !rt.frame(1.0 / 120.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

#[test]
fn detached_stick_bottom_virtual_list_runs_pose_only_and_repins_at_bottom_threshold() {
    struct ChatState {
        views: Rc<Cell<u64>>,
        at_bottom_reports: Vec<bool>,
    }

    fn chat_view(s: &ChatState, _: &mut Cx<ChatState>) -> El {
        s.views.set(s.views.get() + 1);
        let list = col()
            .key("transcript")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                80,
                30.0,
                |_: &ChatState, i| format!("msg-{i}").into(),
                |_: &ChatState, i| {
                    el().key(format!("msg-{i}"))
                        .size(180.0, 30.0)
                        .fill(if i % 2 == 0 { CARD_A } else { CARD_B })
                        .child(
                            text(format!("Message #{i}"))
                                .font(TextStyle::new(13.0, 400.0))
                                .color(Color::WHITE),
                        )
                },
            );
        let spec = RetainedLayerSpec::new(RetainedLayerId(1))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("chat-scroll")
                .absolute(10.0, 10.0)
                .size(200.0, 150.0)
                .scroll(ScrollSpec { stick_bottom: true })
                .on_at_bottom_if(|st: &mut ChatState, at| {
                    st.at_bottom_reports.push(at);
                    false
                })
                .child(list)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(
        ChatState {
            views: Rc::new(Cell::new(0)),
            at_bottom_reports: Vec::new(),
        },
        chat_view,
        (240.0, 190.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert_eq!(rt.scroll_pinned("chat-scroll"), Some(true));
    assert_eq!(rt.state.at_bottom_reports, vec![true]);
    assert_eq!(
        rt.present_arm_pose_headless([240, 190]),
        Err(PoseRejectReason::UnsupportedSubtree)
    );

    rt.wheel_event(
        WheelEvent::new(0.0, 120.0)
            .at(100.0, 80.0)
            .phase(GesturePhase::Began)
            .precise(true)
            .notch(false),
    );
    for _ in 0..16 {
        if !rt.frame(1.0 / 120.0) && !rt.core().has_pending_input() {
            break;
        }
    }
    assert_eq!(rt.scroll_pinned("chat-scroll"), Some(false));
    assert_eq!(rt.state.at_bottom_reports, vec![true, false]);

    let cert = rt
        .present_layer_content(RetainedLayerId(1))
        .expect("detached stick_bottom layer content")
        .virtual_window
        .clone()
        .expect("detached stick_bottom must produce VirtualWindowCertificate");
    assert_eq!(cert.offset_max_pt, cert.scroll_max_y_pt - 1.0);
    assert!(!cert.offset_max_inclusive);

    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("detached stick_bottom must arm PoseOnly");
    let views_before = rt.state.views.get();

    for dy in [-30.0f32, -40.0, 25.0] {
        rt.wheel_event(
            WheelEvent::new(0.0, dy)
                .at(100.0, 80.0)
                .phase(GesturePhase::Moved)
                .precise(true)
                .notch(false),
        );
        let _ = rt
            .present_step_pose_headless([240, 190])
            .expect("mid-transcript detached scroll must step PoseOnly");
    }
    assert_eq!(rt.state.views.get(), views_before, "0 view rebuilds");
    assert_eq!(rt.scroll_pinned("chat-scroll"), Some(false));

    let rej_before = rt
        .present_pose_telemetry()
        .rejection_count(PoseRejectReason::OutsidePaintedCoverage);
    rt.wheel_event(
        WheelEvent::new(0.0, -200.0)
            .at(100.0, 80.0)
            .phase(GesturePhase::Moved)
            .precise(true)
            .notch(false),
    );
    assert_eq!(
        rt.present_pose_telemetry()
            .rejection_count(PoseRejectReason::OutsidePaintedCoverage),
        rej_before + 1,
        "crossing into bottom 1.0 pt must exit via OutsidePaintedCoverage"
    );
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm()
    );
    let _ = rt.frame(1.0 / 120.0);
    let _ = rt.frame(1.0 / 120.0);
    assert_eq!(rt.scroll_pinned("chat-scroll"), Some(true));
    assert_eq!(rt.state.at_bottom_reports, vec![true, false, true]);
    assert_eq!(rt.state.views.get(), views_before);
}

#[test]
fn on_near_top_if_and_far_from_bottom_if_bound_certificate_and_fire_once_on_crossing() {
    struct ThresholdState {
        views: Rc<Cell<u64>>,
        near_top: Vec<bool>,
        far_bottom: Vec<bool>,
        at_bottom: Vec<bool>,
    }

    fn threshold_view(s: &ThresholdState, _: &mut Cx<ThresholdState>) -> El {
        s.views.set(s.views.get() + 1);
        let list = col()
            .key("vlist")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_overscan(2.0, 0.5)
            .virtual_rows(
                20,
                30.0,
                |_: &ThresholdState, i| format!("row-{i}").into(),
                |_: &ThresholdState, i| {
                    el().key(format!("row-{i}"))
                        .size(180.0, 30.0)
                        .fill(CARD_A)
                        .child(text(format!("Row {i}")).font(TextStyle::new(13.0, 400.0)))
                },
            );
        let near_h = ScrollBoolHandler::new(|st: &mut ThresholdState, near| {
            st.near_top.push(near);
            false
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(2))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("thresh-scroll")
                .absolute(10.0, 10.0)
                .size(200.0, 150.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .on_near_top_if_handler(80.0, near_h)
                .on_scroll_tail_gap_if(100.0, |st: &mut ThresholdState, far| {
                    st.far_bottom.push(far);
                    false
                })
                .on_at_bottom_if(|st: &mut ThresholdState, at| {
                    st.at_bottom.push(at);
                    false
                })
                .child(list)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(
        ThresholdState {
            views: Rc::new(Cell::new(0)),
            near_top: Vec::new(),
            far_bottom: Vec::new(),
            at_bottom: Vec::new(),
        },
        threshold_view,
        (240.0, 190.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert_eq!(rt.state.near_top, vec![true]);
    assert_eq!(rt.state.far_bottom, vec![true]);
    assert_eq!(rt.state.at_bottom, vec![false]);

    let cert0 = rt
        .present_layer_content(RetainedLayerId(2))
        .unwrap()
        .virtual_window
        .clone()
        .expect("certificate at y = 0");
    assert_eq!(cert0.offset_max_pt, 80.0);
    assert!(!cert0.offset_max_inclusive);

    let _ = rt.present_arm_pose_headless([240, 190]).unwrap();
    let views0 = rt.state.views.get();

    for dy in [-35.0f32, -35.0] {
        rt.wheel_event(WheelEvent::new(0.0, dy).at(100.0, 80.0).precise(true));
        let _ = rt.present_step_pose_headless([240, 190]).unwrap();
    }
    assert_eq!(rt.state.near_top, vec![true]);

    rt.wheel_event(WheelEvent::new(0.0, -25.0).at(100.0, 80.0).precise(true));
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm()
    );
    let _ = rt.frame(1.0 / 120.0);
    let _ = rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.near_top, vec![true, false]);

    let cert1 = rt
        .present_layer_content(RetainedLayerId(2))
        .unwrap()
        .virtual_window
        .clone()
        .expect("re-armed certificate on [80, 350)");
    assert_eq!(cert1.offset_min_pt, 80.0);
    assert!(cert1.offset_min_inclusive);
    assert!((cert1.offset_max_pt - 350.0).abs() <= 1e-6);
    assert!(!cert1.offset_max_inclusive);

    let _ = rt.present_arm_pose_headless([240, 190]).unwrap();
    rt.wheel_event(WheelEvent::new(0.0, -65.0).at(100.0, 80.0).precise(true));
    let _ = rt.present_step_pose_headless([240, 190]).unwrap();
    assert_eq!(rt.state.far_bottom, vec![true]);

    rt.wheel_event(WheelEvent::new(0.0, -200.0).at(100.0, 80.0).precise(true));
    settle(&mut rt);
    assert_eq!(rt.state.far_bottom, vec![true, false]);
    assert_eq!(rt.state.at_bottom, vec![false]);

    let _ = rt.present_arm_pose_headless([240, 190]).unwrap();
    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(100.0, 80.0).precise(true));
    let _ = rt.present_step_pose_headless([240, 190]).unwrap();
    assert_eq!(rt.state.at_bottom, vec![false]);

    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(100.0, 80.0).precise(true));
    settle(&mut rt);
    assert_eq!(rt.state.at_bottom, vec![false, true]);
    assert_eq!(
        rt.state.views.get(),
        views0,
        "0 view rebuilds across all *_if transitions"
    );
}

#[test]
fn read_only_drawn_rect_into_shifts_quietly_in_pose_only_while_subscribed_live_vetoes() {
    struct DrawnState {
        views: Rc<Cell<u64>>,
        vp_rect: Live<[f32; 4]>,
        row2_rect: Live<[f32; 4]>,
        row5_rect: Live<[f32; 4]>,
        bind_visual_ring: bool,
    }

    fn drawn_view(s: &DrawnState, _: &mut Cx<DrawnState>) -> El {
        s.views.set(s.views.get() + 1);
        let rows = (0..24usize).map(|i| {
            let mut r = el()
                .key(format!("dr-{i}"))
                .size(180.0, 32.0)
                .fill(if i % 2 == 0 { CARD_A } else { CARD_B });
            if i == 2 {
                r = r.drawn_rect_into(&s.row2_rect);
            } else if i == 5 {
                r = r.drawn_rect_into(&s.row5_rect);
            }
            r
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(3)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 800.0),
            0.0,
        ));
        let mut root = el().w_full().h_full().fill(BG).child(
            col()
                .key("dr-scroll")
                .absolute(15.0, 20.0)
                .size(180.0, 160.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .drawn_rect_into(&s.vp_rect)
                .children(rows)
                .retained_layer(spec),
        );
        if s.bind_visual_ring {
            root = root.child(
                el().key("ring")
                    .absolute(0.0, 0.0)
                    .live_rect(&s.row2_rect)
                    .fill(Color::WHITE),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        DrawnState {
            views: Rc::new(Cell::new(0)),
            vp_rect: Live::new([0.0; 4]),
            row2_rect: Live::new([0.0; 4]),
            row5_rect: Live::new([0.0; 4]),
            bind_visual_ring: false,
        },
        drawn_view,
        (240.0, 220.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let vp0 = rt.state.vp_rect.get();
    let r2_0 = rt.state.row2_rect.get();
    let r5_0 = rt.state.row5_rect.get();
    assert_eq!(vp0, [15.0, 20.0, 180.0, 160.0]);
    assert_eq!(r2_0, [15.0, 20.0 + 64.0, 180.0, 32.0]);
    assert_eq!(r5_0, [15.0, 20.0 + 160.0, 180.0, 32.0]);

    let _ = rt
        .present_arm_pose_headless([240, 220])
        .expect("read-only drawn_rect_into must arm PoseOnly");
    let views0 = rt.state.views.get();

    for (expected_scroll, dy) in [(40.0f32, -40.0f32), (105.0, -65.0), (75.0, 30.0)] {
        rt.wheel_event(WheelEvent::new(0.0, dy).at(80.0, 80.0).precise(true));
        let _ = rt.present_step_pose_headless([240, 220]).unwrap();
        assert!(
            !rt.core().live_pending(),
            "quiet drawn_rect_into updates during PoseOnly must never set live_pending"
        );
        assert_eq!(
            rt.state.vp_rect.get(),
            vp0,
            "stationary viewport root drawn_rect_into must not shift on scroll"
        );
        assert_eq!(
            rt.state.row2_rect.get(),
            [r2_0[0], r2_0[1] - expected_scroll, r2_0[2], r2_0[3]]
        );
        assert_eq!(
            rt.state.row5_rect.get(),
            [r5_0[0], r5_0[1] - expected_scroll, r5_0[2], r5_0[3]]
        );
    }
    assert_eq!(rt.state.views.get(), views0);

    rt.update(|s, _| s.bind_visual_ring = true);
    settle(&mut rt);
    assert_eq!(
        rt.present_arm_pose_headless([240, 220]),
        Err(PoseRejectReason::UnsupportedSubtree),
        "visually subscribed drawn_rect_into Live value must reject PoseOnly"
    );
}

#[test]
fn content_local_descendant_clips_and_fades_admit_pose_only_while_outer_fades_reject() {
    fn local_fade_view(_: &(), _: &mut Cx<()>) -> El {
        let cards = (0..18usize).map(|i| {
            row()
                .key(format!("card-{i}"))
                .size(180.0, 36.0)
                .px(12.0)
                .fill(CARD_A)
                .radius(8.0)
                .clip_rounded(8.0)
                .child(
                    text("Long code block header that truncates with a horizontal fade ramp")
                        .font(TextStyle::new(12.0, 400.0))
                        .color(Color::WHITE)
                        .w(150.0)
                        .truncate_fade(),
                )
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(4)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 700.0),
            0.0,
        ));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("local-fade-scroll")
                .absolute(10.0, 10.0)
                .size(200.0, 150.0)
                .scroll(ScrollSpec::default())
                .gap(4.0)
                .children(cards)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new((), local_fade_view, (240.0, 190.0), Env::new(true, 1.0));
    settle(&mut rt);
    let content = rt
        .present_layer_content(RetainedLayerId(4))
        .expect("descendant rounded clip + truncate_fade must stay eligible for retention");
    assert!(
        content.instances.iter().any(|i| i.fade != [0; 4]),
        "captured slice must contain content-local non-zero inst.fade quads"
    );
    assert_eq!(
        content.painted_coverage.clip_provenance,
        ClipProvenance::ProvenFixedRect
    );
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("content-local descendant inst.fade must arm PoseOnly");
    rt.wheel_event(WheelEvent::new(0.0, -48.0).at(100.0, 80.0).precise(true));
    let _ = rt
        .present_step_pose_headless([240, 190])
        .expect("content-local descendant inst.fade must step PoseOnly");

    fn outer_fade_view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(5)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 600.0),
            0.0,
        ));
        el().w_full().h_full().fill(BG).child(
            el().size(220.0, 170.0)
                .clip_fade(0.0, 16.0, 0.0, 16.0)
                .child(
                    col()
                        .key("outer-faded")
                        .size(200.0, 150.0)
                        .scroll(ScrollSpec::default())
                        .child(el().size(180.0, 500.0).fill(CARD_B))
                        .retained_layer(spec),
                ),
        )
    }
    let mut rt_outer = Runtime::new((), outer_fade_view, (240.0, 190.0), Env::new(true, 1.0));
    let _ = rt_outer.frame(0.0);
    assert!(rt_outer.present_layer_content(RetainedLayerId(5)).is_none());
    let fb = rt_outer.present_drain_feedback();
    assert!(fb.iter().any(|item| matches!(
        item,
        PresenterFeedback::LayerFallback(r)
            if r.layer == RetainedLayerId(5) && r.reason == FallbackReason::NonRectangularClip
    )));

    fn root_scroll_fade_view(alpha: &f32, _: &mut Cx<f32>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(6)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 600.0),
            0.0,
        ));
        el().w_full().h_full().fill(Color { a: *alpha, ..BG }).child(
            col()
                .key("root-sf")
                .size(200.0, 150.0)
                .scroll(ScrollSpec::default())
                .scroll_fade(ScrollFade::strength(20.0))
                .child(el().size(180.0, 500.0).fill(CARD_B))
                .retained_layer(spec),
        )
    }
    let mut rt_sf = Runtime::new(1.0, root_scroll_fade_view, (240.0, 190.0), Env::new(true, 1.0));
    let _ = rt_sf.frame(0.0);
    assert!(rt_sf.present_layer_content(RetainedLayerId(6)).is_some_and(|c| c.scroll_fade.is_some()));
    let mut rt_sf_t = Runtime::new(0.4, root_scroll_fade_view, (240.0, 190.0), Env::new(true, 1.0));
    let _ = rt_sf_t.frame(0.0);
    assert!(rt_sf_t.present_layer_content(RetainedLayerId(6)).is_none());
}

#[test]
fn notched_wheel_ease_glides_step_in_pose_only_until_settled_or_refill_boundary() {
    for curve in [WheelCurve::FastStart, WheelCurve::Chromium] {
        struct NotchState {
            views: Rc<Cell<u64>>,
            row_rect: Live<[f32; 4]>,
        }

        fn notch_view(s: &NotchState, _: &mut Cx<NotchState>) -> El {
            s.views.set(s.views.get() + 1);
            let list = col()
                .key("notch-list")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_overscan(2.0, 1.2)
                .virtual_rows(
                    120,
                    30.0,
                    |_: &NotchState, i| format!("nr-{i}").into(),
                    |st: &NotchState, i| {
                        let r = el()
                            .key(format!("nr-{i}"))
                            .size(180.0, 30.0)
                            .fill(if i % 2 == 0 { CARD_A } else { CARD_B });
                        if i == 1 {
                            r.drawn_rect_into(&st.row_rect)
                        } else {
                            r
                        }
                    },
                );
            let spec = RetainedLayerSpec::new(RetainedLayerId(7))
                .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
            el().w_full().h_full().fill(BG).child(
                col()
                    .key("notch-scroll")
                    .absolute(10.0, 10.0)
                    .size(200.0, 150.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list)
                    .retained_layer(spec),
            )
        }

        let mut rt = Runtime::new(
            NotchState {
                views: Rc::new(Cell::new(0)),
                row_rect: Live::new([0.0; 4]),
            },
            notch_view,
            (240.0, 190.0),
            Env::new(true, 1.0),
        );
        rt.set_wheel_curve(curve);
        settle(&mut rt);

        let r0 = rt.state.row_rect.get();
        let _ = rt.present_arm_pose_headless([240, 190]).unwrap();
        let views0 = rt.state.views.get();

        rt.wheel_event(
            WheelEvent::new(0.0, -36.0)
                .at(100.0, 80.0)
                .precise(false)
                .notch(true),
        );
        assert!(
            rt.core().retained_present_animating(),
            "active WheelEase on armed layer must report retained_present_animating() == true"
        );

        let mut pose_steps = 0usize;
        for step in 0..90 {
            if step == 3 {
                rt.wheel_event(
                    WheelEvent::new(0.0, -24.0)
                        .at(100.0, 80.0)
                        .precise(false)
                        .notch(true),
                );
            }
            if !rt.core().retained_present_animating() {
                break;
            }
            assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
            let _ = rt
                .present_step_pose_headless([240, 190])
                .expect("WheelEase step inside VirtualWindowCertificate must admit PoseOnly");
            pose_steps += 1;
        }
        assert!(
            pose_steps >= 6,
            "curve={curve:?}: expected multi-frame smooth WheelEase glide in PoseOnly, got {pose_steps}"
        );
        assert!(
            !rt.core().retained_present_animating(),
            "curve={curve:?}: WheelEase must clear retained_present_animating() on landing"
        );
        assert_eq!(rt.state.views.get(), views0, "0 view rebuilds");
        let final_y = rt
            .present_latest_frame()
            .unwrap()
            .layer(RetainedLayerId(7))
            .unwrap()
            .scroll_offset
            .y;
        assert!(
            (final_y - 60.0).abs() < 0.5,
            "curve={curve:?}: stacked notches must land at 60.0 pt (got {final_y})"
        );
        assert!(
            (rt.state.row_rect.get()[1] - (r0[1] - 60.0)).abs() < 0.5,
            "curve={curve:?}: drawn_rect_into must track WheelEase landing pose"
        );
    }
}

#[test]
fn retained_scrollport_pretrims_cleared_ancestor_rounded_corners_and_preserves_flush_fallback() {
    // Test A: Ancestor with 10 pt rounded corners on all four corners containing a retained
    // scrollport inset 12 pt at top and bottom (no dummy wrapper). Because the scrollport bounds
    // completely clear all four ancestor corners, pre-trimming admits PoseOnly with
    // `ClipProvenance::ProvenFixedRect` and zero `NonRectangularClip` fallback.
    fn cleared_corners_view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..18).map(|i| {
            el().key(format!("clr-row-{i}"))
                .size(180.0, 32.0)
                .fill(if i % 2 == 0 { CARD_A } else { CARD_B })
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(8)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 640.0),
            0.0,
        ));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("rounded-shell")
                .absolute(20.0, 20.0)
                .size(200.0, 200.0)
                .clip_corners([10.0, 10.0, 10.0, 10.0])
                .child(el().size(200.0, 12.0).fill(BG))
                .child(
                    col()
                        .key("inset-scroll")
                        .size(200.0, 176.0)
                        .scroll(ScrollSpec::default())
                        .gap(4.0)
                        .children(rows)
                        .retained_layer(spec),
                )
                .child(el().size(200.0, 12.0).fill(BG)),
        )
    }

    let mut rt = Runtime::new(
        (),
        cleared_corners_view,
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let fb = rt.present_drain_feedback();
    assert!(
        !fb.iter().any(|item| matches!(
            item,
            PresenterFeedback::LayerFallback(r)
                if r.layer == RetainedLayerId(8) && r.reason == FallbackReason::NonRectangularClip
        )),
        "inset scrollport clearing ancestor rounded corners must not emit NonRectangularClip: {fb:?}"
    );
    let content = rt
        .present_layer_content(RetainedLayerId(8))
        .expect("inset scrollport clearing ancestor clip_corners must remain eligible");
    assert_eq!(
        content.painted_coverage.clip_provenance,
        ClipProvenance::ProvenFixedRect
    );
    assert!(
        content.instances.iter().all(|i| i.fade == [0; 4]),
        "pre-trimmed ancestor rounded mask must not leak into captured child instances"
    );
    let _ = rt
        .present_arm_pose_headless([240, 240])
        .expect("inset scrollport clearing ancestor rounded corners must arm PoseOnly");
    rt.wheel_event(WheelEvent::new(0.0, -48.0).at(120.0, 120.0).precise(true));
    let _ = rt
        .present_step_pose_headless([240, 240])
        .expect("inset scrollport clearing ancestor rounded corners must step PoseOnly");

    // Test B: Ancestor with 10 pt top rounded corners and a retained scrollport flush at y = 0
    // (`dy_top == 0`). Top corners genuinely intersect the scrollport, so `NonRectangularClip`
    // must still fire to preserve exact rounded clipping.
    fn flush_corners_view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(9)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 640.0),
            0.0,
        ));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("flush-shell")
                .absolute(20.0, 20.0)
                .size(200.0, 200.0)
                .clip_corners([10.0, 10.0, 0.0, 0.0])
                .child(
                    col()
                        .key("flush-scroll")
                        .size(200.0, 160.0)
                        .scroll(ScrollSpec::default())
                        .child(el().size(180.0, 500.0).fill(CARD_B))
                        .retained_layer(spec),
                ),
        )
    }

    let mut rt_flush = Runtime::new((), flush_corners_view, (240.0, 240.0), Env::new(true, 1.0));
    let _ = rt_flush.frame(0.0);
    assert!(
        rt_flush.present_layer_content(RetainedLayerId(9)).is_none(),
        "flush scrollport intersecting ancestor top rounded corners must fall back"
    );
    let fb_flush = rt_flush.present_drain_feedback();
    assert!(
        fb_flush.iter().any(|item| matches!(
            item,
            PresenterFeedback::LayerFallback(r)
                if r.layer == RetainedLayerId(9) && r.reason == FallbackReason::NonRectangularClip
        )),
        "flush scrollport intersecting ancestor top rounded corners must report NonRectangularClip: {fb_flush:?}"
    );
}

#[test]
fn stick_bottom_notch1_up_admits_open_and_virtual_checks_while_failing_closed() {
    use crate::runtime::paint::retained::RetainedOpenArgs;
    use crate::runtime::scroll::bottom::AT_BOTTOM;
    use crate::runtime::scroll::mode::ScrollMode;
    use crate::runtime::scroll::wheel::WheelEase;
    use crate::runtime::types::GlideTo;
    #[allow(unused_imports)]
    use rune_runtime_paint::paint_ext::*;

    let notch = |dy| WheelEvent::new(0.0, dy).at(100.0, 80.0).precise(false).notch(true);
    let open_args = |node_index| RetainedOpenArgs {
        node_index, scale: 1.0,
        r_px: [10.0, 10.0, 210.0, 160.0], r_exact: [10.0, 10.0, 210.0, 160.0],
        clip_px: [0.0, 0.0, 240.0, 190.0], fade: [0.0; 4], fade_origin: [0.0; 4],
        parent_rigid: [0.0; 2], has_rounded_clip: false, is_turned: false, in_cache: false,
        blur: 0.0, lifted: false, isolate: false, layer_depth: 0,
    };

    // 1. Plain `stick_bottom` scrollport with `on_at_bottom_if`.
    fn plain_view(_: &Vec<bool>, _: &mut Cx<Vec<bool>>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(80))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
        let mut list = col()
            .key("plain-stick").absolute(10.0, 10.0).size(200.0, 150.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .on_at_bottom_if(|reports: &mut Vec<bool>, at| { reports.push(at); false });
        for i in 0..32usize {
            list = list.child(el().key(format!("p-{i}")).size(180.0, 28.0)
                .fill(if i % 2 == 0 { CARD_A } else { CARD_B }));
        }
        el().w_full().h_full().fill(BG).child(list.retained_layer(spec))
    }

    let mut rt = Runtime::new(Vec::new(), plain_view, (240.0, 190.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    settle(&mut rt);
    let vi = rt.core().tree.nodes.iter()
        .position(|n| n.key.as_deref() == Some("plain-stick")).expect("plain-stick");
    let id = rt.core().tree.nodes[vi].id;
    let max = rt.core().scroll.scrolls[&id].max;

    assert_eq!(rt.scroll_pinned("plain-stick"), Some(true));
    assert_eq!(rt.state, vec![true]);
    assert!(rt.core().scroll_threshold_blocks_open(vi));
    assert!(!rt.core().viewport_root_observers_clean(vi, None));
    assert!(!rt.core().viewport_allows_passthrough_pose_prearm(id, None));

    // Notch 1 UP leaves `st.offset >= max - AT_BOTTOM` before the ease crosses `AT_BOTTOM`.
    rt.wheel_event(notch(120.0));
    {
        let st = &rt.core().scroll.scrolls[&id];
        let wheel = st.mode.wheel().expect("active upward WheelEase");
        assert!(st.offset >= max - AT_BOTTOM && wheel.target() < max - AT_BOTTOM);
        assert!(!rt.core().scroll_threshold_blocks_open(vi));
        assert!(rt.core().viewport_root_observers_clean(vi, None));
        assert!(rt.core().viewport_allows_passthrough_pose_prearm(id, None));
        assert!(rt.core().viewport_allows_pose_only_scroll_impl(id));
        // Close-time threshold bounds stay anchored to live `st.offset` until it clears `AT_BOTTOM`.
        assert!(rt.core().compute_viewport_threshold_bounds(vi, st).is_err());
    }

    // Crossing below `max - AT_BOTTOM` still delivers `on_at_bottom(false)` and captures cleanly.
    for _ in 0..16 {
        let _ = rt.frame(1.0 / 120.0);
        if rt.core().scroll.scrolls[&id].offset < max - AT_BOTTOM { break; }
    }
    assert!(rt.core().scroll.scrolls[&id].offset < max - AT_BOTTOM);
    assert_eq!(rt.state, vec![true, false]);
    assert!(rt.present_layer_content(RetainedLayerId(80)).is_some());

    // Downward notch, `ends_at_end()`, sub-threshold target, non-finite values, and non-wheel
    // modes must all remain blocked.
    for _ in 0..48 { if !rt.frame(1.0 / 60.0) { break; } }
    let _ = rt.frame(0.6);
    rt.wheel_event(notch(-120.0));
    assert!(rt.core().scroll.scrolls[&id].mode.wheel().is_some_and(|c| c.ends_at_end()));
    assert!(rt.core().scroll_threshold_blocks_open(vi));
    assert!(!rt.core().viewport_root_observers_clean(vi, None));
    assert!(!rt.core().viewport_allows_passthrough_pose_prearm(id, None));

    {
        let st = rt.core_mut().scroll.scrolls.get_mut(&id).unwrap();
        st.offset = max;
        let mut c = WheelEase::new(max, max - 120.0, 1.0, WheelCurve::Chromium);
        c.aimed_at_end(true);
        st.mode = st.mode.to_wheel(c);
    }
    assert_eq!(super::stick_bottom_eval_y(&rt.core().scroll.scrolls[&id]), None);
    assert!(rt.core().scroll_threshold_blocks_open(vi));

    {
        let st = rt.core_mut().scroll.scrolls.get_mut(&id).unwrap();
        st.offset = max;
        st.mode = st.mode.to_wheel(WheelEase::new(max, max - 0.5, 1.0, WheelCurve::Chromium));
    }
    assert!(rt.core().scroll_threshold_blocks_open(vi));

    {
        let st = rt.core_mut().scroll.scrolls.get_mut(&id).unwrap();
        st.offset = max;
        st.mode = st.mode.to_wheel(WheelEase::new(max, max - 120.0, 1.0, WheelCurve::Chromium));
    }
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        assert!(super::stick_bottom_blocks_pose_at(&rt.core().scroll.scrolls[&id], Some(bad)));
        assert!(!rt.core().viewport_root_observers_clean(vi, Some(bad)));
        assert!(!rt.core().viewport_allows_passthrough_pose_prearm(id, Some(bad)));
        rt.core_mut().scroll.scrolls.get_mut(&id).unwrap().max = bad;
        assert!(rt.core().scroll_threshold_blocks_open(vi));
        rt.core_mut().scroll.scrolls.get_mut(&id).unwrap().max = max;
        rt.core_mut().scroll.scrolls.get_mut(&id).unwrap().offset = bad;
        assert!(rt.core().scroll_threshold_blocks_open(vi));
        rt.core_mut().scroll.scrolls.get_mut(&id).unwrap().offset = max;
    }

    let base_mode: ScrollMode = rt.core().scroll.scrolls[&id].mode;
    for mode in [
        base_mode.to_rest(),
        base_mode.to_pinned(),
        base_mode.to_momentum(-200.0),
        base_mode.to_glide(-200.0, GlideTo::Offset(max - 120.0)),
    ] {
        { let st = rt.core_mut().scroll.scrolls.get_mut(&id).unwrap(); st.offset = max; st.mode = mode; }
        assert!(super::stick_bottom_blocks_pose(&rt.core().scroll.scrolls[&id]));
        assert!(rt.core().scroll_threshold_blocks_open(vi));
        assert!(!rt.core().viewport_root_observers_clean(vi, None));
    }

    // 2. Virtualized `stick_bottom` scrollport.
    fn virt_view(_: &(), _: &mut Cx<()>) -> El {
        let list = col().key("vchat-list").w_full().growth(GrowthSpec::default()).virtual_rows(
            80, 30.0,
            |_: &(), i| format!("vm-{i}").into(),
            |_: &(), i| el().key(format!("vm-{i}")).size(180.0, 30.0)
                .fill(if i % 2 == 0 { CARD_A } else { CARD_B }),
        );
        let spec = RetainedLayerSpec::new(RetainedLayerId(81))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
        el().w_full().h_full().fill(BG).child(
            col().key("vchat-stick").absolute(10.0, 10.0).size(200.0, 150.0)
                .scroll(ScrollSpec { stick_bottom: true }).child(list).retained_layer(spec),
        )
    }

    let mut rt_v = Runtime::new((), virt_view, (240.0, 190.0), Env::new(true, 1.0));
    rt_v.set_system_reduced_motion(false);
    let _ = rt_v.frame(0.0);
    for _ in 0..32 { if !rt_v.frame(1.0 / 120.0) { break; } }
    let v_vi = rt_v.core().tree.nodes.iter()
        .position(|n| n.key.as_deref() == Some("vchat-stick")).expect("vchat-stick");
    let v_id = rt_v.core().tree.nodes[v_vi].id;
    let v_max = rt_v.core().scroll.scrolls[&v_id].max;

    assert_eq!(rt_v.scroll_pinned("vchat-stick"), Some(true));
    assert!(rt_v.core().eligible_virtual_list_for_viewport(v_vi).is_err());
    assert!(rt_v.core().scroll_threshold_blocks_open(v_vi));
    assert!(rt_v.core().detect_subtree_traits(v_vi, open_args(v_vi)).1);

    rt_v.wheel_event(notch(120.0));
    {
        let st = &rt_v.core().scroll.scrolls[&v_id];
        assert!(st.offset >= v_max - AT_BOTTOM);
        assert!(st.mode.wheel().expect("active virtual WheelEase").target() < v_max - AT_BOTTOM);
    }
    assert!(matches!(rt_v.core().eligible_virtual_list_for_viewport(v_vi), Ok(Some(_))));
    assert!(!rt_v.core().scroll_threshold_blocks_open(v_vi));
    assert!(!rt_v.core().detect_subtree_traits(v_vi, open_args(v_vi)).1);

    {
        let st = rt_v.core_mut().scroll.scrolls.get_mut(&v_id).unwrap();
        let mut c = WheelEase::new(v_max, v_max - 120.0, 1.0, WheelCurve::Chromium);
        c.aimed_at_end(true);
        st.mode = st.mode.to_wheel(c);
    }
    assert!(rt_v.core().eligible_virtual_list_for_viewport(v_vi).is_err());
    {
        let st = rt_v.core_mut().scroll.scrolls.get_mut(&v_id).unwrap();
        st.mode = st.mode.to_wheel(WheelEase::new(v_max, v_max - 120.0, 1.0, WheelCurve::Chromium));
        st.max = f64::NAN;
    }
    assert!(rt_v.core().eligible_virtual_list_for_viewport(v_vi).is_err());
    {
        let st = rt_v.core_mut().scroll.scrolls.get_mut(&v_id).unwrap();
        st.max = v_max;
        st.offset = v_max;
        st.mode = st.mode.to_rest();
    }
    assert!(rt_v.core().eligible_virtual_list_for_viewport(v_vi).is_err());
}
