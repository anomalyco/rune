//! Unit tests for single settled vertical `virtual_rows` `PoseOnly` scrolling, `O(1)`
//! [`crate::present::VirtualWindowCertificate`] admission, clean non-replaying refill handoff,
//! multi-frame budgeted fill settlement, `on_visible_rows` boundary preservation, and fail-closed
//! rejection of unsupported virtualized configurations.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use std::cell::Cell;
use std::ops::Range;
use std::rc::Rc;

use crate::present::{
    PopulatedRange, PoseFastPathState, PoseRejectReason, RetainedLayerId, RetainedLayerSpec,
    ScrollConfig,
};
use crate::{
    Color, Cx, El, Env, GesturePhase, GrowthSpec, Runtime, ScrollSpec, TextEdit, TextStyle,
    WheelEvent, col, el, row, text, text_input,
};

pub(super) const WIN_BG: Color = Color {
    r: 0.06,
    g: 0.08,
    b: 0.11,
    a: 1.0,
};
pub(super) const SCROLLER_BG: Color = Color {
    r: 0.12,
    g: 0.16,
    b: 0.23,
    a: 1.0,
};
pub(super) const SCROLLER_BORDER: Color = Color {
    r: 0.84,
    g: 0.66,
    b: 0.24,
    a: 1.0,
};
pub(super) const BAND_A: Color = Color {
    r: 0.20,
    g: 0.34,
    b: 0.54,
    a: 1.0,
};
pub(super) const BAND_B: Color = Color {
    r: 0.25,
    g: 0.44,
    b: 0.36,
    a: 1.0,
};
pub(super) const ACCENT: Color = Color {
    r: 0.88,
    g: 0.36,
    b: 0.32,
    a: 1.0,
};

pub(super) fn scroll_y_of<S: 'static>(rt: &Runtime<S>, key: &str) -> f64 {
    let idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .expect("scroll viewport node");
    let id = rt.core().tree.nodes[idx].id;
    rt.core().scroll.scrolls[&id].offset
}

pub(super) fn settle_initial<S: 'static>(rt: &mut Runtime<S>) {
    let _ = rt.frame(0.0);
    for _ in 0..32 {
        if !rt.frame(1.0 / 120.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

fn arm_bridge_direct<S: 'static>(rt: &mut Runtime<S>, target_px: [u32; 2]) {
    let bridge = rt
        .core_mut()
        .paint
        .present
        .as_deref_mut()
        .expect("present bridge");
    let frame = bridge.latest_frame().expect("latest frame");
    let (armed, _) = bridge
        .plan_arm_single_layer(&frame, target_px, 1, 1)
        .expect("settled single vertical virtual_rows layer must arm");
    let _ = bridge.commit_armed_pose(armed);
}

pub(super) struct CodeBandsState {
    pub(super) views: Rc<Cell<u64>>,
    pub(super) band_count: usize,
    pub(super) height_bump: f32,
    pub(super) visible_reports: Vec<Range<usize>>,
}

impl CodeBandsState {
    pub(super) fn new(band_count: usize) -> Self {
        Self {
            views: Rc::new(Cell::new(0)),
            band_count,
            height_bump: 0.0,
            visible_reports: Vec::new(),
        }
    }
}

pub(super) fn band_height(idx: usize, bump: f32) -> f32 {
    let base = match idx % 3 {
        0 => 32.0,
        1 => 44.0,
        _ => 28.0,
    };
    base + bump
}

pub(super) fn code_bands_view(s: &CodeBandsState, _: &mut Cx<CodeBandsState>) -> El {
    s.views.set(s.views.get() + 1);
    let bump = s.height_bump;
    let list = col()
        .key("bands")
        .w_full()
        .gap(4.0)
        .growth(GrowthSpec::default())
        .virtual_overscan(2.0, 1.75)
        .virtual_rows(
            s.band_count,
            36.0,
            |_: &CodeBandsState, i| format!("band-{i}").into(),
            move |_: &CodeBandsState, i| {
                let h = band_height(i, bump);
                let bg = if i % 2 == 0 { BAND_A } else { BAND_B };
                el().size(184.0, h)
                    .fill(bg)
                    .clip_x()
                    .clip_y()
                    .child(
                        el().absolute(6.0 + ((i % 4) as f32) * 10.0, 4.0)
                            .size(36.0, h - 4.0)
                            .fill(ACCENT),
                    )
                    .child(
                        text(format!("fn band_{i:04}() {{ wrap_line({i}); }}"))
                            .font(TextStyle::new(12.0, 400.0))
                            .color(Color::WHITE),
                    )
            },
        );
    // Use `PopulatedRange::default()` (`0..0`) to verify runtime-derived scrollable bounds too!
    let spec = RetainedLayerSpec::new(RetainedLayerId(1))
        .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
    el().w_full().h_full().fill(WIN_BG).child(
        col()
            .key("code-scroller")
            .absolute(20.0, 20.0)
            .size(200.0, 160.0)
            .fill(SCROLLER_BG)
            .border(2.0, SCROLLER_BORDER)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list)
            .retained_layer(spec),
    )
}

