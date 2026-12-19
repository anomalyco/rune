//! Unit tests for `detect_subtree_traits` admitting stationary nested vertical scrollers and
//! stationary nested `.virtual_rows` inside outer retained `PoseOnly` scrollports while still
//! failing closed on active inner scroll motion or wheel targeting an inner scroller.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::cell::Cell;
use std::rc::Rc;

use crate::present::{
    PopulatedRange, PoseRejectReason, RetainedLayerId, RetainedLayerSpec, ScrollConfig,
};
use crate::{
    Color, Cx, El, Env, GesturePhase, GrowthSpec, Runtime, ScrollSpec, WheelEvent, col, el, text,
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
    r: 0.22,
    g: 0.29,
    b: 0.39,
    a: 1.0,
};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    let _ = rt.frame(0.0);
    for _ in 0..40 {
        if !rt.frame(1.0 / 120.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

fn scroll_y_of<S>(rt: &Runtime<S>, key: &str) -> f64 {
    let id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing scroll viewport {key:?}"))
        .id;
    rt.core().scroll.scrolls[&id].offset
}

#[test]
fn outer_virtual_scrollport_retains_pose_with_stationary_nested_vertical_scroller_and_vlist() {
    struct State {
        views: Rc<Cell<u64>>,
        inner_scroll_events: Rc<Cell<u64>>,
        inner_visible_events: Rc<Cell<u64>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let inner_scroll_events = Rc::clone(&s.inner_scroll_events);
        let inner_visible_events = Rc::clone(&s.inner_visible_events);
        let outer_list = col()
            .key("outer-list")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                30,
                56.0,
                |_: &State, i| format!("or-{i}").into(),
                move |_: &State, i| {
                    if i == 0 {
                        let se = Rc::clone(&inner_scroll_events);
                        let ve = Rc::clone(&inner_visible_events);
                        let inner_list = col()
                            .key("inner-list")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                3,
                                20.0,
                                |_: &State, j| format!("ir-{j}").into(),
                                |_: &State, j| {
                                    el().size(180.0, 20.0)
                                        .fill(CARD_B)
                                        .child(text(format!("inner row {j}")))
                                },
                            )
                            .on_visible_rows(move |_: &mut State, _| {
                                ve.set(ve.get() + 1);
                                false
                            });
                        col().key("card-0").size(190.0, 56.0).child(
                            col()
                                .key("inner-vlist-scroll")
                                .size(190.0, 48.0)
                                .scroll(ScrollSpec::default())
                                .on_scroll_offset(move |_| se.set(se.get() + 1))
                                .child(inner_list),
                        )
                    } else if i == 1 {
                        col().key("card-1").size(190.0, 56.0).child(
                            col()
                                .key("inner-plain-scroll")
                                .size(190.0, 48.0)
                                .scroll(ScrollSpec::default())
                                .child(el().size(180.0, 160.0).fill(CARD_A)),
                        )
                    } else {
                        el().size(190.0, 56.0)
                            .fill(if i % 2 == 0 { CARD_A } else { CARD_B })
                            .child(text(format!("outer row {i}")))
                    }
                },
            );
        let spec = RetainedLayerSpec::new(RetainedLayerId(71))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("outer-scroll")
                .absolute(10.0, 10.0)
                .size(210.0, 150.0)
                .scroll(ScrollSpec::default())
                .child(outer_list)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(
        State {
            views: Rc::new(Cell::new(0)),
            inner_scroll_events: Rc::new(Cell::new(0)),
            inner_visible_events: Rc::new(Cell::new(0)),
        },
        view,
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // 1. Stationary nested vertical scroller + nested `.virtual_rows` admit outer Eligible capture.
    assert!(
        rt.present_layer_content(RetainedLayerId(71)).is_some(),
        "stationary nested vertical scroller and nested virtual_rows must admit outer capture"
    );
    let _ = rt
        .present_arm_pose_headless([240, 180])
        .expect("outer scrollport with stationary nested vertical scroller must arm PoseOnly");

    // 2. Wheel targeting the outer scrollport (over row 2 at y = 135) steps PoseOnly with 0 views
    //    and leaves the stationary inner scroller's observers completely quiet.
    let views0 = rt.state.views.get();
    let inner_scroll_events0 = rt.state.inner_scroll_events.get();
    let inner_visible_events0 = rt.state.inner_visible_events.get();
    assert!(
        inner_visible_events0 >= 1,
        "inner virtual_rows must have reported its initial visible range before arming"
    );
    rt.wheel_event(
        WheelEvent::new(0.0, -24.0)
            .at(100.0, 135.0)
            .phase(GesturePhase::Began)
            .precise(true)
            .notch(false),
    );
    let _ = rt
        .present_step_pose_headless([240, 180])
        .expect("outer wheel scroll must step PoseOnly cleanly");
    assert_eq!(
        rt.state.views.get(),
        views0,
        "outer PoseOnly must run 0 view rebuilds"
    );
    assert_eq!(
        rt.state.inner_scroll_events.get(),
        inner_scroll_events0,
        "outer PoseOnly must not fire inner on_scroll_offset"
    );
    assert_eq!(
        rt.state.inner_visible_events.get(),
        inner_visible_events0,
        "outer PoseOnly must not fire inner on_visible_rows"
    );
    assert!((scroll_y_of(&rt, "outer-scroll") - 24.0).abs() < 1e-3);
    assert_eq!(scroll_y_of(&rt, "inner-vlist-scroll"), 0.0);

    // 3. Starting a new wheel gesture over the inner scroller (at y = 20, inside shifted row 0)
    //    must NOT pose-scroll the outer layer — it invalidates via `ScrollChainHandoff` and
    //    scrolls `inner-vlist-scroll`.
    let handoff_before = rt
        .present_pose_telemetry()
        .rejection_count(PoseRejectReason::ScrollChainHandoff);
    rt.wheel_event(
        WheelEvent::new(0.0, -10.0)
            .at(100.0, 20.0)
            .phase(GesturePhase::Began)
            .precise(true)
            .notch(false),
    );
    assert_eq!(
        rt.present_pose_telemetry()
            .rejection_count(PoseRejectReason::ScrollChainHandoff),
        handoff_before + 1,
        "wheel targeting inner vertical scroller must reject outer PoseOnly via ScrollChainHandoff"
    );
    assert!((scroll_y_of(&rt, "inner-vlist-scroll") - 10.0).abs() < 1e-3);
    assert!((scroll_y_of(&rt, "outer-scroll") - 24.0).abs() < 1e-3);
    let _ = rt.frame(1.0 / 60.0);
    assert!(
        rt.state.inner_scroll_events.get() > inner_scroll_events0,
        "inner on_scroll_offset must fire once the inner scroller scrolls"
    );
}

#[test]
fn active_inner_vertical_scroller_glide_blocks_outer_pose_only_until_settled() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let outer_list = col()
            .key("outer-list")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                24,
                60.0,
                |_: &(), i| format!("gr-{i}").into(),
                |_: &(), i| {
                    if i == 0 {
                        col().key("card-0").size(190.0, 60.0).child(
                            col()
                                .key("inner-glide")
                                .size(190.0, 50.0)
                                .scroll(ScrollSpec::default())
                                .child(el().size(180.0, 240.0).fill(CARD_A)),
                        )
                    } else {
                        el().size(190.0, 60.0)
                            .fill(CARD_B)
                            .child(text(format!("row {i}")))
                    }
                },
            );
        let spec = RetainedLayerSpec::new(RetainedLayerId(72))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("outer-scroll")
                .absolute(10.0, 10.0)
                .size(210.0, 150.0)
                .scroll(ScrollSpec::default())
                .child(outer_list)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new((), view, (240.0, 180.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(
        rt.present_layer_content(RetainedLayerId(72)).is_some(),
        "settled inner scroller must admit outer capture"
    );

    // Start a smooth glide on the inner vertical scroller.
    rt.update(|_, tx| tx.scroll_to("inner-glide", 0.0, 120.0));
    let _ = rt.frame(1.0 / 120.0);
    let inner_id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("inner-glide"))
        .expect("inner-glide node")
        .id;
    assert!(
        rt.core().scroll.scrolls[&inner_id].glide().is_some(),
        "inner-glide must be actively gliding after one 120 Hz step"
    );
    assert!(
        rt.present_layer_content(RetainedLayerId(72)).is_none(),
        "actively gliding inner scroller must fail closed on outer retained capture"
    );
    assert!(
        rt.present_arm_pose_headless([240, 180]).is_err(),
        "actively gliding inner scroller must block outer PoseOnly arming"
    );

    // Once the inner glide finishes settling, outer capture admits PoseOnly again.
    for _ in 0..240 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    assert!(
        rt.core().scroll.scrolls[&inner_id].glide().is_none(),
        "inner-glide must settle"
    );
    assert!(
        rt.present_layer_content(RetainedLayerId(72)).is_some(),
        "outer retained capture must re-admit once inner scroller settles"
    );
    let _ = rt
        .present_arm_pose_headless([240, 180])
        .expect("outer scrollport must arm PoseOnly once inner scroller settles");
}

#[test]
fn nested_partially_mounted_virtual_list_spacers_clipped_to_inner_scrollport() {
    struct State {
        views: Rc<Cell<u64>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let outer_list = col()
            .key("outer-list")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                30,
                64.0,
                |_: &State, i| format!("po-{i}").into(),
                |_: &State, i| {
                    if i == 0 {
                        let inner_list = col()
                            .key("inner-long-list")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                60,
                                20.0,
                                |_: &State, j| format!("pi-{j}").into(),
                                |_: &State, j| {
                                    el().size(180.0, 20.0)
                                        .fill(if j % 2 == 0 { CARD_A } else { CARD_B })
                                        .child(text(format!("diff line {j}")))
                                },
                            );
                        col().key("card-0").size(190.0, 64.0).child(
                            col()
                                .key("inner-long-scroll")
                                .size(190.0, 48.0)
                                .scroll(ScrollSpec::default())
                                .child(inner_list),
                        )
                    } else {
                        el().size(190.0, 64.0)
                            .fill(if i % 2 == 0 { CARD_A } else { CARD_B })
                            .child(text(format!("turn {i}")))
                    }
                },
            );
        let spec = RetainedLayerSpec::new(RetainedLayerId(73))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("outer-scroll")
                .absolute(10.0, 10.0)
                .size(210.0, 150.0)
                .scroll(ScrollSpec::default())
                .child(outer_list)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new(
        State {
            views: Rc::new(Cell::new(0)),
        },
        view,
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Scroll the long nested virtual list to the middle so it has BOTH leading and trailing
    // unmounted spacers, then advance past nudge/refill settlement.
    rt.update(|_, tx| tx.scroll_to_instant("inner-long-scroll", 0.0, 500.0));
    for _ in 0..32 {
        let _ = rt.frame(1.0 / 30.0);
    }

    let inner_path = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("inner-long-list"))
        .expect("inner-long-list node")
        .path
        .as_str()
        .to_owned();
    let v = &rt.core().commit.virtuals[&inner_path];
    let cur = v.mounted_row_range();
    assert!(
        cur.start > 0 && v.before_f64 > 0.0,
        "inner virtual list must have a leading unmounted spacer, got mounted={cur:?}, before={}",
        v.before_f64
    );
    assert!(
        cur.end < v.row_count() && v.after_f64 > 0.0,
        "inner virtual list must have a trailing unmounted spacer, got mounted={cur:?}, after={}",
        v.after_f64
    );

    // Outer scrollport must capture Eligible without its proven coverage truncated by the inner
    // list's clipped leading/trailing spacers.
    let content = rt
        .present_layer_content(RetainedLayerId(73))
        .expect("partially mounted nested virtual list must not block outer retained capture");
    assert!(
        content.painted_coverage.painted_interval.max_y >= 190.0,
        "outer painted_interval.max_y must not be truncated by inner clipped spacers, got {:?}",
        content.painted_coverage.painted_interval
    );
    let _ = rt
        .present_arm_pose_headless([240, 180])
        .expect("outer scrollport with partially mounted nested virtual list must arm PoseOnly");

    let views0 = rt.state.views.get();
    rt.wheel_event(
        WheelEvent::new(0.0, -30.0)
            .at(100.0, 135.0)
            .phase(GesturePhase::Began)
            .precise(true)
            .notch(false),
    );
    let _ = rt
        .present_step_pose_headless([240, 180])
        .expect("outer PoseOnly scroll must step cleanly past inner clipped spacers");
    assert_eq!(rt.state.views.get(), views0);
    assert!((scroll_y_of(&rt, "outer-scroll") - 30.0).abs() < 1e-3);
}

