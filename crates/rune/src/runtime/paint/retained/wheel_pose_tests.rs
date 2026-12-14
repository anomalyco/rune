//! Regression tests for non-virtual logical threshold anchoring, `O(1)` IEEE-754 `f64`
//! `far_from_bottom` cut calculation, same-gesture re-arm across `false`-returning observers,
//! `WheelEase` gate/late-failure rollback precision, hidden/fractional-DPI `drawn_rect_into`, and
//! straddling translucent rounded-clip layer composition + headless GPU parity.

use std::cell::Cell;
use std::rc::Rc;

use crate::present::{
    PopulatedRange, PoseRejectReason, RetainedLayerId, RetainedLayerSpec, ScrollConfig,
};
use crate::{Color, Cx, El, Env, GesturePhase, Live, Runtime, ScrollSpec, WheelEvent, col, el};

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
    for _ in 0..16 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
}
#[test]
fn non_virtual_79_7_logical_threshold_o1_far_cut_same_gesture_rearm_and_wheel_rollback() {
    // 1. `far_from_bottom_offset_cut` solves `1024.0001220703125 - y > 1024.0` in exact `O(1)`
    //    without an 8,388,608-step `f64` ULP walk.
    let m = 1024.0001220703125_f64;
    let t = 1024.0_f64;
    let cut = super::drawn_rects::far_from_bottom_offset_cut(m, t);
    assert!(
        m - cut.next_down() > t,
        "every y < cut must satisfy m - y > t"
    );
    assert!(m - cut <= t, "y == cut must satisfy m - y <= t");

    // 2. Non-virtual scroller at logical `st.offset = 79.7` whose snapped `base_scroll_offset.y`
    //    is `80.0` with `on_near_top_if(80.0)` returning `false`.
    struct NonVirtState {
        views: Rc<Cell<u64>>,
        near_events: Vec<bool>,
    }

    fn non_virt_view(s: &NonVirtState, _: &mut Cx<NonVirtState>) -> El {
        s.views.set(s.views.get() + 1);
        let rows = (0..24usize).map(|i| {
            el().key(format!("nv-{i}"))
                .size(180.0, 28.0)
                .fill(if i % 2 == 0 { CARD_A } else { CARD_B })
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(11)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 720.0),
            0.0,
        ));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("nv-scroll")
                .absolute(10.0, 10.0)
                .size(200.0, 150.0)
                .scroll(ScrollSpec {
                    stick_bottom: false,
                })
                .on_near_top_if(80.0, |st: &mut NonVirtState, near| {
                    st.near_events.push(near);
                    false
                })
                .children(rows)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(
        NonVirtState {
            views: Rc::new(Cell::new(0)),
            near_events: Vec::new(),
        },
        non_virt_view,
        (240.0, 190.0),
        Env::new(true, 1.0),
    );
    // Frame 0 queues initial `Action::NearTop(true)`: `has_pending_input()` / `stale()` is true!
    let _ = rt.frame(0.0);
    assert!(rt.core().has_pending_input() && rt.core().stale());
    let _ = rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.near_events, vec![true]);

    // Scroll precisely to logical `79.7` (snaps `base_scroll_offset.y` to `80.0` at 1.0x DPI).
    rt.wheel_event(
        WheelEvent::new(0.0, -79.7)
            .at(100.0, 80.0)
            .phase(GesturePhase::Began)
            .precise(true)
            .notch(false),
    );
    settle(&mut rt);
    let content = rt.present_layer_content(RetainedLayerId(11)).unwrap();
    assert!(content.virtual_window.is_none(), "non-virtual scroller");
    assert_eq!(
        content.base_scroll_offset.y, 80.0,
        "snapped base_scroll_offset is 80.0"
    );
    assert_eq!(content.painted_coverage.threshold_bounds.max_pt, 80.0);
    assert!(!content.painted_coverage.threshold_bounds.max_inclusive);

    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("non-virtual scroller at logical 79.7 must arm on (-inf, 80.0)");
    let views0 = rt.state.views.get();

    // `79.7 -> 79.9` stays `< 80.0` and steps cleanly in `PoseOnly`.
    rt.wheel_event(
        WheelEvent::new(0.0, -0.2)
            .at(100.0, 80.0)
            .phase(GesturePhase::Moved)
            .precise(true)
            .notch(false),
    );
    let _ = rt
        .present_step_pose_headless([240, 190])
        .expect("79.9 < 80.0 must step PoseOnly");
    assert_eq!(rt.state.near_events, vec![true]);

    // `79.9 -> 80.2` crosses `80.0`: must reject via `OutsidePaintedCoverage` and arm re-arm!
    rt.wheel_event(
        WheelEvent::new(0.0, -0.3)
            .at(100.0, 80.0)
            .phase(GesturePhase::Moved)
            .precise(true)
            .notch(false),
    );
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "threshold crossing on non-virtual scroller must request same-gesture re-arm"
    );

    // Frame A paints at `80.2` and queues `Action::NearTop(false)`: `wants_pending_pose_arm()`
    // waits while `Action::NearTop` is queued without burning `last_arm_attempted_rev`!
    let _ = rt.frame(1.0 / 120.0);
    assert!(rt.core().has_pending_input() && rt.core().stale());
    assert!(!rt.core().wants_pending_pose_arm());
    let rev_after_a = rt
        .core()
        .paint
        .present
        .as_deref()
        .unwrap()
        .base_stream_rev();

    // Frame B drains `Action::NearTop(false)` (returning `false` -> 0 rebuilds, same `base_stream_rev`):
    // `wants_pending_pose_arm()` becomes `true` so unchanged-frame host skip does not lock out arming!
    let _ = rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.near_events, vec![true, false]);
    assert_eq!(rt.state.views.get(), views0, "0 view rebuilds");
    assert_eq!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .base_stream_rev(),
        rev_after_a
    );
    assert!(rt.core().wants_pending_pose_arm());
    let _ = rt.present_arm_pose_headless([240, 190]).expect(
        "must re-arm on [80.0, +inf) on same base_stream_rev after false-returning observer",
    );

    // 3. Active `WheelEase` hitting read-only preflight `OutsidePaintedCoverage` at host gate
    //    records `OutsidePaintedCoverage` once and requests same-gesture re-arm; late
    //    `step_retained_pose_only` failure rolls back exact presenter delta without double-counting.
    rt.wheel_event(WheelEvent::new(0.0, 0.0).at(100.0, 80.0).phase(GesturePhase::Ended).precise(true));
    let _ = rt.frame(0.6);
    if rt.core().paint.present.as_deref().is_some_and(|p| p.armed_pose_layer().is_none()) {
        let _ = rt.present_arm_pose_headless([240, 190]).unwrap();
    }
    rt.wheel_event(
        WheelEvent::new(0.0, 360.0)
            .at(110.0, 90.0)
            .precise(false)
            .notch(true),
    );
    if rt.core().can_pose_only_frame().is_ok() {
        // Bezier `WheelCurve::Chromium` consumes its fresh frame with zero displacement before
        // stepping on the next tick; advance past that fresh tick so preflight observes motion.
        let _ = rt.present_step_pose_headless([240, 190]).unwrap();
    }
    let preflight = rt.core().can_pose_only_frame();
    assert_eq!(preflight, Err(PoseRejectReason::OutsidePaintedCoverage));
    let rej0 = rt
        .present_pose_telemetry()
        .rejection_count(PoseRejectReason::OutsidePaintedCoverage);
    rt.core_mut()
        .record_pose_gate_rejection(false, false, preflight, false, false);
    assert_eq!(
        rt.present_pose_telemetry()
            .rejection_count(PoseRejectReason::OutsidePaintedCoverage),
        rej0 + 1,
        "gate rejection on active WheelEase must record OutsidePaintedCoverage once"
    );
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "gate OutsidePaintedCoverage on active WheelEase must arm same-gesture re-arm"
    );
    settle(&mut rt);

    // Late `AtlasOrBindingChanged` inside `step_retained_pose_only` rolls back exact presenter
    // offset and records `AtlasOrBindingChanged` once (zero double-counting).
    let _ = rt.present_arm_pose_headless([240, 190]).unwrap();
    let before_y = rt
        .present_latest_frame()
        .unwrap()
        .layer(RetainedLayerId(11))
        .unwrap()
        .scroll_offset
        .y;
    rt.wheel_event(
        WheelEvent::new(0.0, 12.0)
            .at(100.0, 80.0)
            .precise(false)
            .notch(true),
    );
    let atlas_rej0 = rt
        .present_pose_telemetry()
        .rejection_count(PoseRejectReason::AtlasOrBindingChanged);
    assert_eq!(
        rt.core_mut().step_retained_pose_only([240, 190], 999, 1),
        Err(PoseRejectReason::AtlasOrBindingChanged)
    );
    assert_eq!(
        rt.present_pose_telemetry()
            .rejection_count(PoseRejectReason::AtlasOrBindingChanged),
        atlas_rej0 + 1,
        "late rollback must not double-count rejection telemetry"
    );
    let after_rollback_y = rt
        .present_latest_frame()
        .unwrap()
        .layer(RetainedLayerId(11))
        .unwrap()
        .scroll_offset
        .y;
    assert!(
        (after_rollback_y - before_y).abs() <= 1e-5,
        "WheelEase rollback must restore exact presenter scroll_offset ({before_y} vs {after_rollback_y})"
    );
}