#[test]
fn certificate_matches_virtual_list_predicates_and_hands_off_across_refills_and_reversal() {
    let mut rt = Runtime::new(
        CodeBandsState::new(300),
        code_bands_view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.set_paint_keep_strict(true);
    settle_initial(&mut rt);

    let c0 = rt
        .present_layer_content(RetainedLayerId(1))
        .expect("captured")
        .virtual_window
        .clone()
        .expect("virtual window certificate");
    assert_eq!(c0.total_rows, 300);
    assert_eq!(c0.mounted_start, 0);
    assert!(c0.mounted_end < 40, "only initial window + overscan mounts");

    {
        let v = rt.core().commit.virtuals.values().next().unwrap();
        let vp = rune_motion::Vec2::new(200.0, 160.0);
        for step in 0..800 {
            let sy = step as f64 * 0.5;
            let (lo, lp) = v.at(sy, false);
            let cert_ok = c0.admits_scroll_offset(0.0, sy, vp);
            if cert_ok {
                assert!(
                    !lp && !v.needs_window(lo, false) && !v.viewport_uncovered(lo, false),
                    "O(1) certificate admitted unsafe offset sy={sy} (lo={lo})"
                );
            }
        }
    }

    arm_bridge_direct(&mut rt, [260, 220]);
    let views0 = rt.state.views.get();

    let mut expected_y = 0.0f64;
    for step in 0..3 {
        rt.wheel_event(
            WheelEvent::new(0.0, -7.0)
                .at(100.0, 100.0)
                .phase(if step == 0 {
                    GesturePhase::Began
                } else {
                    GesturePhase::Moved
                })
                .precise(true),
        );
        expected_y += 7.0;
        assert!((scroll_y_of(&rt, "code-scroller") - expected_y).abs() < 1e-5);
        assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
        let plan = rt
            .core_mut()
            .step_retained_pose_only([260, 220], 1, 1)
            .expect("within virtual remount bounds must admit PoseOnly");
        rt.core_mut()
            .paint
            .present
            .as_deref_mut()
            .unwrap()
            .note_pose_submit_succeeded(plan.encoded_frame_id);
    }
    assert_eq!(rt.state.views.get(), views0, "0 view rebuilds on PoseOnly");
    assert_eq!(rt.present_pose_telemetry().pose_only_frames, 3);

    rt.wheel_event(
        WheelEvent::new(0.0, -45.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Moved)
            .precise(true),
    );
    expected_y += 45.0;
    assert!(
        (scroll_y_of(&rt, "code-scroller") - expected_y).abs() < 1e-5,
        "handoff must never replay or lose the accepted wheel delta"
    );
    assert!(matches!(
        rt.present_pose_state(),
        PoseFastPathState::Reconcile {
            reason: PoseRejectReason::OutsidePaintedCoverage,
            ..
        }
    ));
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "handoff must carry bounded same-gesture re-arm request to refill frame"
    );
    assert!(rt.core().can_pose_only_frame().is_err());

    let animating = rt.frame(1.0 / 120.0);
    assert!(!animating, "single-step band refill must settle in 1 frame");
    assert_eq!(
        rt.state.views.get(),
        views0,
        "partial virtual remount refills without rerunning root view()"
    );
    assert!((scroll_y_of(&rt, "code-scroller") - expected_y).abs() < 1e-5);
    assert_eq!(rt.paint_keep_mismatches(), 0);

    let c1 = rt
        .present_layer_content(RetainedLayerId(1))
        .unwrap()
        .virtual_window
        .clone()
        .expect("refilled virtual window certificate");
    assert!(
        c1.mounted_end > c0.mounted_end,
        "refill must advance mounted_end ({} -> {})",
        c0.mounted_end,
        c1.mounted_end
    );
    assert!(c1.layout_gen > c0.layout_gen);

    arm_bridge_direct(&mut rt, [260, 220]);
    for &dy in &[-12.0f32, 16.0, -8.0] {
        rt.wheel_event(
            WheelEvent::new(0.0, dy)
                .at(100.0, 100.0)
                .phase(GesturePhase::Moved)
                .precise(true),
        );
        expected_y -= f64::from(dy);
        assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
        let plan = rt
            .core_mut()
            .step_retained_pose_only([260, 220], 1, 1)
            .expect("post-refill forward + reverse PoseOnly must admit");
        rt.core_mut()
            .paint
            .present
            .as_deref_mut()
            .unwrap()
            .note_pose_submit_succeeded(plan.encoded_frame_id);
    }
    assert!((scroll_y_of(&rt, "code-scroller") - expected_y).abs() < 1e-5);
    assert_eq!(rt.present_pose_telemetry().pose_only_frames, 6);
}