#[test]
fn inner_momentum_fling_invalidates_armed_outer_pose_before_outer_wheel() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let outer_list = col()
            .key("outer-list")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                24,
                60.0,
                |_: &(), i| format!("fr-{i}").into(),
                |_: &(), i| {
                    if i == 0 {
                        col().key("card-0").size(190.0, 60.0).child(
                            col()
                                .key("inner-fling")
                                .size(190.0, 48.0)
                                .scroll(ScrollSpec::default())
                                .child(el().size(180.0, 300.0).fill(CARD_A)),
                        )
                    } else if i == 1 {
                        col().key("card-1").size(190.0, 60.0).child(
                            col()
                                .key("inner-fling-x")
                                .size(190.0, 48.0)
                                .scroll_x()
                                .child(el().size(500.0, 44.0).fill(CARD_B)),
                        )
                    } else {
                        el().size(190.0, 60.0)
                            .fill(CARD_A)
                            .child(text(format!("row {i}")))
                    }
                },
            );
        let spec = RetainedLayerSpec::new(RetainedLayerId(74))
            .with_scroll(ScrollConfig::vertical(PopulatedRange::default(), 0.0));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("outer-scroll")
                .absolute(10.0, 10.0)
                .size(210.0, 150.0)
                .scroll(ScrollSpec::default())
                .child(outer_list)
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new((), view, (240.0, 180.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Part A: arm outer -> vertical inner fling -> outer wheel must NOT take PoseOnly.
    let _ = rt
        .present_arm_pose_headless([240, 180])
        .expect("outer scrollport must arm PoseOnly");
    let handoff_y = rt
        .present_pose_telemetry()
        .rejection_count(PoseRejectReason::ScrollChainHandoff);
    rt.fling(100.0, 30.0, -360.0);
    assert_eq!(
        rt.present_pose_telemetry()
            .rejection_count(PoseRejectReason::ScrollChainHandoff),
        handoff_y + 1,
        "vertical fling on inner scroller must invalidate armed outer PoseOnly"
    );

    rt.wheel_event(
        WheelEvent::new(0.0, -20.0)
            .at(100.0, 135.0)
            .phase(GesturePhase::Began)
            .precise(true)
            .notch(false),
    );
    assert!(
        rt.present_step_pose_headless([240, 180]).is_err(),
        "outer wheel after inner vertical fling must not step PoseOnly and skip inner momentum"
    );
    let _ = rt.frame(1.0 / 60.0);
    assert!(
        scroll_y_of(&rt, "inner-fling") > 0.0,
        "inner vertical momentum fling must advance on the next frame"
    );
    assert!((scroll_y_of(&rt, "outer-scroll") - 20.0).abs() < 1e-3);

    // Settle inner vertical fling so outer re-arms.
    for _ in 0..300 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let _ = rt
        .present_arm_pose_headless([240, 180])
        .expect("outer scrollport must re-arm PoseOnly after inner vertical fling settles");

    // Part B: arm outer -> horizontal inner fling_xy -> outer wheel must NOT take PoseOnly.
    // Row 1 sits at doc y = 60..120; at outer scroll_y = 20, inner-fling-x spans screen y = 50..98.
    let handoff_x = rt
        .present_pose_telemetry()
        .rejection_count(PoseRejectReason::ScrollChainHandoff);
    rt.fling_xy(100.0, 74.0, -360.0, 0.0);
    assert_eq!(
        rt.present_pose_telemetry()
            .rejection_count(PoseRejectReason::ScrollChainHandoff),
        handoff_x + 1,
        "horizontal fling_xy on inner scroller must invalidate armed outer PoseOnly"
    );

    rt.wheel_event(
        WheelEvent::new(0.0, -16.0)
            .at(100.0, 135.0)
            .phase(GesturePhase::Began)
            .precise(true)
            .notch(false),
    );
    assert!(
        rt.present_step_pose_headless([240, 180]).is_err(),
        "outer wheel after inner horizontal fling must not step PoseOnly and skip inner momentum"
    );
    let _ = rt.frame(1.0 / 60.0);
    let inner_x_id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("inner-fling-x"))
        .expect("inner-fling-x node")
        .id;
    assert!(
        rt.core().scroll.scrolls[&inner_x_id].x.offset > 0.0,
        "inner horizontal momentum fling must advance on the next frame"
    );
}