#[test]
fn drawn_rect_into_skips_hidden_matches_fractional_dpi_and_straddling_rounded_opacity_card_matches_gpu()
 {
    struct HiddenDrawnState {
        visible_rect: Live<[f32; 4]>,
        hidden_rect: Live<[f32; 4]>,
    }

    fn hidden_drawn_view(s: &HiddenDrawnState, _: &mut Cx<HiddenDrawnState>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(12)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 500.0),
            0.0,
        ));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("hd-scroll")
                .absolute(10.0, 12.0)
                .size(180.0, 140.0)
                .scroll(ScrollSpec::default())
                .child(
                    el().key("vis-row")
                        .size(160.0, 30.0)
                        .fill(CARD_A)
                        .drawn_rect_into(&s.visible_rect),
                )
                .child(
                    el().key("hid-row")
                        .size(160.0, 30.0)
                        .hidden(true)
                        .drawn_rect_into(&s.hidden_rect),
                )
                .child(el().size(160.0, 360.0).fill(CARD_B))
                .retained_layer(spec),
        )
    }

    // 1.5x fractional DPI: settled scroll offset `20.3` snaps to `(20.3 * 1.5).round() / 1.5 = 30.0 / 1.5 = 20.0`,
    // and hidden node stays `[0.0; 4]` across `PoseOnly` and `reconcile_retired_pose_frame()`.
    let mut rt = Runtime::new(
        HiddenDrawnState {
            visible_rect: Live::new([0.0; 4]),
            hidden_rect: Live::new([0.0; 4]),
        },
        hidden_drawn_view,
        (220.0, 180.0),
        Env::new(true, 1.5),
    );
    settle(&mut rt);
    let vis0 = rt.state.visible_rect.get();
    assert_eq!(rt.state.hidden_rect.get(), [0.0; 4]);

    let _ = rt.present_arm_pose_headless([330, 270]).unwrap();
    rt.wheel_event(WheelEvent::new(0.0, -20.3).at(80.0, 80.0).precise(true));
    let _ = rt.present_step_pose_headless([330, 270]).unwrap();
    assert_eq!(
        rt.state.hidden_rect.get(),
        [0.0; 4],
        "hidden descendant drawn_rect_into must remain [0.0; 4] across PoseOnly"
    );
    let expected_snapped_dy = (-20.3_f32 * 1.5).round() / 1.5;
    assert!(
        (rt.state.visible_rect.get()[1] - (vis0[1] + expected_snapped_dy)).abs() <= 1e-4,
        "settled 1.5x drawn_rect_into must match rendered device-pixel rounding"
    );

    rt.core_mut().reconcile_retired_pose_frame();
    assert_eq!(rt.state.hidden_rect.get(), [0.0; 4]);
    assert!((rt.state.visible_rect.get()[1] - (vis0[1] + expected_snapped_dy)).abs() <= 1e-4);

    // Translucent rounded-clipped card (`.radius(8.0).clip_rounded(8.0).opacity(0.5)`) straddling
    // `outer_clip_px`: balanced `Kind::Layer` scopes under CPU composition + headless GPU parity.
    fn translucent_round_view(with_retained: &bool, _: &mut Cx<bool>) -> El {
        let cards = (0..8usize).map(|i| {
            el().key(format!("tr-card-{i}"))
                .size(160.0, 44.0)
                .fill(CARD_A)
                .radius(8.0)
                .clip_rounded(8.0)
                .opacity(0.5)
                .child(el().size(120.0, 24.0).fill(Color::WHITE))
        });
        let mut sc = col()
            .key("tr-scroll")
            .absolute(20.0, 20.0)
            .size(180.0, 120.0)
            .scroll(ScrollSpec::default())
            .gap(6.0)
            .children(cards);
        if *with_retained {
            sc = sc.retained_layer(RetainedLayerSpec::new(RetainedLayerId(13)).with_scroll(
                ScrollConfig::vertical(PopulatedRange::vertical(0.0, 450.0), 0.0),
            ));
        }
        el().w_full().h_full().fill(BG).child(sc)
    }

    let mut ret_rt = Runtime::new(
        true,
        translucent_round_view,
        (220.0, 160.0),
        Env::new(true, 1.0),
    );
    let mut ref_rt = Runtime::new(
        false,
        translucent_round_view,
        (220.0, 160.0),
        Env::new(true, 1.0),
    );
    settle(&mut ret_rt);
    settle(&mut ref_rt);
    // Scroll 14 pt so `tr-card-0` (`44 pt` tall with `8 pt` rounded corners + `0.5` opacity)
    // straddles the top edge of `outer_clip_px` (`y = 20.0`).
    ret_rt.wheel_event(WheelEvent::new(0.0, -14.0).at(80.0, 60.0).precise(true));
    ref_rt.wheel_event(WheelEvent::new(0.0, -14.0).at(80.0, 60.0).precise(true));
    settle(&mut ret_rt);
    settle(&mut ref_rt);

    let mut depth = 0i32;
    for inst in &ret_rt.instances {
        match inst.kind() {
            Some(rune_paint::Kind::Layer) => depth += 1,
            Some(rune_paint::Kind::LayerEnd) => {
                depth -= 1;
                assert!(depth >= 0, "unmatched Kind::LayerEnd in composed stream");
            }
            _ => {}
        }
    }
    assert_eq!(depth, 0, "composed Kind::Layer scopes must stay balanced");

    #[cfg(not(target_arch = "wasm32"))]
    if let Some(gpu) = crate::render::Gpu::test_headless() {
        let mut r_ret = crate::render::Renderer::new(&gpu.device, crate::render::OFFSCREEN_FORMAT);
        let mut r_ref = crate::render::Renderer::new(&gpu.device, crate::render::OFFSCREEN_FORMAT);
        let t_ret = crate::render::Offscreen::new(&gpu.device, 220, 160);
        let t_ref = crate::render::Offscreen::new(&gpu.device, 220, 160);
        r_ret.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &t_ret, &mut ret_rt);
        r_ref.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &t_ref, &mut ref_rt);
        let px_ret = t_ret.read(&gpu.device);
        let px_ref = t_ref.read(&gpu.device);
        let max_diff = px_ret
            .iter()
            .zip(&px_ref)
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        assert!(
            max_diff <= 1,
            "straddling .radius(8).clip_rounded(8).opacity(0.5) card must match plain GPU render (max_diff={max_diff})"
        );
    }
}
#[test]
fn cx_zoom_125_wheel_ease_and_pose_only_match_device_pixel_grid() {
    fn zoomed_view(_: &(), cx: &mut Cx<()>) -> El {
        cx.zoom(1.25);
        let v_rows = (0..24usize).map(|i| {
            el().key(format!("zr-{i}"))
                .size(140.0, 28.0)
                .fill(if i % 2 == 0 { CARD_A } else { CARD_B })
        });
        let h_cols = (0..20usize).map(|i| {
            el().key(format!("zc-{i}"))
                .size(40.0, 24.0)
                .fill(if i % 2 == 0 { CARD_A } else { CARD_B })
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(14)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 720.0),
            0.0,
        ));
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                col()
                    .key("zoom-scroll")
                    .absolute(8.0, 8.0)
                    .size(160.0, 100.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .children(v_rows)
                    .retained_layer(spec),
            )
            .child(
                crate::el::row()
                    .key("zoom-scroll-x")
                    .absolute(8.0, 116.0)
                    .size(160.0, 32.0)
                    .scroll_x()
                    .children(h_cols),
            )
    }

    let mut rt_pose = Runtime::new((), zoomed_view, (240.0, 200.0), Env::new(true, 1.0));
    let mut rt_ref = Runtime::new((), zoomed_view, (240.0, 200.0), Env::new(true, 1.0));
    rt_pose.set_wheel_glide(true);
    rt_ref.set_wheel_glide(true);
    settle(&mut rt_pose);
    settle(&mut rt_ref);

    assert_eq!(rt_pose.zoom(), 1.25);
    assert_eq!(rt_pose.env().scale, 1.25);
    assert_eq!(rt_ref.env().scale, 1.25);

    // Arm PoseOnly at physical surface size `[240, 200]` (`192x160` view pt * `1.25` scale).
    let _ = rt_pose
        .present_arm_pose_headless([240, 200])
        .expect("zoomed 1.25x scrollport must arm PoseOnly");

    // 37.0 view pt snaps to `round(37.0 * 1.25) / 1.25 = 36.8` (vs buggy zoom^2 `1.5625` -> `37.12`).
    let notch_y = WheelEvent::new(0.0, -37.0)
        .at(80.0, 50.0)
        .precise(false)
        .notch(true);
    rt_pose.wheel_event(notch_y);
    rt_ref.wheel_event(notch_y);

    let mut pose_steps = 0usize;
    let mut settled_pose = false;
    for _ in 0..64 {
        let _ = rt_pose
            .present_step_pose_headless([240, 200])
            .expect("WheelEase under Cx::zoom(1.25) must stay on PoseOnly");
        pose_steps += 1;
        let _ = rt_ref.frame(crate::frame::clock::RESUME_STEP);
        let pose_y = rt_pose.scroll_offset_f64("zoom-scroll").unwrap().1;
        let ref_y = rt_ref.scroll_offset_f64("zoom-scroll").unwrap().1;
        assert!(
            (pose_y - ref_y).abs() <= 1e-4,
            "PoseOnly and step_scroll must match at step {pose_steps} under Cx::zoom(1.25): pose={pose_y} ref={ref_y}"
        );
        let pres_y = rt_pose
            .present_latest_frame()
            .unwrap()
            .layer(RetainedLayerId(14))
            .unwrap()
            .scroll_offset
            .y;
        assert!(
            (f64::from(pres_y) - pose_y).abs() <= 1e-4,
            "presenter scroll_offset must stay synchronized at 1.25x zoom: pres={pres_y} pose={pose_y}"
        );
        if !rt_pose
            .core()
            .scroll
            .scrolls
            .values()
            .any(|st| st.mode.wheel().is_some())
        {
            settled_pose = true;
            break;
        }
    }
    assert!(pose_steps > 1 && settled_pose, "WheelEase must glide and settle cleanly on PoseOnly");

    let expected = (37.0_f64 * 1.25).round() / 1.25;
    let final_pose_y = rt_pose.scroll_offset_f64("zoom-scroll").unwrap().1;
    let final_ref_y = rt_ref.scroll_offset_f64("zoom-scroll").unwrap().1;
    assert!(
        (final_pose_y - expected).abs() <= 1e-5,
        "vertical WheelEase must snap to 1.25x device-pixel grid ({expected}), got {final_pose_y}"
    );
    assert!(
        (final_ref_y - expected).abs() <= 1e-5,
        "reference vertical WheelEase must snap to 1.25x grid ({expected}), got {final_ref_y}"
    );

    // Horizontal WheelEase (`scroll/x.rs` + `scroll/x/overflow.rs`) must also snap to 1.25x, not zoom^2.
    rt_ref.wheel_event(
        WheelEvent::new(-37.0, 0.0)
            .at(80.0, 130.0)
            .precise(false)
            .notch(true),
    );
    for _ in 0..64 {
        if !rt_ref.frame(crate::frame::clock::RESUME_STEP) {
            break;
        }
    }
    let final_x = rt_ref.scroll_offset_f64("zoom-scroll-x").unwrap().0;
    assert!(
        (final_x - expected).abs() <= 1e-5,
        "horizontal WheelEase must snap to 1.25x device-pixel grid ({expected}), got {final_x}"
    );
}