#[test]
fn large_jump_defers_rearm_across_multi_frame_budgeted_fill_until_settled() {
    let mut rt = Runtime::new(
        CodeBandsState::new(400),
        code_bands_view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    settle_initial(&mut rt);
    arm_bridge_direct(&mut rt, [260, 220]);

    rt.wheel_event(
        WheelEvent::new(0.0, -2_400.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm()
    );

    let still_filling = rt.frame(1.0 / 120.0);
    assert!(
        still_filling,
        "15-viewport jump must require multi-frame budgeted overscan fill"
    );
    // `OverscanFill::Deferred` certifies currently mounted rows with `edge_pt == 0.0`.
    let partial = rt
        .present_layer_content(RetainedLayerId(1))
        .expect("intermediate budgeted-fill frame must certify currently mounted rows");
    assert_eq!(
        partial.virtual_window.as_ref().expect("virtual_window certificate").edge_pt,
        0.0,
        "Deferred partial-overscan certificate must certify up to mounted bounds"
    );
    {
        let bridge = rt.core().paint.present.as_deref().unwrap();
        assert!(
            bridge.wants_lazy_pose_arm(),
            "bounded same-gesture re-arm request must survive intermediate fill frames"
        );
        assert!(bridge.plan_arm_single_layer(&bridge.latest_frame().unwrap(), [260, 220], 1, 1).is_ok());
    }

    let mut fill_frames = 1usize;
    for _ in 0..15 {
        fill_frames += 1;
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
    assert!(
        (2..=12).contains(&fill_frames),
        "budgeted fill settled in {fill_frames} frames"
    );
    assert!(
        rt.core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "re-arm request must still be pending on the settled refill frame"
    );
    arm_bridge_direct(&mut rt, [260, 220]);

    rt.wheel_event(
        WheelEvent::new(0.0, -12.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Moved)
            .precise(true),
    );
    let plan = rt
        .core_mut()
        .step_retained_pose_only([260, 220], 1, 1)
        .expect("settled post-fill window must admit PoseOnly");
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .note_pose_submit_succeeded(plan.encoded_frame_id);
}

#[test]
fn visible_rows_observer_admits_intra_band_pose_and_falls_back_on_band_crossing() {
    fn observed_view(_: &CodeBandsState, _: &mut Cx<CodeBandsState>) -> El {
        let list = col()
            .key("obs-bands")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                80,
                90.0,
                |_: &CodeBandsState, i| format!("ob-{i}").into(),
                |_: &CodeBandsState, i| {
                    el().size(180.0, 90.0)
                        .fill(if i % 2 == 0 { BAND_A } else { BAND_B })
                        .child(text(format!("Band {i}")))
                },
            )
            .on_visible_rows(|s: &mut CodeBandsState, r| {
                s.visible_reports.push(r);
                false
            });
        let spec = RetainedLayerSpec::new(RetainedLayerId(2))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
        el().w_full().h_full().fill(WIN_BG).child(
            col()
                .key("obs-scroller")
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
        CodeBandsState::new(80),
        observed_view,
        (240.0, 190.0),
        Env::new(true, 1.0),
    );
    settle_initial(&mut rt);
    assert_eq!(rt.state.visible_reports.last(), Some(&(0..2)));
    let reports0 = rt.state.visible_reports.len();

    arm_bridge_direct(&mut rt, [240, 190]);
    for &dy in &[-12.0f32, -14.0] {
        rt.wheel_event(WheelEvent::new(0.0, dy).at(80.0, 80.0).precise(true));
        let plan = rt
            .core_mut()
            .step_retained_pose_only([240, 190], 1, 1)
            .expect("intra-band scroll keeping visible_range == 0..2 must admit");
        rt.core_mut()
            .paint
            .present
            .as_deref_mut()
            .unwrap()
            .note_pose_submit_succeeded(plan.encoded_frame_id);
    }
    assert_eq!(rt.state.visible_reports.len(), reports0);

    // Driver-less step fails closed on visible_range crossing, while driver-backed PoseOnly slides cleanly!
    rt.wheel_event(WheelEvent::new(0.0, -10.0).at(80.0, 80.0).precise(true));
    assert!(rt.core().can_pose_only_frame().is_ok());
    assert_eq!(
        rt.core_mut().step_retained_pose_only([240, 190], 1, 1),
        Err(PoseRejectReason::OutsidePaintedCoverage)
    );
    let _ = rt.frame(1.0 / 120.0);
    assert_eq!(
        rt.state.visible_reports.last(),
        Some(&(0..3)),
        "Full fallback frame must deliver updated visible_range 0..3 immediately"
    );
    arm_bridge_direct(&mut rt, [240, 190]);
    let cert = rt
        .present_layer_content(RetainedLayerId(2))
        .unwrap()
        .virtual_window
        .clone()
        .unwrap();
    assert_eq!(
        (cert.observed_visible_start, cert.observed_visible_end),
        (0, 3)
    );
}

#[test]
fn fail_closed_rejects_multiple_nested_2d_eager_pinned_rebased_focused_and_mutated_lists() {
    let assert_blocks_arm = |rt: &Runtime<()>, id: RetainedLayerId, label: &str| {
        assert!(
            rt.present_layer_content(id).is_none(),
            "{label}: ineligible stationary scrollport must take zero-penalty pass-through"
        );
        let bridge = rt.core().paint.present.as_deref().unwrap();
        assert_eq!(
            bridge.plan_arm_single_layer(&bridge.latest_frame().unwrap(), [260, 200], 1, 1),
            Err(PoseRejectReason::UnsupportedSubtree),
            "{label}: plan_arm_single_layer must reject with UnsupportedSubtree"
        );
    };

    // 1. Multiple `virtual_rows` lists sharing one scroll viewport.
    let mut rt_multi = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let mk = |k: &'static str| {
                col()
                    .key(k)
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        40,
                        24.0,
                        |_: &(), i| format!("r-{i}").into(),
                        |_: &(), i| el().size(180.0, 24.0).child(text(format!("{i}"))),
                    )
            };
            let spec = RetainedLayerSpec::new(RetainedLayerId(10))
                .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
            el().w_full().h_full().fill(WIN_BG).child(
                col()
                    .key("sc")
                    .size(200.0, 150.0)
                    .scroll(ScrollSpec::default())
                    .child(mk("list-a"))
                    .child(mk("list-b"))
                    .retained_layer(spec),
            )
        },
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    settle_initial(&mut rt_multi);
    assert_blocks_arm(&rt_multi, RetainedLayerId(10), "multiple sibling lists");

    // 2. Nested `virtual_rows` list inside an outer `virtual_rows` row.
    let mut rt_nested = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let outer = col()
                .key("outer")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    10,
                    60.0,
                    |_: &(), i| format!("o-{i}").into(),
                    |_: &(), i| {
                        if i == 0 {
                            col()
                                .key("inner")
                                .w_full()
                                .growth(GrowthSpec::default())
                                .virtual_rows(
                                    20,
                                    20.0,
                                    |_: &(), j| format!("in-{j}").into(),
                                    |_: &(), j| el().size(160.0, 20.0).child(text(format!("{j}"))),
                                )
                        } else {
                            el().size(180.0, 30.0).child(text(format!("row {i}")))
                        }
                    },
                );
            let spec = RetainedLayerSpec::new(RetainedLayerId(11))
                .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
            el().w_full().h_full().fill(WIN_BG).child(
                col()
                    .key("sc")
                    .size(200.0, 150.0)
                    .scroll(ScrollSpec::default())
                    .child(outer)
                    .retained_layer(spec),
            )
        },
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    settle_initial(&mut rt_nested);
    assert_blocks_arm(&rt_nested, RetainedLayerId(11), "nested virtual_rows");

    // 3. Two-axis `scroll_xy()` viewport + `virtual_grid` + horizontal `virtual_cols`.
    let mut rt_2d = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let list = col()
                .key("v")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    50,
                    24.0,
                    |_: &(), i| format!("r{i}").into(),
                    |_: &(), i| el().size(320.0, 24.0).child(text(format!("{i}"))),
                );
            let spec = RetainedLayerSpec::new(RetainedLayerId(12))
                .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
            el().w_full().h_full().fill(WIN_BG).child(
                col()
                    .key("sc-2d")
                    .size(200.0, 150.0)
                    .scroll_xy()
                    .child(list)
                    .retained_layer(spec),
            )
        },
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    settle_initial(&mut rt_2d);
    assert_blocks_arm(&rt_2d, RetainedLayerId(12), "2D scroll_xy viewport");

    // 3b. Settled vertical `virtual_grid` (which does not use `.growth(...)`) certifies
    //     `VirtualWindowCertificate` and admits `PoseOnly` scrolling, while a `virtual_grid`
    //     with `on_visible_rows` fails closed cleanly.
    let mut rt_grid = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let grid = el().key("g").w_full().virtual_grid(
                80,
                (80.0, 40.0),
                |_: &(), i| format!("g{i}").into(),
                |_: &(), i| el().size(80.0, 40.0).child(text(format!("{i}"))),
            );
            let spec = RetainedLayerSpec::new(RetainedLayerId(13))
                .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
            el().w_full().h_full().fill(WIN_BG).child(
                col()
                    .key("sc-grid")
                    .size(200.0, 150.0)
                    .scroll(ScrollSpec::default())
                    .child(grid)
                    .retained_layer(spec),
            )
        },
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    settle_initial(&mut rt_grid);
    let grid_content = rt_grid
        .present_layer_content(RetainedLayerId(13))
        .expect("settled virtual_grid must capture as eligible retained layer");
    assert!(
        grid_content.virtual_window.is_some(),
        "settled virtual_grid must certify VirtualWindowCertificate"
    );
    arm_bridge_direct(&mut rt_grid, [260, 200]);
    rt_grid.wheel_event(WheelEvent::new(0.0, -12.0).at(100.0, 80.0).precise(true));
    assert_eq!(
        rt_grid.core().can_pose_only_frame(),
        Ok(()),
        "virtual_grid wheel inside VirtualWindowCertificate must admit PoseOnly"
    );

    let mut rt_grid_obs = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let grid = el()
                .key("g-obs")
                .w_full()
                .on_visible_rows(|_: &mut (), _| false)
                .virtual_grid(
                    80,
                    (80.0, 40.0),
                    |_: &(), i| format!("go{i}").into(),
                    |_: &(), i| el().size(80.0, 40.0).child(text(format!("{i}"))),
                );
            let spec = RetainedLayerSpec::new(RetainedLayerId(19))
                .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
            el().w_full().h_full().fill(WIN_BG).child(
                col()
                    .key("sc-grid-obs")
                    .size(200.0, 150.0)
                    .scroll(ScrollSpec::default())
                    .child(grid)
                    .retained_layer(spec),
            )
        },
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    settle_initial(&mut rt_grid_obs);
    assert_blocks_arm(
        &rt_grid_obs,
        RetainedLayerId(19),
        "virtual_grid with on_visible_rows",
    );

    let mut rt_horiz = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let strip = row().key("h").h_full().virtual_cols(
                60,
                60.0,
                |_: &(), i| format!("c{i}").into(),
                |_: &(), i| el().size(60.0, 100.0).child(text(format!("{i}"))),
            );
            let spec = RetainedLayerSpec::new(RetainedLayerId(14))
                .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
            el().w_full().h_full().fill(WIN_BG).child(
                row()
                    .key("sc-h")
                    .size(200.0, 150.0)
                    .scroll_x()
                    .child(strip)
                    .retained_layer(spec),
            )
        },
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    settle_initial(&mut rt_horiz);
    assert_blocks_arm(&rt_horiz, RetainedLayerId(14), "horizontal virtual_cols");

    // 4. Eager `.virtualize(...)` (non-indexed) & pinned-tail (`stick_bottom: true`).
    let mut rt_eager = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let list = col()
                .key("eager")
                .w_full()
                .growth(GrowthSpec::default())
                .virtualize(28.0)
                .children(
                    (0..40).map(|i| el().key(format!("e{i}")).size(180.0, 28.0).fill(BAND_A)),
                );
            let spec = RetainedLayerSpec::new(RetainedLayerId(15))
                .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
            el().w_full().h_full().fill(WIN_BG).child(
                col()
                    .key("sc-e")
                    .size(200.0, 150.0)
                    .scroll(ScrollSpec::default())
                    .child(list)
                    .retained_layer(spec),
            )
        },
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    settle_initial(&mut rt_eager);
    assert_blocks_arm(&rt_eager, RetainedLayerId(15), "eager virtualize");

    let mut rt_pinned = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let list = col()
                .key("tail")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    120,
                    30.0,
                    |_: &(), i| format!("t{i}").into(),
                    |_: &(), i| {
                        el().size(180.0, 30.0)
                            .fill(BAND_A)
                            .child(text(format!("{i}")))
                    },
                );
            let spec = RetainedLayerSpec::new(RetainedLayerId(16))
                .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
            el().w_full().h_full().fill(WIN_BG).child(
                col()
                    .key("sc-pin")
                    .size(200.0, 150.0)
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(list)
                    .retained_layer(spec),
            )
        },
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    for _ in 0..16 {
        if !rt_pinned.frame(1.0 / 60.0) {
            break;
        }
    }
    assert_blocks_arm(&rt_pinned, RetainedLayerId(16), "stick_bottom pinned-tail");

    // 5. Rebased huge list (`10,000 * 30 = 300,000` pt > `VIRTUAL_REBASE_THRESHOLD = 131,072` pt!).
    let mut rt_rebased = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let list = col()
                .key("huge")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    10_000,
                    30.0,
                    |_: &(), i| format!("h{i}").into(),
                    |_: &(), i| {
                        el().size(180.0, 30.0)
                            .fill(BAND_A)
                            .child(text(format!("{i}")))
                    },
                );
            let spec = RetainedLayerSpec::new(RetainedLayerId(17))
                .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
            el().w_full().h_full().fill(WIN_BG).child(
                col()
                    .key("sc-huge")
                    .size(200.0, 150.0)
                    .scroll(ScrollSpec::default())
                    .child(list)
                    .retained_layer(spec),
            )
        },
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    settle_initial(&mut rt_rebased);
    // Trailing `tail_omitted` alone keeps offset 0 eligible; scroll past 131,072 pt so
    // leading `layout_origin > 0` triggers fail-closed rejection.
    assert!(rt_rebased.present_layer_content(RetainedLayerId(17)).is_some());
    rt_rebased.update(|_, tx| tx.scroll_to_instant_f64("sc-huge", 0.0, 156_000.0));
    settle_initial(&mut rt_rebased);
    assert_blocks_arm(
        &rt_rebased,
        RetainedLayerId(17),
        "rebased >131k virtual_rows",
    );

    // 6. Focused text input inside a virtual row & live extent/key mutation after arming.
    struct FocusListState {
        edit: TextEdit,
    }
    let mut rt_focus = Runtime::new(
        FocusListState {
            edit: TextEdit::new("edit row"),
        },
        |_: &FocusListState, _: &mut Cx<FocusListState>| {
            let list = col()
                .key("flist")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    40,
                    32.0,
                    |_: &FocusListState, i| format!("f{i}").into(),
                    |s: &FocusListState, i| {
                        if i == 1 {
                            text_input(&s.edit, TextStyle::new(13.0, 400.0))
                                .key("row-inp")
                                .size(170.0, 32.0)
                                .on_edit(|s: &mut FocusListState| &mut s.edit)
                        } else {
                            el().size(180.0, 32.0).fill(BAND_A)
                        }
                    },
                );
            let spec = RetainedLayerSpec::new(RetainedLayerId(18))
                .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
            el().w_full().h_full().fill(WIN_BG).child(
                col()
                    .key("sc-f")
                    .absolute(10.0, 10.0)
                    .size(200.0, 150.0)
                    .scroll(ScrollSpec::default())
                    .child(list)
                    .retained_layer(spec),
            )
        },
        (260.0, 200.0),
        Env::new(true, 1.0),
    );
    settle_initial(&mut rt_focus);
    rt_focus.pointer_move(40.0, 50.0);
    rt_focus.pointer_down(40.0, 50.0);
    rt_focus.pointer_up(40.0, 50.0);
    let _ = rt_focus.frame(0.0);
    assert!(
        rt_focus.core().kbd.focus.path().is_some(),
        "clicking row-inp must focus the text input inside the virtual row"
    );
    assert!(
        rt_focus.present_layer_content(RetainedLayerId(18)).is_none(),
        "focused input inside virtual row must take zero-penalty pass-through"
    );
    assert_eq!(
        rt_focus.present_arm_pose_headless([260, 200]),
        Err(PoseRejectReason::UnsupportedSubtree),
        "focused input inside virtual row must fail-closed"
    );

    let mut rt_mut = Runtime::new(
        CodeBandsState::new(120),
        code_bands_view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    settle_initial(&mut rt_mut);
    arm_bridge_direct(&mut rt_mut, [260, 220]);
    rt_mut.wheel_event(WheelEvent::new(0.0, -10.0).at(100.0, 100.0).precise(true));
    assert_eq!(rt_mut.core().can_pose_only_frame(), Ok(()));
    rt_mut.update(|s, _| {
        s.band_count = 140;
        s.height_bump = 8.0;
    });
    assert_eq!(
        rt_mut.core().can_pose_only_frame(),
        Err(PoseRejectReason::UnrelatedDirtyOrCommit)
    );
}