#[test]
fn rounded_clip_inner_layer_scrollport_routes_to_passthrough_and_preserves_paint_keep() {
    use crate::runtime::paint::retained::keep::BASE_CAPTURE_SLOT;

    // Case A: Translucent multi-paint group inside a retained scrollport is pre-detected in
    // `detect_subtree_traits`, routes directly to zero-overscan open-time pass-through, and
    // preserves `PaintKeep` reuse across consecutive scroll frames.
    fn predetected_view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..32usize).map(|i| {
            if i == 0 {
                el().key("translucent-group-row")
                    .size(180.0, 32.0)
                    .fill(CARD_A)
                    .opacity(0.5)
                    .child(el().size(140.0, 20.0).fill(CARD_B))
            } else {
                el().key(format!("plain-row-{i}"))
                    .size(180.0, 28.0)
                    .fill(if i % 2 == 0 { CARD_A } else { CARD_B })
                    .child(text(format!("Row {i}")).color(Color::WHITE))
            }
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(410)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 1000.0),
            0.0,
        ));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("pre-scroll")
                .absolute(10.0, 10.0)
                .size(200.0, 180.0)
                .scroll(ScrollSpec::default())
                .gap(4.0)
                .children(rows)
                .retained_layer(spec),
        )
    }

    let mut pre = Runtime::new((), predetected_view, (240.0, 220.0), Env::new(true, 1.0));
    pre.set_paint_keep_strict(true);
    pre.set_paint_keep_copies(true);
    settle(&mut pre);
    assert!(
        pre.present_layer_content(RetainedLayerId(410)).is_none(),
        "translucent multi-paint group must route to open-time pass-through"
    );
    let r2 = pre
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("plain-row-2"))
        .expect("plain-row-2");
    assert_eq!(pre.core().paint.keep.or_init().recs[r2].capture_slot(), BASE_CAPTURE_SLOT);
    assert!(pre.core().paint.keep.or_init().recs[r2].keep());

    pre.pointer_move(100.0, 100.0);
    let _ = pre.frame(1.0 / 60.0);
    let mut pre_kept = 0usize;
    for step in 1..=8 {
        pre.wheel_event(WheelEvent::new(0.0, -12.0).at(100.0, 100.0).precise(true));
        let _ = pre.frame(1.0 / 60.0);
        if pre.paint_keep_last_kept() > 0 {
            pre_kept += 1;
        }
        assert_eq!(pre.paint_keep_mismatches(), 0, "pre step={step}: PaintKeep mismatch");
    }
    assert!(
        pre_kept >= 5,
        "open-time pass-through must preserve PaintKeep reuse across scroll frames (got {pre_kept}/8)"
    );

    // Case B: Strictly contained nested rounded badge inside a padded rounded card emits zero
    // inner layers (`rounded_contains` drops the redundant outer mask) and MUST still arm PoseOnly.
    fn contained_round_view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..18usize).map(|i| {
            el().key(format!("badge-card-{i}"))
                .size(180.0, 44.0)
                .padding(10.0)
                .fill(CARD_A)
                .radius(8.0)
                .clip_rounded(8.0)
                .child(
                    el().size(60.0, 20.0)
                        .fill(CARD_B)
                        .radius(4.0)
                        .clip_rounded(4.0),
                )
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(412)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 800.0),
            0.0,
        ));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("badge-scroll")
                .absolute(10.0, 10.0)
                .size(200.0, 180.0)
                .scroll(ScrollSpec::default())
                .gap(4.0)
                .children(rows)
                .retained_layer(spec),
        )
    }

    let mut badge_rt = Runtime::new((), contained_round_view, (240.0, 220.0), Env::new(true, 1.0));
    settle(&mut badge_rt);
    assert!(
        badge_rt.present_layer_content(RetainedLayerId(412)).is_some(),
        "contained nested rounded badge must stay eligible for retention without false-positive rejection"
    );
    let _ = badge_rt
        .present_arm_pose_headless([240, 220])
        .expect("contained nested rounded badge must arm PoseOnly");

    // Case C: Paint-time-only rounded clip cut (`cut != mask` under plain rectangular clip)
    // falls back at close on Frame 0, preserves `rec.keep = true` (`BASE_CAPTURE_SLOT = 0`) on
    // unclipped interior siblings (using `[x, y, w, h]` drawn rects and reverse post-order without
    // reading unpopulated `rec.end`), memoizes within the viewport span for PaintKeep reuse, and
    // re-admits `PoseOnly` once scrolled past the offending row's capture overscan window.
    fn close_cut_view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..120usize).map(|i| {
            if i == 0 {
                el().key("cut-wrapper")
                    .size(180.0, 32.0)
                    .clip_fade(0.0, 0.0, 0.0, 0.0)
                    .child(
                        el().size(180.0, 36.0)
                            .fill(CARD_A)
                            .radius(8.0)
                            .clip_rounded(8.0)
                            .child(el().size(120.0, 16.0).fill(CARD_B)),
                    )
            } else {
                el().key(format!("interior-row-{i}"))
                    .size(180.0, 24.0)
                    .fill(if i % 2 == 0 { CARD_A } else { CARD_B })
                    .child(text(format!("Interior {i}")).color(Color::WHITE))
            }
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(411)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 3400.0),
            0.0,
        ));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("cut-scroll")
                .absolute(10.0, 10.0)
                .size(200.0, 200.0)
                .scroll(ScrollSpec::default())
                .gap(4.0)
                .children(rows)
                .retained_layer(spec),
        )
    }

    let mut cut = Runtime::new((), close_cut_view, (240.0, 240.0), Env::new(true, 1.0));
    cut.set_paint_keep_strict(true);
    cut.set_paint_keep_copies(true);
    let _ = cut.frame(0.0);
    assert!(
        cut.present_layer_content(RetainedLayerId(411)).is_none(),
        "paint-time rounded clip cut must fall back to pass-through"
    );
    let int_row = cut
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("interior-row-2"))
        .expect("interior-row-2");
    assert_eq!(
        cut.core().paint.keep.or_init().recs[int_row].capture_slot(),
        BASE_CAPTURE_SLOT,
        "unclipped interior row must be re-tagged to BASE_CAPTURE_SLOT on close passthrough"
    );
    assert!(
        cut.core().paint.keep.or_init().recs[int_row].keep(),
        "unclipped interior row must preserve rec.keep = true on stationary close passthrough"
    );

    let cg0 = cut.core().commit.commit_gen();
    let ng0 = cut.core().tree.nodes_gen();
    cut.pointer_move(100.0, 100.0);
    let mut cut_kept = 0usize;
    for step in 1..=8 {
        cut.wheel_event(WheelEvent::new(0.0, -10.0).at(100.0, 100.0).precise(true));
        let _ = cut.frame(1.0 / 60.0);
        assert_eq!(cut.core().commit.commit_gen(), cg0);
        assert_eq!(cut.core().tree.nodes_gen(), ng0);
        if cut.paint_keep_last_kept() > 0 {
            cut_kept += 1;
        }
        assert_eq!(cut.paint_keep_mismatches(), 0, "close-memo step={step}: PaintKeep mismatch");
    }
    assert!(
        cut_kept >= 5,
        "close-memo scroll frames must preserve PaintKeep reuse (got {cut_kept}/8)"
    );

    // Scroll well past row 0 (beyond viewport span and capture overscan) on the same tree:
    // the bounded memo expires and PoseOnly re-admits cleanly.
    cut.wheel_event(WheelEvent::new(0.0, -2000.0).at(100.0, 100.0).precise(true));
    let _ = cut.frame(1.0 / 60.0);
    assert_eq!(cut.core().commit.commit_gen(), cg0);
    assert_eq!(cut.core().tree.nodes_gen(), ng0);
    assert!(
        cut.present_layer_content(RetainedLayerId(411)).is_some(),
        "scrolling past the offending row must expire close_ineligible memo and re-admit retention"
    );
    let _ = cut
        .present_arm_pose_headless([240, 240])
        .expect("re-admitted scrollport past offending row must arm PoseOnly");
}
#[test]
fn motion_blur_and_orthogonal_scroll_fade_blur_fallback_while_alpha_fade_stays_eligible() {
    use crate::{Live, MotionBlur, ScrollFade, row};

    fn root_idx_of<S>(rt: &Runtime<S>, key: &str) -> usize {
        rt.core()
            .tree
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing retained root {key:?}"))
    }

    // 1. Static El::motion_blur inside a retained layer disqualifies retention & flags static fallback.
    let mut rt_mb = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let spec = RetainedLayerSpec::new(RetainedLayerId(420)).with_scroll(
                ScrollConfig::vertical(PopulatedRange::vertical(0.0, 600.0), 0.0),
            );
            el().w_full().h_full().fill(BG).child(
                col()
                    .key("rl-mb")
                    .absolute(10.0, 10.0)
                    .size(200.0, 200.0)
                    .scroll(ScrollSpec::default())
                    .child(
                        el().size(120.0, 32.0)
                            .fill(CARD_A)
                            .motion_blur(MotionBlur::shutter(16.0, 0.0)),
                    )
                    .child(el().size(120.0, 400.0).fill(CARD_B))
                    .retained_layer(spec),
            )
        },
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    rt_mb.set_system_reduced_motion(false);
    let _ = rt_mb.frame(0.0);
    assert!(
        rt_mb.present_layer_content(RetainedLayerId(420)).is_none(),
        "El::motion_blur descendant must disqualify retained layer"
    );
    assert!(
        rt_mb.core().subtree_has_static_fallback_trait(root_idx_of(&rt_mb, "rl-mb")),
        "subtree_has_static_fallback_trait must flag El::motion_blur"
    );

    // 2. Stationary El::live_motion_blur still disqualifies retention & flags static fallback.
    let live_vel = Live::new([0.0f32, 0.0]);
    let mut rt_lmb = Runtime::new(
        live_vel,
        |v: &Live<[f32; 2]>, _: &mut Cx<Live<[f32; 2]>>| {
            let spec = RetainedLayerSpec::new(RetainedLayerId(421)).with_scroll(
                ScrollConfig::vertical(PopulatedRange::vertical(0.0, 600.0), 0.0),
            );
            el().w_full().h_full().fill(BG).child(
                col()
                    .key("rl-lmb")
                    .absolute(10.0, 10.0)
                    .size(200.0, 200.0)
                    .scroll(ScrollSpec::default())
                    .child(el().size(120.0, 32.0).fill(CARD_A).live_motion_blur(v))
                    .child(el().size(120.0, 400.0).fill(CARD_B))
                    .retained_layer(spec),
            )
        },
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    rt_lmb.set_system_reduced_motion(false);
    let _ = rt_lmb.frame(0.0);
    assert!(
        rt_lmb.present_layer_content(RetainedLayerId(421)).is_none(),
        "El::live_motion_blur descendant must disqualify retained layer even when stationary"
    );
    assert!(
        rt_lmb.core().subtree_has_static_fallback_trait(root_idx_of(&rt_lmb, "rl-lmb")),
        "subtree_has_static_fallback_trait must flag El::live_motion_blur"
    );

    // 3. Stationary El::live_motion_blur_affine still disqualifies retention & flags static fallback.
    let live_aff = Live::new([0.0f32, 0.0, 0.0, 0.0]);
    let mut rt_lmba = Runtime::new(
        live_aff,
        |a: &Live<[f32; 4]>, _: &mut Cx<Live<[f32; 4]>>| {
            let spec = RetainedLayerSpec::new(RetainedLayerId(422)).with_scroll(
                ScrollConfig::vertical(PopulatedRange::vertical(0.0, 600.0), 0.0),
            );
            el().w_full().h_full().fill(BG).child(
                col()
                    .key("rl-lmba")
                    .absolute(10.0, 10.0)
                    .size(200.0, 200.0)
                    .scroll(ScrollSpec::default())
                    .child(el().size(120.0, 32.0).fill(CARD_A).live_motion_blur_affine(a))
                    .child(el().size(120.0, 400.0).fill(CARD_B))
                    .retained_layer(spec),
            )
        },
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    rt_lmba.set_system_reduced_motion(false);
    let _ = rt_lmba.frame(0.0);
    assert!(
        rt_lmba.present_layer_content(RetainedLayerId(422)).is_none(),
        "El::live_motion_blur_affine descendant must disqualify retained layer even when stationary"
    );
    assert!(
        rt_lmba.core().subtree_has_static_fallback_trait(root_idx_of(&rt_lmba, "rl-lmba")),
        "subtree_has_static_fallback_trait must flag El::live_motion_blur_affine"
    );

    // 4. Orthogonal inner scroll_x with ScrollFade::blur disqualifies retention & flags static fallback.
    let mut rt_sfb = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let spec = RetainedLayerSpec::new(RetainedLayerId(423)).with_scroll(
                ScrollConfig::vertical(PopulatedRange::vertical(0.0, 600.0), 0.0),
            );
            el().w_full().h_full().fill(BG).child(
                col()
                    .key("rl-sfb")
                    .absolute(10.0, 10.0)
                    .size(200.0, 200.0)
                    .scroll(ScrollSpec::default())
                    .child(
                        row()
                            .size(180.0, 40.0)
                            .scroll_x()
                            .scroll_fade(ScrollFade::strength(24.0).blur(4.0))
                            .child(el().size(400.0, 32.0).fill(CARD_A)),
                    )
                    .child(el().size(180.0, 400.0).fill(CARD_B))
                    .retained_layer(spec),
            )
        },
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    let _ = rt_sfb.frame(0.0);
    assert!(
        rt_sfb.present_layer_content(RetainedLayerId(423)).is_none(),
        "orthogonal ScrollFade::blur must disqualify retained layer"
    );
    assert!(
        rt_sfb.core().subtree_has_static_fallback_trait(root_idx_of(&rt_sfb, "rl-sfb")),
        "subtree_has_static_fallback_trait must flag orthogonal ScrollFade::blur"
    );

    // 5. Plain alpha orthogonal ScrollFade (no .blur()) remains eligible & does not flag static fallback.
    let mut rt_alpha = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            let spec = RetainedLayerSpec::new(RetainedLayerId(424)).with_scroll(
                ScrollConfig::vertical(PopulatedRange::vertical(0.0, 600.0), 0.0),
            );
            el().w_full().h_full().fill(BG).child(
                col()
                    .key("rl-alpha")
                    .absolute(10.0, 10.0)
                    .size(200.0, 200.0)
                    .scroll(ScrollSpec::default())
                    .child(
                        row()
                            .size(180.0, 40.0)
                            .scroll_x()
                            .scroll_fade(ScrollFade::strength(24.0))
                            .child(el().size(400.0, 32.0).fill(CARD_A)),
                    )
                    .child(el().size(180.0, 400.0).fill(CARD_B))
                    .retained_layer(spec),
            )
        },
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    let _ = rt_alpha.frame(0.0);
    assert!(
        rt_alpha.present_layer_content(RetainedLayerId(424)).is_some(),
        "plain alpha orthogonal ScrollFade must remain eligible for retention"
    );
    assert!(
        !rt_alpha.core().subtree_has_static_fallback_trait(root_idx_of(&rt_alpha, "rl-alpha")),
        "plain alpha orthogonal ScrollFade must not flag subtree_has_static_fallback_trait"
    );
}