#[test]
fn horizontal_inner_scroller_admits_vertical_pose_preserves_upload_prefix_loop_step_and_dedups_gate()
{
    fn view(tick: &u32, _: &mut Cx<u32>) -> El {
        let mut prefix = col().key("prefix").w_full();
        for i in 0..72usize {
            prefix = prefix.child(
                el().key(format!("p-{i}"))
                    .size(200.0, 2.0)
                    .fill(if i % 2 == 0 { CARD_A } else { CARD_B }),
            );
        }
        let list = col()
            .key("vlist")
            .w_full()
            .growth(crate::GrowthSpec::default())
            .virtual_rows(
                40,
                32.0,
                |_: &u32, i| format!("vr-{i}").into(),
                |_: &u32, i| {
                    let inner = col()
                        .key(format!("code-{i}"))
                        .w(180.0)
                        .h(24.0)
                        .scroll_x()
                        .scroll_edge_fade(24.0)
                        .child(el().size(480.0, 24.0).fill(CARD_A));
                    let mut row_el = col().key(format!("r-{i}")).size(180.0, 32.0).child(inner);
                    if i == 0 {
                        row_el = row_el.child(
                            el().key("spin")
                                .size(6.0, 6.0)
                                .fill(CARD_B)
                                .a11y_hidden()
                                .cycle(crate::Cycle {
                                    period: 1.0,
                                    phase: 0.0,
                                    stops: &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)],
                                    still: 0.5,
                                    fps: crate::Cycle::DISPLAY_RATE,
                                }),
                        );
                    }
                    row_el
                },
            );
        let spec = RetainedLayerSpec::new(RetainedLayerId(41))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
        el().w_full()
            .h_full()
            .fill(BG)
            .child(prefix)
            .child(
                col()
                    .key("vscroll")
                    .absolute(10.0, 10.0)
                    .size(200.0, 150.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .child(list)
                    .retained_layer(spec),
            )
            .child(
                el().key("tail")
                    .absolute(10.0, 165.0)
                    .size(16.0 + (*tick as f32), 10.0)
                    .fill(CARD_A),
            )
    }

    let mut rt = Runtime::new(0u32, view, (240.0, 190.0), Env::new(true, 1.0));
    settle(&mut rt);

    // 1. Horizontal `.scroll_x()` inside vertical `virtual_rows` must NOT block PoseOnly.
    assert!(
        rt.present_layer_content(RetainedLayerId(41)).is_some(),
        "horizontal inner scroller inside vertical virtual_rows must stay Eligible"
    );

    // 2. Stationary Direct retained layer preserves `upload_prefix_proof` over the unshifted prefix.
    rt.update(|t, tx| {
        *t += 1;
        tx.instant();
    });
    let _ = rt.frame(1.0 / 60.0);
    let proof = rt
        .core()
        .upload_prefix_proof(false)
        .expect("stationary retained layer must preserve upload_prefix_proof");
    assert!(
        proof.prefix_len >= 64,
        "unshifted base prefix must certify >= 64 instances, got {}",
        proof.prefix_len
    );

    // 3. `loop_step` patches in-place inside a stationary Direct retained layer and mirrors into
    //    `content.instances` instead of aborting with `retained present`.
    rt.wall_start = Some(crate::time::now());
    let _ = rt.frame(0.0);
    rt.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(0.25));
    let patched = rt
        .core_mut()
        .loop_step(1.0 / 20.0)
        .expect("stationary Direct retained layer must allow loop_step inside layer");
    assert!(!patched.is_empty());

    // 4. Duplicate `NoArmedLayer` gate logging on `wheel_only` frames is suppressed.
    rt.wall_start = None;
    rt.wheel_event(
        WheelEvent::new(0.0, -16.0)
            .at(100.0, 80.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    let no_armed_after_wheel = rt
        .present_pose_telemetry()
        .rejection_count(PoseRejectReason::NoArmedLayer);
    assert_eq!(no_armed_after_wheel, 1);
    rt.core_mut().record_pose_gate_rejection(
        true,
        false,
        Err(PoseRejectReason::NoArmedLayer),
        false,
        false,
    );
    assert_eq!(
        rt.present_pose_telemetry()
            .rejection_count(PoseRejectReason::NoArmedLayer),
        no_armed_after_wheel,
        "wheel_only gate must not double-count NoArmedLayer already logged by route_wheel_*"
    );

    // 5. After arming, vertical PoseOnly succeeds even with horizontal `.scroll_x().scroll_edge_fade(24.0)`.
    let _ = rt.frame(1.0 / 60.0);
    let _ = rt
        .present_arm_pose_headless([240, 190])
        .expect("vertical virtual_rows with horizontal .scroll_x().scroll_edge_fade() must arm PoseOnly");

    // 6. An invisible (`opacity == 0.0`) retained layer containing a cycle must refuse `loop_step`
    //    instead of patching unrelated base instances when `bridge.shifts` is empty.
    fn hidden_retained_view(_: &(), _: &mut Cx<()>) -> El {
        el().w_full()
            .h_full()
            .fill(BG)
            .child(el().key("base-a").size(40.0, 40.0).fill(CARD_A))
            .child(
                el().key("hidden-ret")
                    .size(40.0, 40.0)
                    .fill(CARD_B)
                    .child(
                        el().key("hidden-spin")
                            .size(8.0, 8.0)
                            .fill(CARD_A)
                            .a11y_hidden()
                            .cycle(crate::Cycle {
                                period: 1.0,
                                phase: 0.0,
                                stops: &[(0.0, 0.2), (0.5, 1.0), (1.0, 0.2)],
                                still: 0.5,
                                fps: crate::Cycle::DISPLAY_RATE,
                            }),
                    )
                    .retained_layer(
                        RetainedLayerSpec::new(RetainedLayerId(42)).with_opacity(0.0),
                    ),
            )
            .child(el().key("base-b").size(40.0, 40.0).fill(CARD_B))
    }
    let mut rt_hidden = Runtime::new((), hidden_retained_view, (200.0, 120.0), Env::new(true, 1.0));
    rt_hidden.wall_start = Some(crate::time::now());
    let _ = rt_hidden.frame(0.0);
    rt_hidden.wall_start = Some(crate::time::now() - std::time::Duration::from_secs_f64(0.25));
    assert_eq!(
        rt_hidden.core_mut().loop_step(1.0 / 20.0),
        Err("retained present"),
        "invisible retained layer with captured cycle must fail closed on loop_step"
    );
}

#[test]
fn notch1_up_from_stick_bottom_requests_lazy_pose_arm_immediately() {
    fn chat_view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .key("transcript")
            .w_full()
            .growth(crate::GrowthSpec::default())
            .virtual_rows(
                80,
                30.0,
                |_: &(), i| format!("msg-{i}").into(),
                |_: &(), i| {
                    el().key(format!("msg-{i}"))
                        .size(180.0, 30.0)
                        .fill(if i % 2 == 0 { CARD_A } else { CARD_B })
                },
            );
        let spec = RetainedLayerSpec::new(RetainedLayerId(51))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("chat-scroll")
                .absolute(10.0, 10.0)
                .size(200.0, 150.0)
                .scroll(ScrollSpec { stick_bottom: true })
                .child(list)
                .retained_layer(spec),
        )
    }

    // 1. Stationary pinned `stick_bottom` viewport routes to pass-through (`!has_active_layers()`)
    //    and Notch 1 UP immediately requests `lazy_pose_arm` against target `aim_y`.
    let mut rt = Runtime::new((), chat_view, (240.0, 190.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert_eq!(rt.scroll_pinned("chat-scroll"), Some(true));
    assert!(
        rt.present_layer_content(RetainedLayerId(51)).is_none(),
        "stationary pinned stick_bottom viewport must route to pass-through",
    );
    let b = rt.core().paint.present.as_deref().unwrap();
    assert!(!b.has_active_layers() && b.armed_pose_layer().is_none() && !b.wants_lazy_pose_arm());

    rt.wheel_event(
        WheelEvent::new(0.0, 120.0)
            .at(100.0, 80.0)
            .precise(false)
            .notch(true),
    );
    assert_eq!(rt.scroll_pinned("chat-scroll"), Some(false));
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "passthrough Notch 1 UP from stick_bottom must request lazy_pose_arm against aim_y",
    );

    // 2. Active unarmed retained layer (`bridge.has_active_layers()`) pinned at `stick_bottom`:
    //    Notch 1 UP evaluates target `aim_offset` and requests `lazy_pose_arm` immediately.
    let mut rt_act = Runtime::new((), chat_view, (240.0, 190.0), Env::new(true, 1.0));
    settle(&mut rt_act);
    rt_act.wheel_event(
        WheelEvent::new(0.0, 120.0)
            .at(100.0, 80.0)
            .precise(true)
            .notch(false),
    );
    settle(&mut rt_act);
    assert!(
        rt_act.present_layer_content(RetainedLayerId(51)).is_some(),
        "detached stick_bottom viewport must capture active retained layer",
    );
    let chat_id = rt_act
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("chat-scroll"))
        .expect("chat-scroll")
        .id;
    {
        let st = rt_act.core_mut().scroll.scrolls.get_mut(&chat_id).unwrap();
        st.offset = st.max;
        st.pin();
    }
    rt_act
        .core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .clear_lazy_pose_arm();
    assert_eq!(rt_act.scroll_pinned("chat-scroll"), Some(true));
    let ba = rt_act.core().paint.present.as_deref().unwrap();
    assert!(ba.has_active_layers() && ba.armed_pose_layer().is_none() && !ba.wants_lazy_pose_arm());
    rt_act.wheel_event(
        WheelEvent::new(0.0, 120.0)
            .at(100.0, 80.0)
            .precise(false)
            .notch(true),
    );
    assert_eq!(rt_act.scroll_pinned("chat-scroll"), Some(false));
    assert!(
        rt_act
            .core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "active-layer Notch 1 UP from stick_bottom must request lazy_pose_arm before st.offset steps",
    );
}