#[test]
fn scrollport_scoped_virtual_window_cert_survives_sibling_commit_and_catches_child_or_ancestor_edits() {
    #[derive(Clone)]
    struct SibState {
        sibling_tick: u64,
        wrap_opacity: f32,
        row0_alt: bool,
        rows: usize,
    }

    fn sib_view(s: &SibState, _: &mut Cx<SibState>) -> El {
        let (rows, row0_alt) = (s.rows, s.row0_alt);
        let list_pane = crate::memo("sc-tl", (rows, row0_alt), move || {
            let list = col().key("vlist").w_full().growth(GrowthSpec::default()).virtual_rows(
                rows,
                32.0,
                |_: &SibState, i| format!("row-{i}").into(),
                move |_: &SibState, i| {
                    let c = if i == 0 && row0_alt { ACCENT } else if i % 2 == 0 { BAND_A } else { BAND_B };
                    el().size(180.0, 32.0).fill(c).child(text(if i == 0 && row0_alt { "edited".into() } else { format!("row {i}") }))
                },
            );
            let spec = RetainedLayerSpec::new(RetainedLayerId(42))
                .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
            col().key("sc-tl").size(200.0, 150.0).fill(SCROLLER_BG).scroll(ScrollSpec::default()).child(list).retained_layer(spec)
        });
        let mut wrap = el().key("tl-wrap").absolute(10.0, 36.0).size(200.0, 150.0).child(list_pane);
        if (s.wrap_opacity - 1.0).abs() > 1e-4 {
            wrap = wrap.opacity(s.wrap_opacity);
        }
        el().w_full().h_full().fill(WIN_BG)
            .child(el().key("sib-badge").absolute(10.0, 6.0).size(200.0, 24.0).child(text(format!("tick {}", s.sibling_tick))))
            .child(wrap)
    }

    let mut rt = Runtime::new(
        SibState { sibling_tick: 0, wrap_opacity: 1.0, row0_alt: false, rows: 80 },
        sib_view,
        (240.0, 210.0),
        Env::new(true, 1.0),
    );
    settle_initial(&mut rt);
    arm_bridge_direct(&mut rt, [240, 210]);
    let armed = rt.core().paint.present.as_deref().unwrap().armed_pose_layer().expect("armed").clone();
    let cert0 = armed.virtual_window.clone().expect("VirtualWindowCertificate");
    assert_eq!(rt.core().verify_armed_virtual_window_live(&armed, None), Ok(()));

    // 1. Unrelated sibling commit bumps `commit_gen` without altering scrollport, descendants, or
    //    ancestor paint stamp: `verify_armed_virtual_window_live` stays `Ok(())`, and after normal
    //    paint (`begin_paint` resets the bridge arm to upload updated sibling pixels), the live
    //    `PresentBridge` cleanly re-arms and admits a subsequent `PoseOnly` scroll!
    rt.update(|s, tx| { s.sibling_tick += 1; tx.instant(); });
    let _ = rt.frame(1.0 / 60.0);
    assert!(rt.core().commit.commit_gen() > cert0.commit_gen);
    assert_eq!(rt.core().verify_armed_virtual_window_live(&armed, None), Ok(()));
    arm_bridge_direct(&mut rt, [240, 210]);
    rt.wheel_event(WheelEvent::new(0.0, -24.0).at(100.0, 100.0).precise(true));
    assert!(rt.present_step_pose_headless([240, 210]).is_ok(), "live PresentBridge must admit subsequent PoseOnly scroll");

    // 2. Equal-sized mounted child row edit (same height & row count) MUST invalidate!
    let armed1 = rt.core().paint.present.as_deref().unwrap().armed_pose_layer().expect("armed1").clone();
    rt.update(|s, tx| { s.row0_alt = true; tx.instant(); });
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().verify_armed_virtual_window_live(&armed1, None), Err(PoseRejectReason::GenerationMismatch));

    // 3. Ancestor opacity/clip change wrapping the scrollport MUST invalidate!
    arm_bridge_direct(&mut rt, [240, 210]);
    let armed2 = rt.core().paint.present.as_deref().unwrap().armed_pose_layer().expect("armed2").clone();
    rt.update(|s, tx| { s.wrap_opacity = 0.85; tx.instant(); });
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().verify_armed_virtual_window_live(&armed2, None), Err(PoseRejectReason::GenerationMismatch));

    // 4. Real virtual-list row count mutation MUST invalidate!
    rt.update(|s, tx| { s.wrap_opacity = 1.0; tx.instant(); });
    let _ = rt.frame(1.0 / 60.0);
    arm_bridge_direct(&mut rt, [240, 210]);
    let armed3 = rt.core().paint.present.as_deref().unwrap().armed_pose_layer().expect("armed3").clone();
    rt.update(|s, tx| { s.rows += 20; tx.instant(); });
    let _ = rt.frame(1.0 / 60.0);
    assert_eq!(rt.core().verify_armed_virtual_window_live(&armed3, None), Err(PoseRejectReason::GenerationMismatch));
}