#[test]
fn non_retained_viewport_wheel_does_not_record_no_armed_layer_or_wheel_frame() {
    fn split_view(_: &(), _: &mut Cx<()>) -> El {
        let sidebar_rows = (0..24usize).map(|i| {
            el().key(format!("sb-{i}"))
                .size(90.0, 28.0)
                .fill(if i % 2 == 0 { CARD_A } else { CARD_B })
        });
        let main_rows = (0..24usize).map(|i| {
            el().key(format!("mn-{i}"))
                .size(90.0, 28.0)
                .fill(if i % 2 == 0 { CARD_B } else { CARD_A })
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(52)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 720.0),
            0.0,
        ));
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                col()
                    .key("sidebar")
                    .absolute(10.0, 10.0)
                    .size(100.0, 150.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .children(sidebar_rows),
            )
            .child(
                col()
                    .key("main")
                    .absolute(120.0, 10.0)
                    .size(100.0, 150.0)
                    .scroll(ScrollSpec {
                        stick_bottom: false,
                    })
                    .children(main_rows)
                    .retained_layer(spec),
            )
    }

    let mut rt = Runtime::new((), split_view, (240.0, 190.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(rt.present_layer_content(RetainedLayerId(52)).is_some());
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .armed_pose_layer()
            .is_none()
    );

    let tel0 = rt.present_pose_telemetry();

    // Scrolling the non-retained sidebar (both notched and precise wheel) must not attribute
    // `wheel_frames_total` or `PoseRejectReason::NoArmedLayer` to the unarmed retained layer.
    rt.wheel_event(
        WheelEvent::new(0.0, -40.0)
            .at(60.0, 80.0)
            .precise(false)
            .notch(true),
    );
    rt.wheel_event(
        WheelEvent::new(0.0, -16.0)
            .at(60.0, 80.0)
            .phase(GesturePhase::Began)
            .precise(true)
            .notch(false),
    );
    let tel_after_sidebar = rt.present_pose_telemetry();
    assert_eq!(
        tel_after_sidebar.wheel_frames_total, tel0.wheel_frames_total,
        "non-retained sidebar wheel must not increment wheel_frames_total",
    );
    assert_eq!(
        tel_after_sidebar.rejection_count(PoseRejectReason::NoArmedLayer),
        tel0.rejection_count(PoseRejectReason::NoArmedLayer),
        "non-retained sidebar wheel must not record PoseRejectReason::NoArmedLayer",
    );
    assert!(
        !rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
    );

    // Scrolling the retained main viewport still records `NoArmedLayer` once and requests arming.
    rt.wheel_event(
        WheelEvent::new(0.0, -16.0)
            .at(170.0, 80.0)
            .phase(GesturePhase::Began)
            .precise(true)
            .notch(false),
    );
    let tel_after_main = rt.present_pose_telemetry();
    assert_eq!(tel_after_main.wheel_frames_total, tel0.wheel_frames_total + 1);
    assert_eq!(
        tel_after_main.rejection_count(PoseRejectReason::NoArmedLayer),
        tel0.rejection_count(PoseRejectReason::NoArmedLayer) + 1,
    );
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
    );
}
